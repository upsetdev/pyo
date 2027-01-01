//! What a server's outbound pod decides, without touching anything: which
//! server each service leaves from now ([`Keeper::choose`]), and the rules
//! and routes that follow ([`plan`]).
//!
//! Everything here fails closed. A protected replica's internet traffic goes
//! where its rule says or nowhere, and a rule goes away only once its
//! replica is long gone.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::{IpAddr, Ipv4Addr},
    time::{Duration, Instant},
};

use pyo_proto::outbound::{Config, Outbound, State};

use super::netlink::{Route, Rule, To};

/// A server that hasn't answered for this long can't be reached.
pub const DOWN_AFTER: Duration = Duration::from_secs(10);
/// The chosen server takes over from the backup again after answering
/// without a miss for this long.
pub const BACK_AFTER: Duration = Duration::from_secs(60);
/// How long the rule of a replica that's gone stays. One deleted by force
/// is gone from the cluster's list while it still runs for a while.
pub const LINGER: Duration = Duration::from_secs(60);

/// The table that leads nowhere. Servers' own are their pod network's
/// address, always a private one, which this isn't.
pub const NOWHERE: u32 = 0x5059_4f00;

/// What a replica reaches without the outbound server: private networks,
/// the server itself and multicast.
const DIRECT_V4: [(&str, u8); 7] = [
    ("10.0.0.0", 8),
    ("100.64.0.0", 10),
    ("127.0.0.0", 8),
    ("169.254.0.0", 16),
    ("172.16.0.0", 12),
    ("192.168.0.0", 16),
    ("224.0.0.0", 4),
];
const DIRECT_V6: [(&str, u8); 3] = [("fc00::", 7), ("fe80::", 10), ("ff00::", 8)];

/// A protected replica on this server, or a cron run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replica {
    pub uid: String,
    pub service: String,
    pub ips: Vec<IpAddr>,
    /// Its addresses are from since the server started: after a restart
    /// the cluster still lists the ones from before for a moment, which
    /// other pods may have by now.
    pub fresh: bool,
    /// It hasn't heard yet that its route is in place.
    pub waiting: bool,
}

/// "10.42.1.0/24".
fn network(s: &str) -> Option<(IpAddr, u8)> {
    let (ip, bits) = s.split_once('/')?;
    let (ip, bits) = (ip.parse::<IpAddr>().ok()?, bits.parse().ok()?);
    (bits <= if ip.is_ipv6() { 128 } else { 32 }).then_some((ip, bits))
}

/// A server's address on the network between the servers: its pod
/// network's first. Only for one in the cluster.
pub fn tunnel_address(config: &Config, server: &str) -> Option<Ipv4Addr> {
    config
        .servers
        .get(server)?
        .pods
        .iter()
        .find_map(|p| match network(p)? {
            (IpAddr::V4(ip), _) => Some(ip),
            _ => None,
        })
}

// ── Which server ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct Health {
    last_ok: Instant,
    /// Answering without a miss since.
    steady: Option<Instant>,
}

/// Where a service leaves from now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Server(String),
    Blocked,
}

#[derive(Default)]
pub struct Keeper {
    /// This server.
    pub me: String,
    health: HashMap<String, Health>,
    chosen: HashMap<String, Choice>,
    /// Rules whose replica is gone, and since when.
    gone: HashMap<IpAddr, Instant>,
}

impl Keeper {
    pub fn new(me: &str) -> Self {
        Keeper {
            me: me.to_owned(),
            ..Default::default()
        }
    }

    /// The other servers to knock on: those of the services with replicas
    /// here.
    pub fn to_check(&self, config: &Config, replicas: &[Replica]) -> BTreeMap<String, Ipv4Addr> {
        replicas
            .iter()
            .filter_map(|r| config.services.get(&r.service))
            .flat_map(|o| [Some(&o.server), o.backup.as_ref()])
            .flatten()
            .filter(|s| **s != self.me)
            .filter_map(|s| Some((s.clone(), tunnel_address(config, s)?)))
            .collect()
    }

    /// One knock's answer.
    pub fn heard(&mut self, server: &str, ok: bool, now: Instant) {
        let h = self.health.entry(server.to_owned()).or_insert(Health {
            last_ok: now,
            steady: None,
        });
        if ok {
            h.last_ok = now;
            h.steady.get_or_insert(now);
        } else {
            h.steady = None;
        }
    }

    /// Settles where each service leaves from. `rules`: the ones in place,
    /// for a service this hasn't decided on yet (this pod just started).
    pub fn choose(&mut self, config: &Config, replicas: &[Replica], rules: &[Rule], now: Instant) {
        let here: BTreeSet<&str> = replicas.iter().map(|r| r.service.as_str()).collect();
        self.chosen
            .retain(|s, _| here.contains(s.as_str()) && config.services.contains_key(s));
        for (id, o) in config
            .services
            .iter()
            .filter(|(id, _)| here.contains(id.as_str()))
        {
            // One not heard of yet has the benefit of the doubt, for as
            // long as a server that stops answering gets.
            for s in [Some(&o.server), o.backup.as_ref()].into_iter().flatten() {
                self.health.entry(s.clone()).or_insert(Health {
                    last_ok: now,
                    steady: None,
                });
            }
            let current = match self.chosen.get(id) {
                Some(Choice::Server(s)) => Some(s.clone()),
                Some(Choice::Blocked) => None,
                None => o.backup.clone().filter(|b| {
                    let table = tunnel_address(config, b).map(u32::from);
                    replicas.iter().filter(|r| r.service == *id).any(|r| {
                        rules
                            .iter()
                            .any(|x| Some(x.table) == table && r.ips.contains(&x.from))
                    })
                }),
            };
            let next = self.pick(config, o, current.as_deref(), now);
            self.chosen.insert(id.clone(), next);
        }
    }

    fn pick(&self, config: &Config, o: &Outbound, current: Option<&str>, now: Instant) -> Choice {
        let known = |s: &str| tunnel_address(config, s).is_some();
        let up = |s: &str| {
            known(s)
                && (s == self.me
                    || self
                        .health
                        .get(s)
                        .is_some_and(|h| now.duration_since(h.last_ok) < DOWN_AFTER))
        };
        let steady = |s: &str| {
            s == self.me
                || self
                    .health
                    .get(s)
                    .and_then(|h| h.steady)
                    .is_some_and(|t| now.duration_since(t) >= BACK_AFTER)
        };
        let backup = o.backup.as_deref().filter(|b| up(b));
        match backup {
            // On the backup, until the chosen one is steady again.
            Some(b) if current == Some(b) && !(up(&o.server) && steady(&o.server)) => {
                Choice::Server(b.to_owned())
            }
            _ if up(&o.server) => Choice::Server(o.server.clone()),
            Some(b) => Choice::Server(b.to_owned()),
            None => Choice::Blocked,
        }
    }

    /// How each service with a replica here leaves. `ready`: the addresses
    /// whose route is in place.
    pub fn states(
        &self,
        config: &Config,
        replicas: &[Replica],
        ready: &HashMap<IpAddr, String>,
    ) -> BTreeMap<String, State> {
        let state = |state: &str, server: Option<&String>| State {
            state: state.to_owned(),
            server: server.cloned(),
        };
        replicas
            .iter()
            .filter_map(|r| {
                let o = config.services.get(&r.service)?;
                let placed = replicas
                    .iter()
                    .filter(|x| x.service == r.service)
                    .any(|x| x.ips.iter().any(|ip| ready.get(ip) == Some(&x.uid)));
                let s = match self.chosen.get(&r.service) {
                    Some(Choice::Blocked) => state("blocked", None),
                    Some(Choice::Server(s)) if placed && *s == o.server => state("active", Some(s)),
                    Some(Choice::Server(s)) if placed => state("backup", Some(s)),
                    _ => state("starting", None),
                };
                Some((r.service.clone(), s))
            })
            .collect()
    }
}

// ── The rules and routes ────────────────────────────────────────────────────

/// What has to be in place.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub rules: BTreeSet<Rule>,
    pub routes: BTreeSet<Route>,
    /// Which replica (its uid) each address may start as once it is.
    pub ready: HashMap<IpAddr, String>,
}

/// A table that lets what's direct through to the server's own rules, and
/// sends the rest `to`.
fn table(config: &Config, id: u32, v6: bool, to: Option<Ipv4Addr>) -> impl Iterator<Item = Route> {
    let any: IpAddr = if v6 {
        std::net::Ipv6Addr::UNSPECIFIED.into()
    } else {
        Ipv4Addr::UNSPECIFIED.into()
    };
    let fixed = if v6 { &DIRECT_V6[..] } else { &DIRECT_V4[..] };
    let own = config.servers.values().flat_map(|s| {
        let address = |a: &String| {
            Some((
                a.parse::<IpAddr>().ok()?,
                if a.contains(':') { 128 } else { 32 },
            ))
        };
        s.pods
            .iter()
            .filter_map(|p| network(p))
            .chain(s.addresses.iter().filter_map(address))
    });
    let direct: Vec<(IpAddr, u8)> = fixed
        .iter()
        .filter_map(|(ip, bits)| Some((ip.parse().ok()?, *bits)))
        .chain(own)
        .filter(|(ip, _)| ip.is_ipv6() == v6)
        .collect();
    direct
        .into_iter()
        .map(move |(net, bits)| Route {
            table: id,
            to: To::Onward,
            net,
            bits,
        })
        .chain([Route {
            table: id,
            to: To::Nowhere,
            net: any,
            bits: 0,
        }])
        .chain(to.map(|via| Route {
            table: id,
            to: To::Server(via),
            net: any,
            bits: 0,
        }))
}

/// The rules and routes for the replicas on this server, given the rules in
/// place now.
///
/// - IPv4 goes to the server in use, or nowhere while there's none (or the
///   service isn't in the settings). Out of this server itself: no rule.
/// - IPv6 only ever goes to what's direct: the way between servers has none.
/// - An address two replicas claim, or one from before a restart, isn't
///   known to be either's: the first goes nowhere, the second keeps the
///   rule it has, and neither replica starts yet.
pub fn plan(
    config: &Config,
    keeper: &mut Keeper,
    replicas: &[Replica],
    rules: &[Rule],
    now: Instant,
) -> Plan {
    let mut out = Plan::default();
    let claims = |ip: &IpAddr| replicas.iter().filter(|r| r.ips.contains(ip)).count();
    let mut vias: BTreeSet<Ipv4Addr> = BTreeSet::new();
    for r in replicas {
        let choice = keeper.chosen.get(&r.service);
        for ip in &r.ips {
            if !r.fresh {
                out.rules.extend(rules.iter().filter(|x| x.from == *ip));
                continue;
            }
            let alone = claims(ip) == 1;
            let table = match choice {
                _ if !alone || ip.is_ipv6() => Some(NOWHERE),
                Some(Choice::Server(s)) if *s == keeper.me => None,
                Some(Choice::Server(s)) => match tunnel_address(config, s) {
                    Some(via) => {
                        vias.insert(via);
                        Some(via.into())
                    }
                    None => Some(NOWHERE),
                },
                _ => Some(NOWHERE),
            };
            out.rules
                .extend(table.map(|table| Rule { from: *ip, table }));
            if alone && choice.is_some() {
                out.ready.insert(*ip, r.uid.clone());
            }
        }
    }
    // Replicas that are gone: their rules a while longer.
    keeper
        .gone
        .retain(|ip, _| claims(ip) == 0 && rules.iter().any(|r| r.from == *ip));
    for r in rules.iter().filter(|r| claims(&r.from) == 0) {
        if now.duration_since(*keeper.gone.entry(r.from).or_insert(now)) < LINGER {
            out.rules.insert(*r);
        }
    }
    let v6 = out.rules.iter().any(|r| r.from.is_ipv6());
    if !out.rules.is_empty() {
        out.routes.extend(table(config, NOWHERE, false, None));
        if v6 {
            out.routes.extend(table(config, NOWHERE, true, None));
        }
    }
    for via in vias {
        out.routes
            .extend(table(config, via.into(), false, Some(via)));
    }
    out
}

/// Every table that can be ours: the servers' and the one to nowhere.
pub fn tables(config: &Config) -> BTreeSet<u32> {
    config
        .servers
        .keys()
        .filter_map(|s| tunnel_address(config, s))
        .map(u32::from)
        .chain([NOWHERE])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo_proto::outbound::Server;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn config(backup: Option<&str>) -> Config {
        let server = |n: u8, v6: bool| Server {
            pods: [format!("10.42.{n}.0/24")]
                .into_iter()
                .chain(v6.then(|| format!("fd00:42:{n}::/64")))
                .collect(),
            addresses: vec![format!("203.0.113.{n}")],
        };
        Config {
            services: [(
                "svc_a".to_owned(),
                Outbound {
                    server: "server-2".into(),
                    backup: backup.map(str::to_owned),
                },
            )]
            .into(),
            servers: (1..=3)
                .map(|n| (format!("server-{n}"), server(n, true)))
                .collect(),
        }
    }

    fn replica(uid: &str, ips: &[&str]) -> Replica {
        Replica {
            uid: uid.into(),
            service: "svc_a".into(),
            ips: ips.iter().map(|i| i.parse().unwrap()).collect(),
            fresh: true,
            waiting: true,
        }
    }

    const VIA_2: u32 = 0x0a2a_0200;
    const VIA_3: u32 = 0x0a2a_0300;

    fn rule(from: &str, table: u32) -> Rule {
        Rule {
            from: from.parse().unwrap(),
            table,
        }
    }

    /// Choose, then plan, with the rules the last plan left.
    struct Sim {
        k: Keeper,
        config: Config,
        replicas: Vec<Replica>,
        rules: Vec<Rule>,
        now: Instant,
    }

    impl Sim {
        fn new(backup: Option<&str>) -> Self {
            Sim {
                k: Keeper::new("server-1"),
                config: config(backup),
                replicas: vec![replica("a", &["10.42.1.7"])],
                rules: vec![],
                now: Instant::now(),
            }
        }
        fn pass(&mut self) -> Plan {
            self.k
                .choose(&self.config, &self.replicas, &self.rules, self.now);
            let p = plan(
                &self.config,
                &mut self.k,
                &self.replicas,
                &self.rules,
                self.now,
            );
            self.rules = p.rules.iter().copied().collect();
            p
        }
        /// `n` seconds with these servers answering, a look every second.
        fn run(&mut self, n: u64, up: &[&str]) -> Choice {
            for _ in 0..n {
                self.now += secs(1);
                for s in ["server-2", "server-3"] {
                    self.k.heard(s, up.contains(&s), self.now);
                }
                self.pass();
            }
            self.k.chosen["svc_a"].clone()
        }
    }

    fn on(s: &str) -> Choice {
        Choice::Server(s.into())
    }

    #[test]
    fn it_goes_to_the_backup_and_back() {
        let mut s = Sim::new(Some("server-3"));
        assert_eq!(s.run(5, &["server-2", "server-3"]), on("server-2"));
        // A miss or two isn't down.
        assert_eq!(s.run(9, &["server-3"]), on("server-2"));
        assert_eq!(s.run(1, &["server-3"]), on("server-3"));
        // Answering again: not until it's steady.
        assert_eq!(s.run(59, &["server-2", "server-3"]), on("server-3"));
        assert_eq!(
            s.run(1, &["server-3"]),
            on("server-3"),
            "a miss starts it over"
        );
        assert_eq!(s.run(60, &["server-2", "server-3"]), on("server-3"));
        assert_eq!(s.run(1, &["server-2", "server-3"]), on("server-2"));
    }

    #[test]
    fn neither_answers_nothing_leaves() {
        let mut s = Sim::new(Some("server-3"));
        s.run(5, &["server-2", "server-3"]);
        assert_eq!(s.run(10, &[]), Choice::Blocked);
        assert_eq!(s.rules, [rule("10.42.1.7", NOWHERE)]);
        // Whichever answers first, at once.
        assert_eq!(s.run(1, &["server-3"]), on("server-3"));
        assert_eq!(s.run(10, &[]), Choice::Blocked);
        assert_eq!(s.run(1, &["server-2"]), on("server-2"));
        // The backup dies while in use: the chosen one if it answers,
        // steady or not.
        assert_eq!(s.run(10, &["server-3"]), on("server-3"));
        assert_eq!(s.run(10, &["server-2"]), on("server-2"));
        // Without a backup: blocked.
        let mut s = Sim::new(None);
        s.run(5, &["server-2"]);
        assert_eq!(s.run(10, &["server-3"]), Choice::Blocked);
    }

    /// This pod restarts while the service is on its backup: it stays
    /// there, rather than trying the dead one first.
    #[test]
    fn a_restart_keeps_the_server_in_use() {
        let mut s = Sim::new(Some("server-3"));
        s.rules = vec![rule("10.42.1.7", VIA_3)];
        s.pass();
        assert_eq!(s.k.chosen["svc_a"], on("server-3"));
        // One it knows nothing of gets the chosen server.
        let mut s = Sim::new(Some("server-3"));
        s.pass();
        assert_eq!(s.k.chosen["svc_a"], on("server-2"));
        // A dead one, for no longer than a server that stops answering.
        assert_eq!(s.run(10, &["server-3"]), on("server-3"));
    }

    #[test]
    fn a_new_choice_takes_over_at_once() {
        let mut s = Sim::new(Some("server-3"));
        s.run(5, &["server-2", "server-3"]);
        s.config.services.get_mut("svc_a").unwrap().server = "server-3".into();
        s.config.services.get_mut("svc_a").unwrap().backup = None;
        s.pass();
        assert_eq!(s.rules, [rule("10.42.1.7", VIA_3)]);
        // A server that left the cluster can't be used.
        s.config.servers.remove("server-3");
        s.pass();
        assert_eq!(s.rules, [rule("10.42.1.7", NOWHERE)]);
    }

    /// The server it runs on is the one in use: it leaves as any service
    /// there does, but for IPv6.
    #[test]
    fn its_own_server() {
        let mut s = Sim::new(None);
        s.config.services.get_mut("svc_a").unwrap().server = "server-1".into();
        s.replicas = vec![replica("a", &["10.42.1.7", "fd00:42:1::7"])];
        let p = s.pass();
        assert_eq!(p.rules, [rule("fd00:42:1::7", NOWHERE)].into());
        assert_eq!(p.ready.len(), 2);
        assert!(s.k.to_check(&s.config, &s.replicas).is_empty());
        // As the backup too, at once.
        let mut s = Sim::new(Some("server-1"));
        s.run(3, &["server-2"]);
        assert_eq!(s.run(10, &[]), on("server-1"));
        assert_eq!(s.rules, []);
    }

    #[test]
    fn ipv6_never_leaves() {
        let mut s = Sim::new(None);
        s.replicas = vec![replica("a", &["10.42.1.7", "fd00:42:1::7"])];
        let p = s.pass();
        assert_eq!(
            p.rules,
            [rule("10.42.1.7", VIA_2), rule("fd00:42:1::7", NOWHERE)].into()
        );
        let v6: Vec<&Route> = p.routes.iter().filter(|r| r.net.is_ipv6()).collect();
        assert!(
            v6.iter()
                .all(|r| r.table == NOWHERE && !matches!(r.to, To::Server(_)))
        );
        assert!(v6.contains(&&Route {
            table: NOWHERE,
            to: To::Nowhere,
            net: "::".parse().unwrap(),
            bits: 0
        }));
        assert!(v6.contains(&&Route {
            table: NOWHERE,
            to: To::Onward,
            net: "fd00:42:2::".parse().unwrap(),
            bits: 64
        }));
    }

    /// A server's table: what's direct goes on as before, the rest to it,
    /// and nowhere when that route goes away with its interface.
    #[test]
    fn a_servers_table() {
        let p = Sim::new(None).pass();
        let of = |t: u32| {
            p.routes
                .iter()
                .filter(move |r| r.table == t)
                .copied()
                .collect::<Vec<_>>()
        };
        let any: IpAddr = "0.0.0.0".parse().unwrap();
        let via = of(VIA_2);
        assert!(via.contains(&Route {
            table: VIA_2,
            to: To::Server("10.42.2.0".parse().unwrap()),
            net: any,
            bits: 0
        }));
        assert!(via.contains(&Route {
            table: VIA_2,
            to: To::Nowhere,
            net: any,
            bits: 0
        }));
        for (net, bits) in [
            ("10.0.0.0", 8),
            ("100.64.0.0", 10),
            ("192.168.0.0", 16),
            ("172.16.0.0", 12),
            ("169.254.0.0", 16),
            ("224.0.0.0", 4),
            ("127.0.0.0", 8),
            ("203.0.113.3", 32),
            ("10.42.3.0", 24),
        ] {
            assert!(
                via.contains(&Route {
                    table: VIA_2,
                    to: To::Onward,
                    net: net.parse().unwrap(),
                    bits
                }),
                "{net}"
            );
        }
        // The one to nowhere has the same, but no way out.
        assert_eq!(of(NOWHERE).len(), via.len() - 1);
        assert!(of(NOWHERE).iter().all(|r| !matches!(r.to, To::Server(_))));
        // No table of a server that isn't in use.
        assert!(of(VIA_3).is_empty());
        assert!(tables(&config(None)).contains(&VIA_3) && !tables(&config(None)).contains(&254));
    }

    #[test]
    fn a_service_without_settings_is_blocked_and_waits() {
        let mut s = Sim::new(None);
        s.config.services.clear();
        let p = s.pass();
        assert_eq!(p.rules, [rule("10.42.1.7", NOWHERE)].into());
        assert!(p.ready.is_empty());
    }

    /// A replica that's gone from the list may still run (deleted by
    /// force): its rule stays a minute. Then the address is anyone's.
    #[test]
    fn a_gone_replicas_rule_lingers() {
        let mut s = Sim::new(None);
        s.pass();
        s.replicas.clear();
        for _ in 0..60 {
            s.pass();
            assert_eq!(s.rules, [rule("10.42.1.7", VIA_2)]);
            s.now += secs(1);
        }
        s.pass();
        assert_eq!(s.rules, []);
        // Back within the minute (another replica has the address): a new
        // minute when that one goes.
        let mut s = Sim::new(None);
        s.pass();
        s.replicas.clear();
        s.pass();
        s.now += secs(50);
        s.replicas = vec![replica("b", &["10.42.1.7"])];
        assert_eq!(s.pass().ready[&"10.42.1.7".parse::<IpAddr>().unwrap()], "b");
        s.replicas.clear();
        s.now += secs(50);
        s.pass();
        assert_eq!(s.rules.len(), 1);
    }

    /// After a restart the list still has addresses from before it.
    #[test]
    fn addresses_from_before_a_restart_arent_trusted() {
        let mut s = Sim::new(None);
        s.replicas[0].fresh = false;
        let p = s.pass();
        assert!(p.rules.is_empty() && p.ready.is_empty(), "nobody's yet");
        // One with a rule (the clock moved, say) keeps it.
        s.rules = vec![rule("10.42.1.7", VIA_2)];
        let p = s.pass();
        assert_eq!(p.rules, [rule("10.42.1.7", VIA_2)].into());
        assert!(p.ready.is_empty());
        // Two claim one address: neither starts, and it leads nowhere.
        let mut s = Sim::new(None);
        s.replicas.push(replica("b", &["10.42.1.7"]));
        let p = s.pass();
        assert_eq!(p.rules, [rule("10.42.1.7", NOWHERE)].into());
        assert!(p.ready.is_empty());
    }

    #[test]
    fn what_it_says_of_a_service() {
        let mut s = Sim::new(Some("server-3"));
        let none = HashMap::new();
        let p = s.pass();
        let state = |s: &Sim, ready: &HashMap<IpAddr, String>| {
            s.k.states(&s.config, &s.replicas, ready)["svc_a"].clone()
        };
        assert_eq!(state(&s, &none).state, "starting");
        assert_eq!(
            state(&s, &p.ready),
            State {
                state: "active".into(),
                server: Some("server-2".into())
            }
        );
        s.run(10, &["server-3"]);
        assert_eq!(
            state(&s, &p.ready),
            State {
                state: "backup".into(),
                server: Some("server-3".into())
            }
        );
        s.run(10, &[]);
        assert_eq!(
            state(&s, &none),
            State {
                state: "blocked".into(),
                server: None
            }
        );
        assert_eq!(s.k.to_check(&s.config, &s.replicas).len(), 2);
    }
}
