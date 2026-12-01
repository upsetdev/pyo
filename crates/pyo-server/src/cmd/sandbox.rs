//! `pyo-server sandbox`: makes this machine a Pyo sandbox server, or
//! updates its daemon. What deploy/sandbox.sh does, step for step, with
//! the same files, units, timers, firewall rules and messages
//! (docs/pyo-server.md, inventory 2.6).
//!
//! The sandbox files are this release's (or this development build's),
//! checked before anything changes: release.json against its signature,
//! then the files against the SHA-256 it lists for this processor. The
//! server joins the tailnet (not without Tailscale), gets an HTTPS
//! certificate for its name there, and the daemon trades the one-time code
//! for its config at Pyo. The code is used as late as possible: after the
//! download, the tailnet and the detection.
//!
//! Run again with the same token after a failure past the join, it goes
//! on: the code was used, and the daemon's config for that server is
//! there. A run without a token on a joined server updates the daemon.
//! Running sandboxes keep running.

use std::{
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use pyo_proto::setup;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    host::{firewall, tailscale},
    release::{self, Build, Files},
    state::State,
    steps,
    sys::{Ctx, Get, Problem, cannot_write, executable},
    ui::Dot,
};

pub const LIB: &str = "/usr/local/lib/pyo-sandbox";
pub const BIN: &str = "/usr/local/bin/pyo-sandbox";
pub const ETC: &str = "/etc/pyo-sandbox";
pub const DATA: &str = "/var/lib/pyo-sandbox";
pub const UNIT: &str = "/etc/systemd/system/pyo-sandbox.service";
pub const CERT_SERVICE: &str = "/etc/systemd/system/pyo-sandbox-cert.service";
pub const CERT_TIMER: &str = "/etc/systemd/system/pyo-sandbox-cert.timer";
pub const CONFIG: &str = "/etc/pyo-sandbox/config.json";
pub const JOIN: &str = "/etc/pyo-sandbox/join.json";
pub const LOCAL: &str = "/etc/pyo-sandbox/local.json";
pub const TAILNET_DIR: &str = "/etc/pyo-sandbox/tailnet";
pub const REPORTED: &str = "/var/lib/pyo-sandbox/reported";
/// Where downloads are unpacked, gone after each run. Not in /tmp, which
/// may not run programs.
pub const WORK: &str = "/var/lib/pyo-server/work";
/// The plain HTTP port Pyo called before 0.52.0.
pub const OLD_PORT: &str = "7070";
/// The daemon's HTTPS on its tailnet name.
pub const TLS_PORT: &str = "7443";
const FILES: [&str; 5] = ["pyo-sandbox", "pyo-envd", "firecracker", "jailer", "vmlinux"];

const UNIT_TEXT: &str = include_str!("../../assets/pyo-sandbox.service");
const CERT_SERVICE_TEXT: &str = include_str!("../../assets/pyo-sandbox-cert.service");
const CERT_TIMER_TEXT: &str = include_str!("../../assets/pyo-sandbox-cert.timer");

/// What a run is asked: the token's details (or sandbox.sh's flags), and
/// this server's own settings.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ask {
    /// The token's, or the flags'. No code: an update.
    pub join: setup::Sandbox,
    pub edge_domain: Option<String>,
    pub edge_cert: Option<String>,
    pub edge_key: Option<String>,
    pub bundle: Option<String>,
    pub bundle_sha256: Option<String>,
    pub gvisor_bundle: Option<String>,
    /// Files are used unchecked.
    pub dev: bool,
    /// sandbox.sh's flags came instead of a token.
    pub flags: bool,
}

// ── Checking what was asked ──

fn all(s: &str, ok: impl Fn(u8) -> bool) -> bool {
    s.bytes().all(ok)
}

/// `^<scheme>[A-Za-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$`
pub fn url_ok(url: &str, scheme: &str) -> bool {
    let Some(rest) = url.strip_prefix(scheme) else {
        return false;
    };
    let (host_port, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    !host.is_empty()
        && all(host, |b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && port.is_none_or(|p| (1..=5).contains(&p.len()) && all(p, |b| b.is_ascii_digit()))
        && all(path, |b| b.is_ascii_alphanumeric() || b"._~/-".contains(&b))
}

/// Plain http:// to a tailnet IPv4 address (100.64.0.0/10): a self-hosted
/// Pyo before it has its HTTPS name. WireGuard encrypts it.
pub fn tailnet_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let (ip, port) = match rest.split_once(':') {
        Some((ip, p)) => (ip, Some(p)),
        None => (rest, None),
    };
    let octets: Vec<&str> = ip.split('.').collect();
    octets.len() == 4
        && octets
            .iter()
            .all(|o| (1..=3).contains(&o.len()) && all(o, |b| b.is_ascii_digit()))
        && octets[0] == "100"
        && octets[1].parse::<u32>().is_ok_and(|n| (64..=127).contains(&n))
        && port.is_none_or(|p| (1..=5).contains(&p.len()) && all(p, |b| b.is_ascii_digit()))
}

/// A DNS label: `^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$`.
pub fn label_ok(s: &str) -> bool {
    let b = s.as_bytes();
    let inner = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    (1..=63).contains(&b.len())
        && inner(b[0])
        && inner(b[b.len() - 1])
        && all(s, |c| inner(c) || c == b'-')
}

/// `^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z][a-z0-9-]{0,62}$`
pub fn domain_ok(s: &str) -> bool {
    let labels: Vec<&str> = s.split('.').collect();
    let Some((last, rest)) = labels.split_last() else {
        return false;
    };
    !rest.is_empty()
        && rest.iter().all(|l| label_ok(l))
        && (1..=63).contains(&last.len())
        && last.as_bytes()[0].is_ascii_lowercase()
        && all(last, |c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// Up to 8 base64url keys, comma separated.
pub fn keys_ok(s: &str) -> bool {
    let keys: Vec<&str> = s.split(',').collect();
    keys.len() <= 8
        && keys.iter().all(|k| {
            (16..=128).contains(&k.len())
                && all(k, |b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

fn hex_ok(s: &str, lengths: std::ops::RangeInclusive<usize>) -> bool {
    lengths.contains(&s.len()) && all(s, |b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn full_path(f: &str) -> bool {
    f.starts_with('/') && !f.contains(['"', '\\'])
}

/// The server's daemon config, when it has joined: `[ -s config.json ]`.
fn config(ctx: &Ctx) -> Option<Value> {
    if !ctx.filled(CONFIG) {
        return None;
    }
    Some(
        ctx.read(CONFIG)
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null),
    )
}

/// What was asked, checked and in its one form, or what's wrong with it.
pub fn check(ctx: &Ctx, mut ask: Ask) -> Result<Ask, Problem> {
    let wrong = |s: String| -> Result<Ask, Problem> { Err(Problem::new(s)) };
    if ask.join.relay && ask.join.tailscale_key.is_some() {
        return wrong(
            "--tailscale-key and --no-tailscale don't go together. Copy the full command from Pyo."
                .into(),
        );
    }
    if ask.edge_domain.is_none() {
        ask.edge_domain = ask.join.edge_domain.clone();
    }
    if let Some(d) = &ask.edge_domain {
        let d = d.trim_end_matches('.').to_ascii_lowercase();
        if !d.is_empty() && !domain_ok(&d) {
            return wrong(format!("\"{d}\" isn't a domain, like sbx.example.com."));
        }
        ask.edge_domain = Some(d).filter(|d| !d.is_empty());
    }
    if ask.edge_domain.is_none() && (ask.edge_cert.is_some() || ask.edge_key.is_some()) {
        return wrong("--edge-cert and --edge-key go with --edge-domain.".into());
    }
    for f in [&ask.edge_cert, &ask.edge_key].into_iter().flatten() {
        if !full_path(f) {
            return wrong(format!("\"{f}\" isn't a full path, like /etc/ssl/sbx.pem."));
        }
    }
    if let Some(sum) = &ask.bundle_sha256 {
        let sum = sum.to_ascii_lowercase();
        if !hex_ok(&sum, 64..=64) {
            return wrong("--bundle-sha256 takes the files' SHA-256: 64 hex digits.".into());
        }
        ask.bundle_sha256 = Some(sum);
    }
    if ask.join.code.is_empty() && config(ctx).is_some() {
        return Ok(ask);
    }
    if ask.join.code.is_empty() && !ask.flags {
        return wrong(
            "This machine isn't a sandbox server yet. Copy the command for it from Sandbox servers in Pyo."
                .into(),
        );
    }
    let j = &mut ask.join;
    if [&j.pyo_url, &j.server_id, &j.name, &j.code, &j.command_keys]
        .iter()
        .any(|v| v.is_empty())
    {
        return wrong(
            "Copy the full command from Pyo: it has --pyo-url, --command-key, --server, --name and --code."
                .into(),
        );
    }
    j.pyo_url = j.pyo_url.trim_end_matches('/').to_owned();
    if !url_ok(&j.pyo_url, "https://")
        && !tailnet_url(&j.pyo_url)
        && !(ask.dev && url_ok(&j.pyo_url, "http://"))
    {
        return wrong(format!(
            "\"{}\" isn't Pyo's HTTPS address. Copy the full command from Pyo.",
            j.pyo_url
        ));
    }
    if !keys_ok(&j.command_keys) {
        return wrong("The command key is wrong. Copy the full command from Pyo.".into());
    }
    if !(1..=64).contains(&j.server_id.len())
        || !all(&j.server_id, |b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
        })
    {
        return wrong(format!("\"{}\" isn't a sandbox server ID.", j.server_id));
    }
    if !hex_ok(&j.code, 16..=256) {
        return wrong("The join code is wrong. Copy the full command from Pyo.".into());
    }
    if !label_ok(&j.name) {
        return wrong(format!(
            "\"{}\" isn't a server name: lowercase letters, digits and dashes.",
            j.name
        ));
    }
    Ok(ask)
}

/// A server that joined at Pyo's tailnet door before 0.52.0: Pyo no longer
/// calls it, and it no longer joins that way.
pub fn needs_update() -> Problem {
    Problem::new(
        "This server joined Pyo the old way and needs an update. Press Update on it in Pyo, then run the command it shows here.",
    )
}

// ── Files ──

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

/// A .tar.gz into a fresh directory.
fn unpack(tgz: &Path, dir: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    let gz = flate2::read::GzDecoder::new(std::fs::File::open(tgz)?);
    tar::Archive::new(gz).unpack(dir)
}

/// A directory and everything in it.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&src, &dst)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&src)?, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// `src` into place at `dst` by way of `staged`, so a running program
/// keeps its file until it restarts.
fn place(ctx: &Ctx, src: &Path, staged: &str, dst: &str, mode: u32) -> Result<(), Problem> {
    let (staged_path, dst_path) = (ctx.path(staged), ctx.path(dst));
    let _ = std::fs::remove_file(&staged_path);
    std::fs::copy(src, &staged_path)
        .and_then(|_| {
            std::fs::set_permissions(&staged_path, std::fs::Permissions::from_mode(mode))
        })
        .and_then(|()| std::fs::rename(&staged_path, &dst_path))
        .map_err(|e| cannot_write(dst, &e))
}

/// `install -d -m <mode>`.
fn dir(ctx: &Ctx, absolute: &str, mode: u32) -> Result<(), Problem> {
    let p = ctx.path(absolute);
    std::fs::create_dir_all(&p)
        .and_then(|()| std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)))
        .map_err(|e| cannot_write(absolute, &e))
}

// ── A run ──

struct Run<'c, 'a> {
    ctx: &'c Ctx<'a>,
    ask: Ask,
    /// Works without Tailscale.
    relay: bool,
    files: Option<Files>,
    work: PathBuf,
    uid: u32,
    gid: u32,
    ts_ip: String,
    ts_host: String,
    ts_name: String,
    /// The detection's report, as the daemon printed it.
    capability: Vec<u8>,
}

/// The detection's report, the parts this reads.
#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub runtime: String,
    pub kvm: String,
    pub boot_ms: String,
    pub reason: String,
}

pub fn report(json: &[u8]) -> Report {
    let v: Value = serde_json::from_slice(json).unwrap_or(Value::Null);
    let field = |k: &str| match &v[k] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    Report {
        runtime: field("runtime"),
        kvm: field("kvm"),
        boot_ms: field("bootMs"),
        reason: field("reason"),
    }
}

/// The daemon's settings for the detection alone: no keys, nothing listens.
pub fn detect_config(uid: u32, gid: u32) -> String {
    format!(
        "{{\"serverId\": \"detect\", \"listen\": \"127.0.0.1:{OLD_PORT}\", \"root\": \"{DATA}\",\n \"firecracker\": \"{LIB}/firecracker\", \"jailer\": \"{LIB}/jailer\", \"kernel\": \"{LIB}/vmlinux\",\n \"envd\": \"{LIB}/pyo-envd\", \"runsc\": \"{LIB}/runsc\", \"keys\": [], \"jailUid\": {uid}, \"jailGid\": {gid}}}\n"
    )
}

/// This server's own settings: the sandboxes' network and, with an edge
/// domain, the edge proxy on 80 and 443.
pub fn local_config(edge: Option<(&str, &str, &str)>) -> String {
    let mut s = String::from(
        "{\n  \"network\": {\"pool\": \"198.18.0.0/16\", \"dns\": [\"1.1.1.1\", \"8.8.8.8\"], \"blocked\": []}",
    );
    if let Some((domain, cert, key)) = edge {
        s.push_str(&format!(
            ",\n  \"edge\": {{\"domain\": \"{domain}\", \"https\": \"0.0.0.0:443\", \"http\": \"0.0.0.0:80\", \"cert\": \"{cert}\", \"key\": \"{key}\"}}"
        ));
    }
    s.push_str("\n}\n");
    s
}

/// The daemon's unit. KillMode=process: stopping or updating the daemon
/// stops only the daemon, and the sandboxes (VMs it started) keep running.
pub fn unit(relay: bool) -> String {
    let after = if relay {
        "network-online.target"
    } else {
        "network-online.target tailscaled.service"
    };
    UNIT_TEXT.replace("@AFTER@", after)
}

pub fn cert_service(name: &str) -> String {
    CERT_SERVICE_TEXT.replace("@NAME@", name)
}

pub fn cert_timer() -> &'static str {
    CERT_TIMER_TEXT
}

/// A JSON string, for the join file.
fn js(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

impl Run<'_, '_> {
    fn files(&mut self) -> Result<&Files, Problem> {
        if self.files.is_none() {
            self.files = Some(release::signed(self.ctx)?);
        }
        Ok(self.files.as_ref().expect("just set"))
    }

    fn release_file(&self, file: &str) -> String {
        release::release_url(self.ctx, &self.ctx.build.version(), file)
    }

    /// The sum under `key` of release.json, or why it can't be checked.
    fn signed_sum(&mut self, key: &str, what: &str) -> Result<String, Problem> {
        let arch = self.ctx.arch.to_owned();
        let sums_of = self.ctx.build.sums_of();
        self.files()?.sum(key, &arch).ok_or_else(|| {
            Problem::new(format!(
                "{sums_of} doesn't list {what} checksum, so {} can't be checked. Use a newer release.",
                if key == "sandbox" { "they" } else { "it" }
            ))
        })
    }

    /// A tarball into `tgz`: from a file, a development build's blob, or a
    /// download, then checked against `sum`.
    fn fetch(
        &mut self,
        src: Option<String>,
        sum: Option<String>,
        default_file: &str,
        what: &Fetch,
    ) -> Result<PathBuf, Problem> {
        let ctx = self.ctx;
        let tgz = self.work.join(what.tgz);
        let dev_build = matches!(ctx.build, Build::Dev { .. });
        match src {
            Some(file) if Path::new(&file).is_file() => {
                std::fs::copy(&file, &tgz).map_err(|e| {
                    Problem::with(
                        format!("Couldn't read {file}. Check {}, or run the same command again.", what.flag),
                        e.to_string(),
                    )
                })?;
            }
            None if dev_build && sum.is_some() => {
                ctx.ui.start(what.step);
                let sum = sum.clone().unwrap_or_default();
                let files = self.files()?;
                files.blob(ctx, &sum, &tgz).map_err(|why| {
                    Problem::with(
                        format!(
                            "Couldn't download the development build's {} from ghcr.io. Run the same command again.",
                            what.dev_name
                        ),
                        why,
                    )
                })?;
                ctx.ui.ok();
            }
            other => {
                let url = other.unwrap_or_else(|| self.release_file(default_file));
                ctx.ui.start(what.step);
                let mut get = Get::new(&url);
                get.http = true;
                ctx.get(&get, Some(&tgz)).map_err(|why| {
                    Problem::with(
                        format!(
                            "Couldn't download {} from {url}. Check this machine's internet connection and run the same command again.",
                            what.download_name
                        ),
                        why,
                    )
                })?;
                ctx.ui.ok();
            }
        }
        match sum {
            Some(sum) => {
                if sha256_file(&tgz).ok().as_deref() != Some(sum.as_str()) {
                    return Err(Problem::new(format!(
                        "{} match their checksum. Run the same command again.",
                        what.dont
                    )));
                }
            }
            None => ctx.ui.line(what.unchecked),
        }
        Ok(tgz)
    }

    /// The sandbox server's files, checked, before anything changes:
    /// pyo-sandbox, pyo-envd, firecracker, jailer and vmlinux.
    fn fetch_bundle(&mut self) -> Result<(), Problem> {
        let mut sum = self.ask.bundle_sha256.clone();
        if sum.is_none() && !self.ask.dev {
            sum = Some(self.signed_sum("sandbox", "the sandbox files'")?);
        }
        let arch = self.ctx.arch;
        let tgz = self.fetch(
            self.ask.bundle.clone(),
            sum,
            &format!("pyo-sandbox-linux-{arch}.tar.gz"),
            &BUNDLE,
        )?;
        let dir = self.work.join("bundle");
        unpack(&tgz, &dir).map_err(|e| {
            Problem::with(
                "The sandbox files aren't a .tar.gz. Check --bundle, or run the same command again.",
                e.to_string(),
            )
        })?;
        for f in FILES {
            if !std::fs::metadata(dir.join(f)).is_ok_and(|m| m.len() > 0) {
                return Err(Problem::new(format!("The sandbox files have no {f}.")));
            }
        }
        Ok(())
    }

    /// gVisor's runsc and its gvisor-bin/, checked, for a server without
    /// KVM.
    fn fetch_gvisor(&mut self) -> Result<(), Problem> {
        let sum = if self.ask.dev {
            None
        } else {
            Some(self.signed_sum("sandboxGvisor", "gVisor's")?)
        };
        let arch = self.ctx.arch;
        let tgz = self.fetch(
            self.ask.gvisor_bundle.clone(),
            sum,
            &format!("pyo-sandbox-gvisor-linux-{arch}.tar.gz"),
            &GVISOR,
        )?;
        let dir = self.work.join("gvisor");
        unpack(&tgz, &dir).map_err(|e| {
            Problem::with(
                "gVisor's files aren't a .tar.gz. Run the same command again.",
                e.to_string(),
            )
        })?;
        let runsc = std::fs::metadata(dir.join("runsc")).is_ok_and(|m| m.len() > 0);
        if !runsc || !dir.join("gvisor-bin").is_dir() {
            return Err(Problem::new("gVisor's files have no runsc."));
        }
        Ok(())
    }

    /// runsc finds gvisor-bin/ next to itself. Into place by rename, so
    /// running sandboxes keep the binaries they started with.
    fn install_gvisor(&self) -> Result<(), Problem> {
        let ctx = self.ctx;
        dir(ctx, LIB, 0o755)?;
        let staged = ctx.path(&format!("{LIB}/.gvisor-bin.new"));
        let live = ctx.path(&format!("{LIB}/gvisor-bin"));
        let _ = std::fs::remove_dir_all(&staged);
        copy_dir(&self.work.join("gvisor/gvisor-bin"), &staged)
            .and_then(|()| match std::fs::remove_dir_all(&live) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            })
            .and_then(|()| std::fs::rename(&staged, &live))
            .map_err(|e| cannot_write(&format!("{LIB}/gvisor-bin"), &e))?;
        place(
            ctx,
            &self.work.join("gvisor/runsc"),
            &format!("{LIB}/.runsc.new"),
            &format!("{LIB}/runsc"),
            0o755,
        )
    }

    fn add_gvisor(&mut self) -> Result<(), Problem> {
        self.fetch_gvisor()?;
        self.install_gvisor()
    }

    fn join_tailnet(&mut self) -> Result<(), Problem> {
        let ctx = self.ctx;
        if !ctx.has("tailscale") {
            ctx.ui.start("Installing Tailscale…");
            tailscale::install(ctx)?;
            ctx.ui.ok();
        }
        if !ctx.run(&["systemctl", "enable", "--now", "tailscaled"]).ok {
            return Err(Problem::new(
                "Tailscale didn't start. Run the same command again.",
            ));
        }
        if tailscale::ip(ctx).is_none() {
            let key = self
                .ask
                .join
                .tailscale_key
                .clone()
                .filter(|k| !k.is_empty())
                .ok_or_else(|| {
                    Problem::new("Not on your tailnet yet: copy the full command from Pyo.")
                })?;
            tailscale::up(ctx, &key, &self.ask.join.name)?;
        }
        tailscale::lock_wait(ctx)?;
        self.ts_ip = tailscale::ip(ctx).ok_or_else(|| {
            Problem::new(
                "This machine didn't join your tailnet. Copy a fresh command from Pyo and run it again.",
            )
        })?;
        // One of Pyo's on the team's tailnet (tag:pyo). A machine that
        // was on another tailnet before isn't moved.
        let me = tailscale::me(ctx).filter(|m| m.pyo).ok_or_else(|| {
            Problem::new(
                "This machine is on a tailnet already, but not as one of Pyo's servers. Run tailscale logout, then the same command again.",
            )
        })?;
        if me.host.is_empty() || !me.name.contains('.') {
            return Err(Problem::new(
                "This machine has no name on your tailnet yet. Run the same command again in a minute.",
            ));
        }
        self.ts_host = me.host;
        self.ts_name = me.name;
        Ok(())
    }

    /// The HTTPS certificate for the server's tailnet name, where the
    /// daemon serves browsers on the tailnet (:7443). The daemon picks up a
    /// new one by itself.
    fn tailnet_cert(&self) -> Result<(), Problem> {
        let ctx = self.ctx;
        dir(ctx, TAILNET_DIR, 0o700)?;
        let msg = format!("Getting an HTTPS certificate for {}…", self.ts_name);
        let cert = format!("{TAILNET_DIR}/cert.pem");
        let key = format!("{TAILNET_DIR}/key.pem");
        // Its key is root's only from the start.
        let argv = [
            "sh",
            "-c",
            "umask 077 && exec \"$@\"",
            "sh",
            "tailscale",
            "cert",
            "--cert-file",
            cert.as_str(),
            "--key-file",
            key.as_str(),
            self.ts_name.as_str(),
        ];
        if steps::quietly(ctx, &msg, &argv).ok {
            return Ok(());
        }
        Err(Problem::new(format!(
            "Couldn't get an HTTPS certificate for {}. Turn on HTTPS certificates in your tailnet's DNS settings, then run the same command again.",
            self.ts_name
        )))
    }

    /// The user the jailer drops each VM to.
    fn make_user(&mut self) -> Result<(), Problem> {
        let ctx = self.ctx;
        if !ctx.run(&["id", "-u", "pyo-sandbox"]).ok {
            ctx.run(&[
                "useradd",
                "--system",
                "--no-create-home",
                "--home-dir",
                "/nonexistent",
                "--shell",
                "/usr/sbin/nologin",
                "pyo-sandbox",
            ]);
        }
        let id = |flag: &str| ctx.run(&["id", flag, "pyo-sandbox"]).text().parse::<u32>();
        match (id("-u"), id("-g")) {
            (Ok(uid), Ok(gid)) => {
                (self.uid, self.gid) = (uid, gid);
                Ok(())
            }
            _ => Err(Problem::new(
                "Couldn't make the system user pyo-sandbox. Run the same command again.",
            )),
        }
    }

    /// Into place by rename, so a running daemon keeps its binary until it
    /// restarts.
    fn install_files(&self) -> Result<(), Problem> {
        let ctx = self.ctx;
        for d in [LIB, ETC, DATA] {
            dir(ctx, d, 0o755)?;
        }
        let from = self.work.join("bundle");
        for f in ["pyo-envd", "firecracker", "jailer"] {
            place(ctx, &from.join(f), &format!("{LIB}/.{f}.new"), &format!("{LIB}/{f}"), 0o755)?;
        }
        place(ctx, &from.join("vmlinux"), &format!("{LIB}/.vmlinux.new"), &format!("{LIB}/vmlinux"), 0o644)?;
        place(ctx, &from.join("pyo-sandbox"), &format!("{BIN}.new"), BIN, 0o755)
    }

    /// The detection once.
    fn detect_once(&mut self) -> Result<Report, Problem> {
        let ctx = self.ctx;
        let config = format!("{WORK}/detect.json");
        ctx.write(&config, detect_config(self.uid, self.gid).as_bytes(), 0o644)?;
        let out = steps::quietly(
            ctx,
            "Checking what this server can run…",
            &[BIN, "detect", "--config", config.as_str()],
        );
        if !out.ok {
            return Err(Problem::new(
                "Couldn't check what this server can run. Run the same command again.",
            ));
        }
        self.capability = out.stdout;
        Ok(report(&self.capability))
    }

    /// What this server can run. Without Firecracker it gets gVisor and is
    /// checked again. Stops here, before the code is used, when it can run
    /// neither.
    fn detect(&mut self) -> Result<String, Problem> {
        let mut r = self.detect_once()?;
        if r.runtime != "firecracker" && !executable(&self.ctx.path(&format!("{LIB}/runsc"))) {
            self.add_gvisor()?;
            r = self.detect_once()?;
        }
        let boot = if r.boot_ms.is_empty() { "?" } else { r.boot_ms.as_str() };
        let (dot, line, short) = match (r.runtime.as_str(), r.kvm.as_str()) {
            ("firecracker", "native") => (
                Dot::Green,
                format!("Firecracker on KVM. A test VM booted in {boot} ms."),
                "Firecracker on KVM",
            ),
            ("firecracker", _) => (
                Dot::Yellow,
                format!("Firecracker on nested KVM. A test VM booted in {boot} ms, so sandboxes start slower."),
                "Firecracker on nested KVM",
            ),
            ("gvisor", _) => (
                Dot::Yellow,
                "gVisor, because this server has no usable KVM.".to_owned(),
                "gVisor",
            ),
            _ => {
                let reason = if r.reason.is_empty() {
                    "It has neither KVM nor gVisor."
                } else {
                    r.reason.as_str()
                };
                return Err(Problem::new(format!(
                    "This server can't run sandboxes. {reason}"
                )));
            }
        };
        self.ctx.ui.dot(dot, &line);
        Ok(short.to_owned())
    }

    /// The join file: the daemon's join request without its key, root's
    /// only. Without Tailscale there's no address or names to send.
    fn join_file(&self) -> String {
        let j = &self.ask.join;
        let mut capability = String::from_utf8_lossy(&self.capability).into_owned();
        if capability.trim().is_empty() {
            capability = "null\n".into();
        }
        format!(
            "{{\"pyoUrl\": {}, \"serverId\": {}, \"code\": {}, \"commandKeys\": {}, \"address\": {}, \"hostname\": {}, \"tailnetName\": {}, \"relay\": {}, \"jailUid\": {}, \"jailGid\": {}, \"capability\": {capability}}}\n",
            js(&j.pyo_url),
            js(&j.server_id),
            js(&j.code),
            js(&j.command_keys),
            js(&self.ts_ip),
            js(&self.ts_host),
            js(&self.ts_name),
            self.relay,
            self.uid,
            self.gid,
        )
    }

    /// The daemon joins Pyo over HTTPS. The code and the command keys go
    /// to it in a root-only file, never in its arguments. It makes its own
    /// key, trades the code for its config and writes it. Its last line
    /// says why when it fails.
    fn join_outbound(&self) -> Result<(), Problem> {
        let ctx = self.ctx;
        dir(ctx, ETC, 0o755)?;
        ctx.write(JOIN, self.join_file().as_bytes(), 0o600)?;
        ctx.ui.start(&format!("Joining Pyo as {}…", self.ask.join.name));
        let out = ctx.run_env(&[BIN, "join", "--config", CONFIG, "--join", JOIN], &[("RUST_LOG", "off")]);
        let _ = std::fs::remove_file(ctx.path(JOIN));
        let again = "This server couldn't join Pyo. Copy a fresh command from Pyo and run it again.";
        if !out.ok {
            return Err(Problem::new(
                steps::last_line(&out).unwrap_or_else(|| again.to_owned()),
            ));
        }
        if config(ctx).is_none() {
            return Err(Problem::new(again));
        }
        ctx.ui.ok();
        Ok(())
    }

    /// Written on the first run and whenever an edge domain is given.
    /// Otherwise kept, with whatever was changed in it by hand.
    fn write_local_config(&self) -> Result<(), Problem> {
        let ctx = self.ctx;
        let cert = self.ask.edge_cert.clone().unwrap_or(format!("{ETC}/edge/cert.pem"));
        let key = self.ask.edge_key.clone().unwrap_or(format!("{ETC}/edge/key.pem"));
        let domain = self.ask.edge_domain.as_deref();
        if ctx.filled(LOCAL) && domain.is_none() {
            return Ok(());
        }
        let edge = domain.map(|d| (d, cert.as_str(), key.as_str()));
        ctx.write(LOCAL, local_config(edge).as_bytes(), 0o644)?;
        let Some(domain) = domain else { return Ok(()) };
        if ctx.filled(&cert) && ctx.filled(&key) {
            ctx.ui.line(&format!(
                "Sandbox ports are served at https://<port>-<sandbox>.{domain}."
            ));
        } else {
            ctx.ui.line(&format!(
                "Sandbox ports are served at http://<port>-<sandbox>.{domain} until there's a certificate."
            ));
            ctx.ui.line(&format!(
                "Get one in Pyo if Cloudflare has the domain. Or put a certificate for *.{domain} at {cert} and its key at {key}."
            ));
        }
        Ok(())
    }

    fn edge_on(&self) -> bool {
        self.ctx.read(LOCAL).is_some_and(|t| t.contains("\"edge\""))
    }

    /// A timer that renews the certificate twice a day. tailscale cert
    /// gets a new one only when it's close to running out.
    fn write_cert_units(&self) -> Result<(), Problem> {
        let ctx = self.ctx;
        ctx.write(CERT_SERVICE, cert_service(&self.ts_name).as_bytes(), 0o644)?;
        ctx.write(CERT_TIMER, cert_timer().as_bytes(), 0o644)?;
        ctx.run(&["systemctl", "daemon-reload"]);
        ctx.run(&["systemctl", "enable", "--now", "pyo-sandbox-cert.timer"]);
        Ok(())
    }

    /// A server off the tailnet: no certificate, and no timer for it.
    /// Tailscale itself stays.
    fn remove_cert_units(&self) {
        let ctx = self.ctx;
        let there = [CERT_TIMER, CERT_SERVICE, TAILNET_DIR]
            .iter()
            .any(|p| ctx.path(p).exists());
        if !there {
            return;
        }
        ctx.run(&["systemctl", "disable", "--now", "pyo-sandbox-cert.timer"]);
        let _ = std::fs::remove_file(ctx.path(CERT_SERVICE));
        let _ = std::fs::remove_file(ctx.path(CERT_TIMER));
        let _ = std::fs::remove_dir_all(ctx.path(TAILNET_DIR));
        ctx.run(&["systemctl", "daemon-reload"]);
    }

    /// The daemon over the tailnet only (HTTPS, :7443), and the edge proxy
    /// (80 and 443) to everyone when it's on. The plain HTTP port Pyo
    /// called before 0.52.0 closes. Without Tailscale nothing listens for
    /// the daemon's API, so its port closes too.
    fn firewall(&self) -> Result<(), Problem> {
        let ctx = self.ctx;
        let daemon = ["in", "on", "tailscale0", "to", "any", "port", TLS_PORT, "proto", "tcp"];
        if firewall::active(ctx) {
            if self.relay {
                firewall::delete(ctx, &daemon);
            } else {
                firewall::allow(ctx, &daemon, "Pyo sandbox daemon over Tailscale")?;
            }
            firewall::delete(ctx, &["in", "on", "tailscale0", "to", "any", "port", OLD_PORT, "proto", "tcp"]);
            if self.edge_on() {
                firewall::allow(ctx, &["80/tcp"], "Pyo sandbox edge")?;
                firewall::allow(ctx, &["443/tcp"], "Pyo sandbox edge")?;
            }
        } else if self.edge_on() {
            ctx.ui.line(
                "If a firewall is in front of this server, open TCP 80 and 443 to it for sandbox ports.",
            );
        }
        Ok(())
    }

    /// The daemon answers its health check over HTTPS on its tailnet name.
    /// Without Tailscale nothing here can ask it, so it's up once Pyo took
    /// a report from the daemon running now: it notes that in `reported`.
    fn daemon_up(&self) -> bool {
        let ctx = self.ctx;
        if self.relay {
            let pid = ctx
                .run(&["systemctl", "show", "-p", "MainPID", "--value", "pyo-sandbox"])
                .text();
            return !pid.is_empty()
                && pid != "0"
                && ctx.read(REPORTED).is_some_and(|r| r.trim() == pid);
        }
        let url = format!("https://{}:{TLS_PORT}/v1/health", self.ts_name);
        let resolve = format!("{}:{TLS_PORT}:{}", self.ts_name, self.ts_ip);
        let mut get = Get::new(&url);
        get.resolve = Some(&resolve);
        get.seconds = 2;
        get.retries = 0;
        ctx.http.get(&get, None).is_ok()
    }

    /// Its log shows only when it doesn't start.
    fn start_daemon(&self) -> Result<(), Problem> {
        let ctx = self.ctx;
        ctx.run(&["systemctl", "daemon-reload"]);
        ctx.run(&["systemctl", "enable", "pyo-sandbox"]);
        let _ = std::fs::remove_file(ctx.path(REPORTED));
        // A restart systemd refuses is a daemon that didn't start.
        let restarted = ctx.run(&["systemctl", "restart", "pyo-sandbox"]).ok;
        let mut up = || self.daemon_up();
        if restarted && steps::wait_until(ctx, "Starting the sandbox daemon…", 60, true, &mut up) {
            return Ok(());
        }
        let journal = ctx.run(&["journalctl", "-u", "pyo-sandbox", "-n", "20", "--no-pager"]);
        steps::show_tail(ctx, &journal);
        if self.relay && ctx.run(&["systemctl", "is-active", "--quiet", "pyo-sandbox"]).ok {
            return Err(Problem::new(
                "The sandbox daemon started but can't reach Pyo. Its last log lines are above. Check this server's internet connection and run the same command again.",
            ));
        }
        Err(Problem::new(
            "The sandbox daemon didn't start. Its last log lines are above. Run the same command again.",
        ))
    }

    /// This binary is the one its release lists. A mixed-up file is said,
    /// not stopped: a bad one wouldn't run this check.
    fn own_sum(&self) {
        let (Some(files), Build::Release(v)) = (&self.files, &self.ctx.build) else {
            return;
        };
        let Some(want) = files.sum("server", &format!("linux-{}", self.ctx.arch)) else {
            return;
        };
        if sha256_file(&self.ctx.exe).is_ok_and(|got| got != want) {
            self.ctx.ui.dot(
                Dot::Yellow,
                &format!("This pyo-server isn't the one Pyo {v} lists. Run the command from Pyo again to get it."),
            );
        }
    }
}

/// How a tarball is named in messages.
struct Fetch {
    tgz: &'static str,
    flag: &'static str,
    step: &'static str,
    dev_name: &'static str,
    download_name: &'static str,
    dont: &'static str,
    unchecked: &'static str,
}

const BUNDLE: Fetch = Fetch {
    tgz: "bundle.tar.gz",
    flag: "--bundle",
    step: "Downloading the sandbox files…",
    dev_name: "sandbox files",
    download_name: "the sandbox files",
    dont: "The sandbox files don't",
    unchecked: "The sandbox files aren't checked (--dev).",
};

const GVISOR: Fetch = Fetch {
    tgz: "gvisor.tar.gz",
    flag: "--gvisor-bundle",
    step: "Downloading gVisor…",
    dev_name: "gVisor files",
    download_name: "gVisor",
    dont: "gVisor's files don't",
    unchecked: "gVisor's files aren't checked (--dev).",
};

/// This machine can be a sandbox server.
fn check_system(ctx: &Ctx) -> Result<(), Problem> {
    if !matches!(ctx.arch, "x86_64" | "aarch64") {
        return Err(Problem::new(format!(
            "Sandbox servers are x86-64 or arm64, and this is {}.",
            ctx.arch
        )));
    }
    for tool in ["curl", "systemctl", "mkfs.ext4", "debugfs"] {
        if !ctx.has(tool) {
            return Err(Problem::new(format!(
                "{tool} is missing. Install it and run this again."
            )));
        }
    }
    if ctx.has("k3s") || ctx.path("/var/lib/rancher/k3s").is_dir() {
        return Err(Problem::new(
            "This machine runs k3s, so it's a cluster's server. Sandbox servers run nothing else: use another machine.",
        ));
    }
    Ok(())
}

/// `HH:MM` UTC of a time in ms since 1970.
fn clock_time(ms: u64) -> String {
    let t = pyo_verify::status::rfc3339((ms / 1000) as i64);
    t[11..16].to_owned()
}

/// Makes this machine a sandbox server, or updates its daemon.
pub fn run(ctx: &Ctx, ask: Ask) -> Result<(), Problem> {
    let ask = check(ctx, ask)?;
    let before = config(ctx);
    let code = !ask.join.code.is_empty();
    // A server from before 0.52.0 joins again with its Update command.
    let outbound = !ask.join.pyo_url.is_empty()
        || before
            .as_ref()
            .is_some_and(|c| c.get("outbound").is_some());
    if !outbound {
        return Err(needs_update());
    }
    let mut state = State::load(ctx);
    let mark = setup::mark(&ask.join.code);
    // The same command again, after its join: the code is used, and the
    // daemon's config for this server is there.
    let resume = code
        && state.str("joined") == Some(mark.as_str())
        && before
            .as_ref()
            .is_some_and(|c| c["serverId"] == ask.join.server_id.as_str());
    let now_ms = (ctx.clock.now().max(0) as u64) * 1000;
    if code && !resume && ask.join.expires_at > 0 && now_ms > ask.join.expires_at {
        return Err(Problem::new(format!(
            "This command expired at {} UTC. Copy a new one from Pyo.",
            clock_time(ask.join.expires_at)
        )));
    }
    check_system(ctx)?;
    // Whether it works without Tailscale: joining that way now, or, on a
    // run without a code, joined that way before. A command with a code
    // always says which way it joins.
    let relay = ask.join.relay
        || (!code
            && before
                .as_ref()
                .is_some_and(|c| c["outbound"]["relay"] == true));
    let work = ctx.path(WORK);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| cannot_write(WORK, &e))?;
    let mut run = Run {
        ctx,
        ask,
        relay,
        files: None,
        work: work.clone(),
        uid: 0,
        gid: 0,
        ts_ip: String::new(),
        ts_host: String::new(),
        ts_name: String::new(),
        capability: Vec::new(),
    };
    let result = run.go(&mut state, code, resume, &mark);
    let _ = std::fs::remove_dir_all(&work);
    state.save(ctx);
    result
}

impl Run<'_, '_> {
    fn go(&mut self, state: &mut State, code: bool, resume: bool, mark: &str) -> Result<(), Problem> {
        let ctx = self.ctx;
        state.set("kind", "sandbox");
        self.fetch_bundle()?;
        self.own_sum();
        if !self.relay {
            self.join_tailnet()?;
            self.tailnet_cert()?;
        }
        self.make_user()?;
        self.install_files()?;
        // A gVisor server's runsc follows the release too.
        if executable(&ctx.path(&format!("{LIB}/runsc"))) {
            self.add_gvisor()?;
        }
        let runtime = self.detect()?;
        state.set("runtime", runtime);
        if code && !resume {
            self.join_outbound()?;
            state.set("joined", mark);
        } else if code {
            ctx.ui.say(&format!("Joined Pyo as {} before: going on", self.ask.join.name));
        } else {
            ctx.ui.say("Joined before: updating the daemon");
        }
        if let Some(c) = config(ctx) {
            if let Some(id) = c["serverId"].as_str() {
                state.set("server", id);
            }
            if let Some(url) = c["outbound"]["pyoUrl"].as_str() {
                state.set("pyoUrl", url);
            }
        }
        if code {
            state.set("name", self.ask.join.name.as_str());
        }
        state.set("tailnetName", self.ts_name.as_str());
        state.set("release", ctx.build.version().to_string());
        self.write_local_config()?;
        ctx.write(UNIT, unit(self.relay).as_bytes(), 0o644)?;
        if self.relay {
            self.remove_cert_units();
        } else {
            self.write_cert_units()?;
        }
        self.firewall()?;
        self.start_daemon()?;
        if code {
            ctx.ui.ok_line(&format!(
                "{} is a sandbox server now. It shows up in Pyo in a few seconds.",
                self.ask.join.name
            ));
        } else {
            ctx.ui
                .ok_line("The sandbox daemon is updated. Its sandboxes kept running.");
        }
        if self.relay {
            ctx.ui.line("The terminal and files open in Pyo.");
        }
        Ok(())
    }
}

/// Whether this machine is a sandbox server: anything of the daemon's is
/// here.
pub fn here(ctx: &Ctx) -> bool {
    [UNIT, BIN, LIB, ETC, DATA, CERT_SERVICE, CERT_TIMER]
        .iter()
        .any(|p| ctx.path(p).exists())
}

#[cfg(test)]
#[path = "sandbox_tests.rs"]
mod tests;
