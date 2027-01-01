//! The few netlink calls the outbound servers' pods make, by hand (as
//! pyo-flows reads conntrack): routing rules, routes, one nftables rule and
//! an interface's rp_filter. Nothing here decides anything (keeper.rs does).

use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

/// The interface every pod's traffic comes in on, and the one that takes
/// it to the other servers.
pub const POD_BRIDGE: &str = "cni0";
pub const TUNNEL: &str = "flannel.1";
/// On a pod's answers to its visitors: they go back the way they came.
pub const REPLY_MARK: u32 = 0x0200_0000;
/// Ours come before Tailscale's (5210 to 5270), whose exit node would take
/// the traffic, and before the server's own table (32766).
pub const RULE_PRIORITY: u32 = 5200;
/// The nftables table, one per family.
const NFT_TABLE: &str = "pyo-outbound";
const NFT_CHAIN: &str = "replies";

/// Traffic from one pod's address goes by a table of ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rule {
    pub from: IpAddr,
    pub table: u32,
}

/// Where a route leads. In this order into a new table: nothing leaves by
/// it before the rest is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum To {
    /// Nowhere: refused at once.
    Nowhere,
    /// On to the server's own rules, as without ours.
    Onward,
    /// Another server, over the tunnel.
    Server(Ipv4Addr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Route {
    pub table: u32,
    pub to: To,
    pub net: IpAddr,
    pub bits: u8,
}

impl Route {
    /// A default route to another server beats the one to nowhere, which
    /// stays when the kernel drops it with its interface.
    fn metric(&self) -> u32 {
        if self.to == To::Nowhere { 1000 } else { 1 }
    }
}

// ── Messages ────────────────────────────────────────────────────────────────

const HEADER: usize = 16;
const REQUEST: u16 = 0x1;
const ACK: u16 = 0x4;
const DUMP: u16 = 0x300;
const REPLACE: u16 = 0x100;
const EXCL: u16 = 0x200;
const CREATE: u16 = 0x400;
const NESTED: u16 = 0x8000;
const ERROR: u16 = 2;
const DONE: u16 = 3;

struct Msg(Vec<u8>);

impl Msg {
    /// `kind`, its flags (always a request) and its own fixed header.
    fn new(kind: u16, flags: u16, body: &[u8]) -> Self {
        let mut v = vec![0; 4];
        v.extend(kind.to_ne_bytes());
        v.extend((flags | REQUEST).to_ne_bytes());
        // The sequence number, then the port (the kernel fills it in).
        v.extend(1u32.to_ne_bytes());
        v.extend(0u32.to_ne_bytes());
        v.extend(body);
        Msg(v)
    }

    fn attr(mut self, ty: u16, payload: &[u8]) -> Self {
        self.0.extend(attr(ty, payload));
        self
    }

    fn done(mut self) -> Vec<u8> {
        let len = self.0.len() as u32;
        self.0[..4].copy_from_slice(&len.to_ne_bytes());
        self.0
    }
}

fn attr(ty: u16, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 8);
    v.extend(((payload.len() + 4) as u16).to_ne_bytes());
    v.extend(ty.to_ne_bytes());
    v.extend(payload);
    v.resize(v.len().next_multiple_of(4), 0);
    v
}

fn nest(ty: u16, inner: &[Vec<u8>]) -> Vec<u8> {
    attr(ty | NESTED, &inner.concat())
}

fn text(s: &str) -> Vec<u8> {
    [s.as_bytes(), &[0]].concat()
}

/// Attributes: (type without flags, payload).
fn attrs(mut b: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = u16::from_ne_bytes(b.get(..2)?.try_into().ok()?) as usize;
        let ty = u16::from_ne_bytes(b.get(2..4)?.try_into().ok()?) & 0x3fff;
        let payload = b.get(4..len)?;
        b = b.get(len.next_multiple_of(4)..).unwrap_or(&[]);
        Some((ty, payload))
    })
}

fn u32_of(p: &[u8]) -> u32 {
    p.get(..4)
        .and_then(|p| p.try_into().ok())
        .map_or(0, u32::from_ne_bytes)
}

fn ip_of(p: &[u8]) -> Option<IpAddr> {
    match p.len() {
        4 => Some(IpAddr::from(<[u8; 4]>::try_from(p).ok()?)),
        16 => Some(IpAddr::from(<[u8; 16]>::try_from(p).ok()?)),
        _ => None,
    }
}

fn octets(ip: &IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(a) => a.octets().to_vec(),
        IpAddr::V6(a) => a.octets().to_vec(),
    }
}

fn family(v6: bool) -> u8 {
    if v6 {
        libc::AF_INET6 as u8
    } else {
        libc::AF_INET as u8
    }
}

// ── The socket ──────────────────────────────────────────────────────────────

pub struct Socket(OwnedFd);

/// What an [`Socket::events`] socket hears of: interfaces, routes and rules
/// of both families.
const ROUTE_EVENTS: u32 = 0x1 | 0x40 | 0x80 | 0x400 | (1 << 18);
/// Changes to nftables.
const NFT_EVENTS: u32 = 1 << 6;

impl Socket {
    fn open(protocol: libc::c_int, groups: u32) -> io::Result<Self> {
        // SAFETY: plain socket calls on an fd this owns.
        unsafe {
            let fd = libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                protocol,
            );
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = OwnedFd::from_raw_fd(fd);
            let mut addr: libc::sockaddr_nl = std::mem::zeroed();
            addr.nl_family = libc::AF_NETLINK as u16;
            addr.nl_groups = groups;
            let len = std::mem::size_of::<libc::sockaddr_nl>() as u32;
            if libc::bind(
                fd.as_raw_fd(),
                &raw const addr as *const libc::sockaddr,
                len,
            ) < 0
            {
                return Err(io::Error::last_os_error());
            }
            if groups == 0 {
                // The kernel answers at once. Never wait for good.
                let limit = libc::timeval {
                    tv_sec: 5,
                    tv_usec: 0,
                };
                let len = std::mem::size_of::<libc::timeval>() as u32;
                libc::setsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_RCVTIMEO,
                    &raw const limit as *const libc::c_void,
                    len,
                );
            }
            Ok(Socket(fd))
        }
    }

    /// Two sockets that hear of changes to what this sets: [`Socket::wait`].
    pub fn events() -> io::Result<[Self; 2]> {
        Ok([
            Self::open(libc::NETLINK_ROUTE, ROUTE_EVENTS)?,
            Self::open(libc::NETLINK_NETFILTER, NFT_EVENTS)?,
        ])
    }

    /// Until something changed (or the socket fell behind: so did we).
    pub fn wait(&self) {
        let _ = self.recv(&mut [0; 16384]);
    }

    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: buf is valid for its length.
        let n = unsafe {
            libc::recv(
                self.0.as_raw_fd(),
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
                0,
            )
        };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }

    /// Sends messages and reads the answers up to the end of a dump or the
    /// first acknowledgement; `each` gets (kind, body) of the rest.
    fn call(&self, message: &[u8], mut each: impl FnMut(u16, &[u8])) -> io::Result<()> {
        // SAFETY: message is valid for its length.
        let n = unsafe {
            libc::send(
                self.0.as_raw_fd(),
                message.as_ptr() as *const libc::c_void,
                message.len(),
                0,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0; 65536];
        loop {
            let n = self.recv(&mut buf)?;
            let mut b = &buf[..n];
            while b.len() >= HEADER {
                let len = u32_of(b) as usize;
                let Some(m) = b.get(..len).filter(|m| m.len() >= HEADER) else {
                    break;
                };
                let kind = u16::from_ne_bytes([m[4], m[5]]);
                let body = &m[HEADER..];
                match kind {
                    ERROR | DONE => {
                        let e = u32_of(body) as i32;
                        return if e < 0 {
                            Err(io::Error::from_raw_os_error(-e))
                        } else {
                            Ok(())
                        };
                    }
                    _ => each(kind, body),
                }
                b = b.get(len.next_multiple_of(4)..).unwrap_or(&[]);
            }
        }
    }
}

/// `Ok` too when it's already so (`code`).
fn unless(r: io::Result<()>, codes: &[i32]) -> io::Result<()> {
    match r {
        Err(e) if e.raw_os_error().is_some_and(|c| codes.contains(&c)) => Ok(()),
        r => r,
    }
}

pub fn index(interface: &str) -> Option<u32> {
    let name = std::ffi::CString::new(interface).ok()?;
    // SAFETY: a NUL-terminated name.
    Some(unsafe { libc::if_nametoindex(name.as_ptr()) }).filter(|i| *i > 0)
}

// ── Rules, routes and interfaces ────────────────────────────────────────────

const NEW_LINK: u16 = 16;
const NEW_ROUTE: u16 = 24;
const GET_ROUTE: u16 = 26;
const NEW_RULE: u16 = 32;
const DELETE_RULE: u16 = 33;
const GET_RULE: u16 = 34;
/// What the kernel itself makes: systemd-networkd removes everyone else's
/// rules and routes when it restarts.
const BY_KERNEL: u8 = 2;

fn rule(kind: u16, flags: u16, r: &Rule) -> Vec<u8> {
    let bits = if r.from.is_ipv6() { 128 } else { 32 };
    // family, to bits, from bits, tos, table (0: in an attribute), two
    // unused, action (1: go by the table), flags.
    let head = [family(r.from.is_ipv6()), 0, bits, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    Msg::new(kind, flags | ACK, &head)
        .attr(2, &octets(&r.from))
        .attr(3, &text(POD_BRIDGE))
        .attr(6, &RULE_PRIORITY.to_ne_bytes())
        // Not the replies: the mark's bit isn't set.
        .attr(10, &0u32.to_ne_bytes())
        .attr(16, &REPLY_MARK.to_ne_bytes())
        .attr(15, &r.table.to_ne_bytes())
        .attr(21, &[BY_KERNEL])
        .done()
}

/// One of our rules, from the kernel's list; None for anyone else's.
fn read_rule(body: &[u8]) -> Option<Rule> {
    let from_bits = *body.get(2)?;
    let (mut from, mut table, mut priority, mut mask, mut bridge) = (None, 0, 0, 0, false);
    for (ty, p) in attrs(body.get(12..)?) {
        match ty {
            2 => from = ip_of(p),
            3 => bridge = p == text(POD_BRIDGE),
            6 => priority = u32_of(p),
            15 => table = u32_of(p),
            16 => mask = u32_of(p),
            _ => {}
        }
    }
    let from = from?;
    let whole = from_bits == if from.is_ipv6() { 128 } else { 32 };
    (whole && bridge && priority == RULE_PRIORITY && mask == REPLY_MARK)
        .then_some(Rule { from, table })
}

fn route(kind: u16, flags: u16, r: &Route, tunnel: Option<u32>) -> Vec<u8> {
    let (ty, onlink) = match r.to {
        To::Nowhere => (7, 0u32),
        To::Onward => (9, 0),
        To::Server(_) => (1, 4),
    };
    // family, to bits, from bits, tos, table (in an attribute), protocol,
    // scope (anywhere), type, flags.
    let mut head = vec![family(r.net.is_ipv6()), r.bits, 0, 0, 0, BY_KERNEL, 0, ty];
    head.extend(onlink.to_ne_bytes());
    let mut m = Msg::new(kind, flags | ACK, &head)
        .attr(15, &r.table.to_ne_bytes())
        .attr(6, &r.metric().to_ne_bytes());
    if r.bits > 0 {
        m = m.attr(1, &octets(&r.net));
    }
    if let (To::Server(via), Some(tunnel)) = (r.to, tunnel) {
        m = m.attr(5, &via.octets()).attr(4, &tunnel.to_ne_bytes());
    }
    m.done()
}

fn read_route(body: &[u8]) -> Option<Route> {
    let head = body.get(..12)?;
    let v6 = head[0] == libc::AF_INET6 as u8;
    let mut net = if v6 {
        IpAddr::from(Ipv6Addr::UNSPECIFIED)
    } else {
        IpAddr::from(Ipv4Addr::UNSPECIFIED)
    };
    let (mut table, mut via) = (u32::from(head[4]), None);
    for (ty, p) in attrs(&body[12..]) {
        match ty {
            1 => net = ip_of(p)?,
            5 => via = ip_of(p),
            15 => table = u32_of(p),
            _ => {}
        }
    }
    let to = match (head[7], via) {
        (7, _) => To::Nowhere,
        (9, _) => To::Onward,
        (1, Some(IpAddr::V4(via))) => To::Server(via),
        _ => return None,
    };
    Some(Route {
        table,
        to,
        net,
        bits: head[1],
    })
}

/// The kernel's routing rules, routes and interfaces.
pub struct Routing(Socket);

impl Routing {
    pub fn open() -> io::Result<Self> {
        Socket::open(libc::NETLINK_ROUTE, 0).map(Routing)
    }

    fn list<T>(
        &self,
        kind: u16,
        head: &[u8],
        read: impl Fn(&[u8]) -> Option<T>,
    ) -> io::Result<Vec<T>> {
        let mut out = vec![];
        self.0.call(&Msg::new(kind, DUMP, head).done(), |_, body| {
            out.extend(read(body))
        })?;
        Ok(out)
    }

    /// Our rules, both families.
    pub fn rules(&self) -> io::Result<Vec<Rule>> {
        let of = |v6| {
            self.list(
                GET_RULE,
                &[family(v6), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                read_rule,
            )
        };
        // Without IPv6 the kernel has no such list.
        Ok([of(false)?, of(true).unwrap_or_default()].concat())
    }

    pub fn add_rule(&self, r: &Rule) -> io::Result<()> {
        unless(
            self.0.call(&rule(NEW_RULE, CREATE | EXCL, r), |_, _| {}),
            &[libc::EEXIST],
        )
    }

    pub fn delete_rule(&self, r: &Rule) -> io::Result<()> {
        unless(
            self.0.call(&rule(DELETE_RULE, 0, r), |_, _| {}),
            &[libc::ENOENT],
        )
    }

    /// Every route of the kinds we make, whatever its table.
    pub fn routes(&self) -> io::Result<Vec<Route>> {
        let of = |v6| {
            self.list(
                GET_ROUTE,
                &[family(v6), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                read_route,
            )
        };
        Ok([of(false)?, of(true).unwrap_or_default()].concat())
    }

    pub fn add_route(&self, r: &Route) -> io::Result<()> {
        let tunnel = index(TUNNEL);
        if matches!(r.to, To::Server(_)) && tunnel.is_none() {
            return Err(io::Error::from_raw_os_error(libc::ENODEV));
        }
        self.0
            .call(&route(NEW_ROUTE, CREATE | REPLACE, r, tunnel), |_, _| {})
    }

    pub fn delete_route(&self, r: &Route) -> io::Result<()> {
        unless(
            self.0
                .call(&route(NEW_ROUTE + 1, 0, r, index(TUNNEL)), |_, _| {}),
            &[libc::ESRCH, libc::ENODEV],
        )
    }

    /// An interface's rp_filter, over netlink: /proc/sys can't be written
    /// in a pod that isn't privileged.
    pub fn set_rp_filter(&self, interface: &str, value: u32) -> io::Result<()> {
        let on = index(interface).ok_or_else(|| io::Error::from_raw_os_error(libc::ENODEV))?;
        // family, unused, type; index; flags; which flags change.
        let mut head = vec![0; 4];
        head.extend(on.to_ne_bytes());
        head.extend([0; 8]);
        let conf = nest(
            26,
            &[nest(
                libc::AF_INET as u16,
                &[nest(1, &[attr(8, &value.to_ne_bytes())])],
            )],
        );
        let mut m = Msg::new(NEW_LINK, ACK, &head);
        m.0.extend(conf);
        self.0.call(&m.done(), |_, _| {})
    }
}

pub fn rp_filter(interface: &str) -> Option<u32> {
    std::fs::read_to_string(format!("/proc/sys/net/ipv4/conf/{interface}/rp_filter"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

// ── The nftables rule ───────────────────────────────────────────────────────

const NFT: u16 = 10 << 8;
const NFT_NEW_TABLE: u16 = NFT;
const NFT_DELETE_TABLE: u16 = NFT | 2;
const NFT_NEW_CHAIN: u16 = NFT | 3;
const NFT_NEW_RULE: u16 = NFT | 6;
const NFT_GET_RULE: u16 = NFT | 7;

fn nft(kind: u16, flags: u16, v6: bool) -> Msg {
    Msg::new(kind, flags, &[family(v6), 0, 0, 0])
}

fn be(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}

/// A part of a rule: its kind and what it takes.
fn expr(name: &str, data: Vec<Vec<u8>>) -> Vec<u8> {
    nest(1, &[attr(1, &text(name)), nest(2, &data)])
}

fn value(ty: u16, v: &[u8]) -> Vec<u8> {
    nest(ty, &[attr(1, v)])
}

/// Goes on only when the register (1) is this.
fn equals(v: &[u8]) -> Vec<u8> {
    expr("cmp", vec![attr(1, &be(1)), attr(2, &be(0)), value(3, v)])
}

/// An interface's name as the register has it.
fn interface(name: &str) -> [u8; 16] {
    let mut v = [0; 16];
    v[..name.len()].copy_from_slice(name.as_bytes());
    v
}

/// Messages that go in all together, or not at all.
fn batch(messages: Vec<Vec<u8>>) -> Vec<u8> {
    let edge = |kind| Msg::new(kind, 0, &[0, 0, 0, 10]).done();
    [vec![edge(16)], messages, vec![edge(17)]].concat().concat()
}

/// `iifname "cni0" ct direction reply meta mark set meta mark or 0x2000000`,
/// before routing: what a pod answers a visitor keeps going straight back.
/// Everything else from the pod goes by its rule, so without this (someone
/// flushed nftables) those answers get lost, and nothing leaves elsewhere.
fn reply_rule() -> Vec<u8> {
    let reg = be(1);
    nest(
        4,
        &[
            // meta: into the register (1), the interface's name (6).
            expr("meta", vec![attr(1, &reg), attr(2, &be(6))]),
            equals(&interface(POD_BRIDGE)),
            // ct: its direction (1), one byte: 1 is a reply.
            expr("ct", vec![attr(1, &reg), attr(2, &be(1))]),
            equals(&[1]),
            // The mark (3), with our bit, back.
            expr("meta", vec![attr(1, &reg), attr(2, &be(3))]),
            expr(
                "bitwise",
                vec![
                    attr(1, &reg),
                    attr(2, &reg),
                    attr(3, &be(4)),
                    value(4, &(!REPLY_MARK).to_ne_bytes()),
                    value(5, &REPLY_MARK.to_ne_bytes()),
                ],
            ),
            expr("meta", vec![attr(3, &reg), attr(2, &be(3))]),
        ],
    )
}

/// `iifname "flannel.1" fib daddr type local tcp dport <port> reject with
/// tcp reset`: the answer to another server's knock. Before routing, so a
/// firewall on this server that drops what isn't allowed in (ufw does)
/// doesn't make it look down.
fn knock_rule() -> Vec<u8> {
    let reg = be(1);
    nest(
        4,
        &[
            expr("meta", vec![attr(1, &reg), attr(2, &be(6))]),
            equals(&interface(TUNNEL)),
            // meta: the protocol (16) is TCP.
            expr("meta", vec![attr(1, &reg), attr(2, &be(16))]),
            equals(&[libc::IPPROTO_TCP as u8]),
            // fib: the kind (3) of the destination (flag 2) is local (2),
            // not one of this server's pods.
            expr("fib", vec![attr(1, &reg), attr(2, &be(3)), attr(3, &be(2))]),
            equals(&2u32.to_ne_bytes()),
            // payload: in TCP's header (2), the two bytes at 2.
            expr(
                "payload",
                vec![
                    attr(1, &reg),
                    attr(2, &be(2)),
                    attr(3, &be(2)),
                    attr(4, &be(2)),
                ],
            ),
            equals(&pyo_proto::outbound::PORT.to_be_bytes()),
            expr("reject", vec![attr(1, &be(1))]),
        ],
    )
}

/// Kernels before 5.9 have no refusal before routing. The kernel's own
/// comes later, unless a firewall drops the knock first.
static NO_KNOCK_RULE: AtomicBool = AtomicBool::new(false);

/// Our nftables table.
pub struct Nftables(Socket);

/// What's in it: the servers only talk to each other over IPv4.
fn rules(v6: bool) -> Vec<Vec<u8>> {
    match v6 || NO_KNOCK_RULE.load(Relaxed) {
        true => vec![reply_rule()],
        false => vec![reply_rule(), knock_rule()],
    }
}

impl Nftables {
    pub fn open() -> io::Result<Self> {
        Socket::open(libc::NETLINK_NETFILTER, 0).map(Nftables)
    }

    /// Whether the rules are there.
    pub fn there(&self, v6: bool) -> bool {
        let mut n = 0;
        let ask = nft(NFT_GET_RULE, DUMP, v6)
            .attr(1, &text(NFT_TABLE))
            .attr(2, &text(NFT_CHAIN));
        let r = self.0.call(&ask.done(), |_, body| {
            let ours =
                attrs(body.get(4..).unwrap_or(&[])).any(|(ty, p)| ty == 1 && p == text(NFT_TABLE));
            n += usize::from(ours);
        });
        r.is_ok() && n == rules(v6).len()
    }

    /// The table made anew with the rules, at once.
    pub fn set(&self, v6: bool) -> io::Result<()> {
        let done = self.set_rules(v6, rules(v6));
        if done.is_ok() || v6 || NO_KNOCK_RULE.load(Relaxed) {
            return done;
        }
        self.set_rules(v6, vec![reply_rule()])?;
        NO_KNOCK_RULE.store(true, Relaxed);
        Ok(())
    }

    fn set_rules(&self, v6: bool, rules: Vec<Vec<u8>>) -> io::Result<()> {
        let table = |kind, flags| nft(kind, flags, v6).attr(1, &text(NFT_TABLE)).done();
        let mut chain = nft(NFT_NEW_CHAIN, CREATE, v6)
            .attr(1, &text(NFT_TABLE))
            .attr(3, &text(NFT_CHAIN));
        // Prerouting (0), at mangle's priority: after conntrack.
        chain.0.extend(nest(
            4,
            &[
                attr(1, &0u32.to_be_bytes()),
                attr(2, &(-150i32).to_be_bytes()),
            ],
        ));
        let chain = chain.attr(7, &text("filter"));
        let mut all = vec![
            table(NFT_NEW_TABLE, CREATE),
            table(NFT_DELETE_TABLE, 0),
            table(NFT_NEW_TABLE, CREATE),
            chain.done(),
        ];
        let last = rules.len() - 1;
        for (i, r) in rules.iter().enumerate() {
            // APPEND, and one answer for all of them.
            let flags = CREATE | 0x800 | if i == last { ACK } else { 0 };
            let mut m = nft(NFT_NEW_RULE, flags, v6)
                .attr(1, &text(NFT_TABLE))
                .attr(2, &text(NFT_CHAIN));
            m.0.extend(r);
            all.push(m.done());
        }
        self.0.call(&batch(all), |_, _| {})
    }

    pub fn delete(&self, v6: bool) -> io::Result<()> {
        let m = nft(NFT_DELETE_TABLE, ACK, v6)
            .attr(1, &text(NFT_TABLE))
            .done();
        unless(
            self.0.call(&batch(vec![m]), |_, _| {}),
            &[libc::ENOENT, libc::EAFNOSUPPORT],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message's own header and attributes, past netlink's.
    fn body(m: &[u8]) -> &[u8] {
        assert_eq!(u32_of(m) as usize, m.len());
        assert_eq!(m.len() % 4, 0);
        &m[HEADER..]
    }

    /// What's written reads back the same: the kernel lists rules and
    /// routes in the form it takes them.
    #[test]
    fn rules_read_back() {
        for (from, table) in [("10.42.0.7", 0x0a2a_0100), ("fd00:42::7", 77)] {
            let r = Rule {
                from: from.parse().unwrap(),
                table,
            };
            assert_eq!(read_rule(body(&rule(NEW_RULE, CREATE, &r))), Some(r));
        }
    }

    /// A rule someone else made is never ours to delete.
    #[test]
    fn other_rules_are_left_alone() {
        let r = Rule {
            from: "10.42.0.7".parse().unwrap(),
            table: 77,
        };
        let ours = rule(NEW_RULE, CREATE, &r);
        let find = |needle: &[u8]| {
            ours.windows(needle.len())
                .position(|w| w == needle)
                .unwrap()
        };
        for (what, was) in [
            ("priority", attr(6, &RULE_PRIORITY.to_ne_bytes())),
            ("mark", attr(16, &REPLY_MARK.to_ne_bytes())),
            ("interface", attr(3, &text(POD_BRIDGE))),
        ] {
            let mut other = ours.clone();
            other[find(&was) + 4] ^= 1;
            assert_eq!(read_rule(body(&other)), None, "{what}");
        }
        // A whole network's.
        let mut other = ours.clone();
        other[HEADER + 2] = 24;
        assert_eq!(read_rule(body(&other)), None);
    }

    #[test]
    fn routes_read_back() {
        let r = |to, net: &str, bits| Route {
            table: 0x0a2a_0100,
            to,
            net: net.parse().unwrap(),
            bits,
        };
        for x in [
            r(To::Nowhere, "0.0.0.0", 0),
            r(To::Onward, "10.0.0.0", 8),
            r(To::Server("10.42.1.0".parse().unwrap()), "0.0.0.0", 0),
            r(To::Nowhere, "::", 0),
            r(To::Onward, "fc00::", 7),
        ] {
            assert_eq!(
                read_route(body(&route(NEW_ROUTE, CREATE, &x, Some(5)))),
                Some(x)
            );
        }
        // The one to a server wins, and the one to nowhere is what's left.
        assert!(
            r(To::Server("10.42.1.0".parse().unwrap()), "0.0.0.0", 0).metric()
                < r(To::Nowhere, "0.0.0.0", 0).metric()
        );
        // And goes in first.
        assert!(To::Nowhere < To::Onward && To::Onward < To::Server("10.42.1.0".parse().unwrap()));
    }

    #[test]
    fn garbage_is_nobodys() {
        assert_eq!(read_rule(&[]), None);
        assert_eq!(read_rule(&[2, 0, 32]), None);
        assert_eq!(read_route(&[2; 5]), None);
        assert_eq!(attrs(&[200, 0, 1, 0, 9]).count(), 0);
    }

    /// The nftables rule's expressions, in order, with what they compare.
    fn parts(rule: &[u8]) -> Vec<(String, Vec<u8>)> {
        let (_, list) = attrs(rule).next().unwrap();
        attrs(list)
            .map(|(_, e)| {
                let parts: Vec<(u16, &[u8])> = attrs(e).collect();
                let name = String::from_utf8(parts[0].1.to_vec()).unwrap();
                (name.trim_end_matches('\0').to_owned(), parts[1].1.to_vec())
            })
            .collect()
    }

    #[test]
    fn the_reply_rule() {
        let exprs = parts(&reply_rule());
        let names: Vec<&str> = exprs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["meta", "cmp", "ct", "cmp", "meta", "bitwise", "meta"]
        );
        let has = |i: usize, what: &[u8]| exprs[i].1.windows(what.len()).any(|w| w == what);
        assert!(has(1, b"cni0\0\0\0\0\0\0\0\0\0\0\0\0"));
        assert!(has(3, &attr(1, &[1])), "replies only");
        assert!(has(5, &REPLY_MARK.to_ne_bytes()) && has(5, &(!REPLY_MARK).to_ne_bytes()));
    }
    /// Only a knock from another server on this one's own address.
    #[test]
    fn the_knock_rule() {
        let exprs = parts(&knock_rule());
        let names: Vec<&str> = exprs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "meta", "cmp", "meta", "cmp", "fib", "cmp", "payload", "cmp", "reject"
            ]
        );
        let has = |i: usize, what: &[u8]| exprs[i].1.windows(what.len()).any(|w| w == what);
        assert!(has(1, b"flannel.1\0\0\0\0\0\0\0"));
        assert!(has(3, &attr(1, &[6])), "TCP");
        assert!(has(5, &attr(1, &2u32.to_ne_bytes())), "local");
        assert!(has(7, &attr(1, &8977u16.to_be_bytes())), "the port");
        // IPv6 has only the replies' rule.
        assert_eq!((rules(false).len(), rules(true).len()), (2, 1));
    }
}
