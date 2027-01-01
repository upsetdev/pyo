//! `pyo-server connect`: this machine becomes a cluster's first server,
//! with k3s and Pyo's agent, in place of connect.sh (docs/pyo-server.md,
//! 2.4). Without a token on a connected server: the refresh under
//! **Refresh this cluster**, with Pyo's address and the agent's token read
//! from the agent already here.

use std::path::Path;

use base64::Engine as _;
use pyo_proto::setup;
use serde_json::Value;

use crate::{
    cmd::sandbox::{CONFIG as SANDBOX_CONFIG, UNIT as SANDBOX_UNIT},
    host::{
        apparmor, firewall, gpu,
        k3s::{self, pin},
        kube::{self, Kube, PYO_HERE},
        registries, tailscale,
    },
    release::{self, Build},
    state::State,
    steps,
    sys::{Ctx, Get, Problem, cannot_write},
    ui::Dot,
};

pub const AUTO_UPDATE_FILE: &str = "/etc/pyo/auto-update";
pub const INSTALL_URL_FILE: &str = "/etc/pyo/install-url";
/// The machine Pyo runs on: its own timers connect it, and it keeps no
/// verifier and no install address.
pub const OWN_SERVER: &str = "/usr/local/lib/pyo/connect-this-machine.sh";
pub const VERIFY_BIN: &str = "/usr/local/bin/pyo-verify";
pub const K3S_CONFIG: &str = "/etc/rancher/k3s/config.yaml";
const WORK: &str = "/var/lib/pyo-server/work";
/// The cluster's own registry (`--local-registry`): the same objects
/// connect.sh applies (a test keeps them equal).
pub const LOCAL_REGISTRY: &str = include_str!("../../assets/local-registry.yaml");

/// What `pyo-server connect` is asked.
#[derive(Debug, Default, Clone)]
pub struct Ask {
    pub connect: setup::Connect,
    /// `--auto-update` (Some(true)) or `--no-auto-update`. None: the last
    /// run's choice stays.
    pub auto_update: Option<bool>,
}

/// Where Pyo is may be plain http only on a private address: this machine,
/// a private network, the tailnet, the cluster. The agent's token travels
/// there.
pub fn api_ok(url: &str) -> bool {
    if url.strip_prefix("https://").is_some_and(|r| !r.is_empty()) {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let h = rest.split(['/', '?', '#']).next().unwrap_or("");
    let h = h.rsplit('@').next().unwrap_or("");
    let h = if let Some(v6) = h.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        h.split(':').next().unwrap_or("")
    };
    let h = h.to_ascii_lowercase();
    let h = h.trim_end_matches('.');
    let octets: Vec<&str> = h.split('.').collect();
    if octets.len() == 4 && octets.iter().all(|o| (1..=3).contains(&o.len()) && o.bytes().all(|b| b.is_ascii_digit())) {
        let n: Vec<u32> = octets.iter().map(|o| o.parse().unwrap_or(999)).collect();
        return n[0] == 127
            || n[0] == 10
            || (n[0] == 192 && n[1] == 168)
            || (n[0] == 172 && (16..=31).contains(&n[1]))
            || (n[0] == 100 && (64..=127).contains(&n[1]));
    }
    h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".svc")
        || h.contains(".svc.")
        || h.ends_with(".cluster.local")
        || h.ends_with(".ts.net")
        || h == "::1"
        || ((h.starts_with("fc") || h.starts_with("fd")) && h.contains(':'))
}

fn hex_ok(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// An `http://` address with its tailnet name as its IP.
fn tailnet_url(ctx: &Ctx, url: &str) -> String {
    let Some(rest) = url.strip_prefix("http://") else { return url.to_owned() };
    let end = rest.find('/').unwrap_or(rest.len());
    format!("http://{}{}", tailscale::hostport(ctx, &rest[..end]), &rest[end..])
}

fn hostname(ctx: &Ctx) -> String {
    ctx.run(&["hostname"]).text()
}

/// A value of the agent's Secret, decoded.
fn agent_secret(ctx: &Ctx, key: &str) -> String {
    let jsonpath = format!("jsonpath={{.data.{key}}}");
    let out = ctx.run_secret(&["k3s", "kubectl", "-n", "pyo-system", "get", "secret", "pyo-agent", "-o", &jsonpath]);
    base64::engine::general_purpose::STANDARD
        .decode(out.text().as_bytes())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default()
}

/// The install address an earlier run kept, when it is one.
fn install_url_kept(ctx: &Ctx) -> Option<String> {
    let u = ctx.read(INSTALL_URL_FILE)?;
    let u = u.lines().next()?.trim().trim_end_matches('/').to_owned();
    ((u.starts_with("https://") && u.len() > 8) || (u.starts_with("http://") && u.len() > 7)).then_some(u)
}

/// What holds ports 80 and 443 here, which Pyo Gateway would otherwise
/// take over: k3s's Traefik, another load balancer or host port in k3s,
/// or a program others reach (nginx, Apache, Caddy). Pyo's own gateway
/// doesn't count, nor a program only this machine or the tailnet reaches.
#[derive(Debug, Default, PartialEq)]
pub struct WebPorts {
    pub by80: Option<String>,
    pub by443: Option<String>,
}

impl WebPorts {
    fn taken(&mut self, port: &str, by: &str) {
        let slot = match port {
            "80" => &mut self.by80,
            "443" => &mut self.by443,
            _ => return,
        };
        if slot.is_none() {
            *slot = Some(if by.is_empty() { "?".into() } else { by.to_owned() });
        }
    }

    pub fn busy(&self) -> bool {
        self.by80.is_some() || self.by443.is_some()
    }

    /// The line that says so.
    pub fn line(&self) -> String {
        let what = match (&self.by80, &self.by443) {
            (Some(_), None) => "Port 80 is",
            (None, Some(_)) => "Port 443 is",
            _ => "Ports 80 and 443 are",
        };
        let by = self
            .by80
            .as_ref()
            .or(self.by443.as_ref())
            .filter(|b| *b != "?")
            .map(|b| format!(" by {b}"))
            .unwrap_or_default();
        format!("{what} in use{by}. Public traffic stays off, so your sites keep working.")
    }
}

/// What a Service or pod in k3s is, by its name.
pub fn web_user(ns: &str, name: &str) -> String {
    if name.contains("traefik") {
        "Traefik".into()
    } else if ns == "ingress-nginx" || name.contains("ingress-nginx") {
        "ingress-nginx".into()
    } else if name.contains("nginx") {
        "nginx".into()
    } else if name.contains("caddy") {
        "Caddy".into()
    } else if name.contains("haproxy") {
        "HAProxy".into()
    } else {
        name.to_owned()
    }
}

/// The program, as `ss -p` shows it: `users:(("nginx",pid=1,fd=6))`.
pub fn web_program(users: &str) -> String {
    let n = users
        .strip_prefix("users:((\"")
        .and_then(|r| r.split('"').next())
        .unwrap_or("");
    match n {
        _ if n.starts_with("nginx") => "nginx".into(),
        "apache2" | "httpd" => "Apache".into(),
        "caddy" => "Caddy".into(),
        "traefik" => "Traefik".into(),
        "haproxy" => "HAProxy".into(),
        "docker-proxy" => "Docker".into(),
        other => other.to_owned(),
    }
}

/// Whether a listening address is one others reach: not loopback, not the
/// tailnet.
fn reached(addr: &str) -> bool {
    let a = addr.split('%').next().unwrap_or("");
    let tailnet_v4 = a
        .strip_prefix("100.")
        .and_then(|r| r.split('.').next())
        .and_then(|o| o.parse::<u32>().ok())
        .is_some_and(|o| (64..=127).contains(&o));
    !(a.starts_with("127.")
        || a == "[::1]"
        || a.starts_with("[::ffff:127.")
        || tailnet_v4
        || a.starts_with("[fd7a:115c:a1e0:"))
}

pub fn web_ports(ctx: &Ctx) -> WebPorts {
    let mut w = WebPorts::default();
    let k = Kube::K3s;
    if ctx.has("k3s") && k.ready(ctx) {
        for s in k.items(ctx, &["services", "-A"]) {
            let (ns, name) = (kube::namespace(&s), kube::name(&s));
            if s["spec"]["type"] != "LoadBalancer" || name.is_empty() || ns == "pyo-gateway" {
                continue;
            }
            for p in s["spec"]["ports"].as_array().into_iter().flatten() {
                w.taken(&p["port"].to_string(), &web_user(ns, name));
            }
        }
        let pods = k.items(
            ctx,
            &["pods", "-A", "--field-selector=status.phase!=Succeeded,status.phase!=Failed"],
        );
        for p in pods {
            let (ns, name) = (kube::namespace(&p), kube::name(&p));
            if name.is_empty() || ns == "pyo-gateway" || name.starts_with("svclb-") {
                continue;
            }
            for c in p["spec"]["containers"].as_array().into_iter().flatten() {
                for port in c["ports"].as_array().into_iter().flatten() {
                    w.taken(&port["hostPort"].to_string(), &web_user(ns, name));
                }
            }
        }
        if k.has(ctx, &["-n", "kube-system", "helmcharts.helm.cattle.io", "traefik"])
            && !k.has(ctx, &["-n", "kube-system", "service", "traefik"])
        {
            w.taken("80", "Traefik");
            w.taken("443", "Traefik");
        }
    }
    let ss = ctx.run(&["ss", "-Hltnp", "( sport = :80 or sport = :443 )"]);
    for line in String::from_utf8_lossy(&ss.stdout).lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (Some(local), Some(proc_)) = (fields.get(3), fields.last()) else { continue };
        let Some((addr, port)) = local.rsplit_once(':') else { continue };
        if reached(addr) {
            w.taken(port, &web_program(proc_));
        }
    }
    w
}

/// cert-manager and Envoy Gateway that Pyo didn't install: another
/// install would be replaced, or fight with Pyo's. A line for each.
pub fn foreign_operators(ctx: &Ctx) -> Vec<&'static str> {
    let k = Kube::K3s;
    let chart_owner = |name: &str| -> Option<bool> {
        let c = k.json(ctx, &["-n", "kube-system", "helmcharts.helm.cattle.io", name])?;
        Some(kube::label(&c, "app.kubernetes.io/managed-by") == "pyo")
    };
    let deployed_in = |label: &str| -> Vec<String> {
        k.items(ctx, &["deployments", "-A", "-l", label])
            .iter()
            .map(|d| kube::namespace(d).to_owned())
            .filter(|n| !n.is_empty())
            .collect()
    };
    let mut out = Vec::new();
    let owner = chart_owner("cert-manager");
    let mut found = owner == Some(false);
    for ns in deployed_in("app.kubernetes.io/name=cert-manager") {
        if !(owner == Some(true) && ns == "cert-manager") {
            found = true;
        }
    }
    if owner.is_none() && k.has(ctx, &["crd", "certificates.cert-manager.io"]) {
        found = true;
    }
    if found {
        out.push("This server already runs cert-manager that Pyo didn't install. Pyo won't change it. Remove it, or connect a server without it.");
    }
    let owner = chart_owner("envoy-gateway");
    let mut found = owner == Some(false);
    for ns in deployed_in("control-plane=envoy-gateway") {
        if !(ns == "pyo-gateway" && owner != Some(false)) {
            found = true;
        }
    }
    if let Some(crd) = k.json(ctx, &["crd", "envoyproxies.gateway.envoyproxy.io"])
        && kube::label(&crd, "app.kubernetes.io/managed-by") != "pyo"
    {
        found = true;
    }
    if found {
        out.push("This server already runs Envoy Gateway that Pyo didn't install. Pyo won't change it. Remove it, or connect a server without it.");
    }
    out
}

fn no_foreign_operators(ctx: &Ctx) -> Result<(), Problem> {
    let found = foreign_operators(ctx);
    if found.is_empty() {
        return Ok(());
    }
    for l in &found[..found.len() - 1] {
        ctx.ui.err_line(l);
    }
    Err(Problem::new(*found.last().expect("not empty")))
}

/// The HTTP status of a failed download, from curl's words. None: no
/// answer at all.
fn status_of(why: &str) -> Option<u16> {
    let at = why.find("returned error: ").map(|i| i + "returned error: ".len())?;
    why[at..].get(..3)?.parse().ok()
}

/// The machine is one this command can set up.
fn check_system(ctx: &Ctx) -> Result<(), Problem> {
    if ctx.arch != "x86_64" {
        return Err(Problem::new(format!(
            "Pyo's agent is built for x86-64 (amd64), and this machine is {}.",
            ctx.arch
        )));
    }
    if !ctx.has("curl") {
        return Err(Problem::new("curl is missing. Install it and run this again."));
    }
    if ctx.path(SANDBOX_CONFIG).exists() || ctx.path(SANDBOX_UNIT).exists() {
        return Err(Problem::new(
            "This machine is a sandbox server. Sandbox servers run nothing else: use another machine, or take it off first with pyo-server uninstall.",
        ));
    }
    Ok(())
}

/// Whether this is a cluster's first server Pyo connected: k3s and the
/// agent are here.
pub fn connected(ctx: &Ctx) -> bool {
    ctx.has("k3s") && Kube::K3s.has(ctx, &["-n", "pyo-system", "deployment", "pyo-agent"])
}

struct Run<'c, 'a> {
    ctx: &'c Ctx<'a>,
    api: String,
    token: String,
    install_url: String,
    registry: Option<(String, String)>,
    local_registry: bool,
    tailscale_key: Option<String>,
    /// The refresh: the agent's own address and token.
    from_agent: bool,
    own_server: bool,
    auto_update: Option<bool>,
    ts_ip: String,
    ts_name: String,
    host: String,
}

pub fn run(ctx: &Ctx, ask: Ask) -> Result<(), Problem> {
    let c = ask.connect;
    let own_server = ctx.path(OWN_SERVER).exists();
    let mut r = Run {
        ctx,
        api: c.api.trim_end_matches('/').to_owned(),
        token: c.connect_token.clone(),
        install_url: c.install_url.clone().unwrap_or_default().trim_end_matches('/').to_owned(),
        registry: c.registry.as_ref().map(|r| (r.host.clone(), r.token.clone())),
        local_registry: c.local_registry,
        tailscale_key: c.tailscale_key.clone().filter(|k| !k.is_empty()),
        from_agent: false,
        own_server,
        auto_update: ask.auto_update,
        ts_ip: String::new(),
        ts_name: String::new(),
        host: String::new(),
    };
    // Without them, on a cluster that's connected already: bring its
    // agent's install up to date with Pyo.
    if r.api.is_empty() && r.token.is_empty() && ctx.has("k3s") {
        r.from_agent = true;
        r.api = agent_secret(ctx, "PYO_API_URL").trim_end_matches('/').to_owned();
        r.token = agent_secret(ctx, "PYO_AGENT_TOKEN");
        // The cluster Pyo runs on: its agent reaches Pyo inside the
        // cluster, this machine at Pyo's local address.
        if r.api.starts_with("http://")
            && (r.api.contains(".svc:") || r.api.contains(".svc.cluster.local:"))
        {
            r.api = PYO_HERE.into();
        }
        if r.install_url.is_empty() && !own_server {
            r.install_url = install_url_kept(ctx).unwrap_or_default();
        }
        if !r.api.is_empty() {
            ctx.ui.line("Updating this cluster's Pyo agent.");
        }
    }
    if r.api.is_empty() || r.token.is_empty() {
        return Err(Problem::new(if ctx.has("k3s") {
            "This cluster's agent has no address for Pyo. Copy the command under Refresh this cluster in Pyo and run it here."
        } else {
            "This command is missing parts. Copy the full command from Pyo."
        }));
    }
    if let Some((_, t)) = &r.registry
        && !hex_ok(t)
    {
        return Err(Problem::new("That registry token doesn't look like one from Pyo. Copy the full command from Pyo."));
    }
    for url in [&r.api, &r.install_url] {
        if !url.is_empty() && !api_ok(url) {
            return Err(Problem::new(format!(
                "Pyo's address must be https:// ({url} isn't on a private network or the tailnet)."
            )));
        }
    }
    if !hex_ok(&r.token) {
        return Err(Problem::new(
            "That token doesn't look like one from Pyo. Copy the full command from Pyo.",
        ));
    }
    let now_ms = (ctx.clock.now().max(0) as u64) * 1000;
    if !r.from_agent && c.expires_at > 0 && now_ms > c.expires_at && !connected(ctx) {
        return Err(Problem::new(format!(
            "This command expired at {} UTC. Copy a new one from Pyo.",
            &pyo_verify::status::rfc3339((c.expires_at / 1000) as i64)[11..16]
        )));
    }
    check_system(ctx)?;
    let work = ctx.path(WORK);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| cannot_write(WORK, &e))?;
    let result = r.go(&work);
    let _ = std::fs::remove_dir_all(&work);
    result
}

impl Run<'_, '_> {
    fn go(&mut self, work: &Path) -> Result<(), Problem> {
        let ctx = self.ctx;
        self.host = hostname(ctx);
        let mut state = State::load(ctx);
        state.set("kind", "cluster");
        state.save(ctx);
        // Tailscale, when Pyo is on the tailnet (or this machine already is).
        if self.tailscale_key.is_some() || ctx.has("tailscale") {
            self.tailnet()?;
        }
        // Automatic updates: off now, on once the agent runs.
        self.auto_update_choice();
        if self.auto_update == Some(false) {
            auto_update_off(ctx);
        }
        self.install_url_keep();
        // Pyo by its tailnet name, now that this machine is on the
        // tailnet: dialled at its IP, which pods reach without MagicDNS.
        self.api = tailnet_url(ctx, &self.api);
        let install = if self.install_url.is_empty() { self.api.clone() } else { self.install_url.clone() };
        self.install_url = tailnet_url(ctx, &install);
        if let Some((host, _)) = &mut self.registry {
            *host = tailscale::hostport(ctx, host);
        }
        // Ports 80 and 443 already in use, on a first connect: Pyo
        // connects with public traffic off.
        let web = if connected(ctx) { WebPorts::default() } else { web_ports(ctx) };
        if ctx.has("k3s") && Kube::K3s.ready(ctx) {
            no_foreign_operators(ctx)?;
        }
        let manifest = work.join("agent.yaml");
        self.fetch_manifest(&manifest, web.busy())?;
        if firewall::active(ctx) {
            if !web.busy() {
                firewall::allow(ctx, &["80/tcp"], "Pyo ingress")?;
                firewall::allow(ctx, &["443/tcp"], "Pyo ingress")?;
            }
            if !self.ts_ip.is_empty() {
                firewall::allow(ctx, &["in", "on", "tailscale0"], "k3s over Tailscale")?;
            }
        }
        apparmor::workaround(ctx)?;
        let gpu = gpu::setup(ctx);
        let registries = match (&self.registry, self.local_registry) {
            (Some((door, token)), _) => registries::merge(ctx, registries::Mode::Door { door, token })?,
            (None, true) => registries::merge(ctx, registries::Mode::Local)?,
            (None, false) => registries::merge(ctx, registries::Mode::Plain).unwrap_or(false),
        };
        if !ctx.has("k3s") {
            self.install_k3s(work, &gpu.labels)?;
        } else {
            let memory = k3s::memory_refresh(ctx, "k3s")?;
            if registries || gpu.toolkit_new || memory {
                ctx.run(&["systemctl", "restart", "k3s"]);
            }
        }
        let mut up = || Kube::K3s.run(ctx, &["get", "nodes"]).ok;
        if !steps::wait_until(ctx, "Starting k3s…", 180, true, &mut up) {
            return Err(Problem::new(
                "k3s didn't start. Restart this machine, then run the same command again.",
            ));
        }
        no_foreign_operators(ctx)?;
        // An existing k3s didn't get the labels at registration.
        if !gpu.labels.is_empty() && Kube::K3s.has(ctx, &["node", &self.host]) {
            let mut args = vec!["label", "node", self.host.as_str(), "--overwrite"];
            args.extend(gpu.labels.iter().map(String::as_str));
            Kube::K3s.run(ctx, &args);
        }
        self.gateway_crds(work)?;
        if self.local_registry {
            self.local_registry_objects(work)?;
        }
        self.apply_agent(&manifest)?;
        let started = steps::quietly(
            ctx,
            "Starting the Pyo agent…",
            &["k3s", "kubectl", "-n", "pyo-system", "rollout", "status", "deployment/pyo-agent", "--timeout=180s"],
        );
        if !started.ok {
            return Err(Problem::new(
                "The Pyo agent didn't start. Run the same command again in a minute.",
            ));
        }
        if self.auto_update == Some(true) {
            self.auto_update_on();
        }
        let mut state = State::load(ctx);
        state.set("release", ctx.build.version().to_string());
        state.set("pyoUrl", self.install_url.as_str());
        state.save(ctx);
        if web.busy() {
            ctx.ui.dot(Dot::Yellow, &web.line());
        }
        ctx.ui.ok_line(&format!(
            "Connected {}. It shows up in Pyo in a few seconds.",
            self.host
        ));
        Ok(())
    }

    fn tailnet(&mut self) -> Result<(), Problem> {
        let ctx = self.ctx;
        if !ctx.has("tailscale") {
            ctx.ui.start("Installing Tailscale…");
            tailscale::install(ctx)?;
            ctx.ui.ok();
        }
        if !ctx.run(&["systemctl", "enable", "--now", "tailscaled"]).ok {
            return Err(Problem::new("Tailscale didn't start. Run the same command again."));
        }
        if tailscale::ip(ctx).is_none() {
            let key = self.tailscale_key.clone().ok_or_else(|| {
                Problem::new("Not on the tailnet yet: copy the full command from Pyo.")
            })?;
            tailscale::up(ctx, &key, &self.host)?;
        }
        tailscale::lock_wait(ctx)?;
        self.ts_ip = tailscale::ip(ctx).ok_or_else(|| {
            Problem::new(
                "This machine didn't join your tailnet. Copy a fresh command from Pyo and run it again.",
            )
        })?;
        self.ts_name = tailscale::me(ctx).map(|m| m.name).unwrap_or_default();
        Ok(())
    }

    /// `--auto-update` is kept for later runs; without either flag the
    /// last run's choice stays. Nothing on the machine Pyo runs on.
    fn auto_update_choice(&mut self) {
        let ctx = self.ctx;
        if self.own_server {
            self.auto_update = None;
            return;
        }
        match self.auto_update {
            Some(on) => {
                let _ = ctx.write(AUTO_UPDATE_FILE, if on { b"on\n" } else { b"off\n" }, 0o644);
            }
            None => {
                self.auto_update = match ctx.read(AUTO_UPDATE_FILE).as_deref().map(str::trim) {
                    Some("on") => Some(true),
                    Some("off") => Some(false),
                    _ => None,
                };
            }
        }
    }

    /// `--install-url` is kept for later runs. A connect without it has
    /// one address for both, so a kept one goes.
    fn install_url_keep(&self) {
        let ctx = self.ctx;
        if self.own_server {
            return;
        }
        if !self.install_url.is_empty() {
            let _ = ctx.write(INSTALL_URL_FILE, format!("{}\n", self.install_url).as_bytes(), 0o644);
        } else if !self.from_agent {
            let _ = std::fs::remove_file(ctx.path(INSTALL_URL_FILE));
        }
    }

    /// [`Kube::pyo_here`], on the machine Pyo runs on.
    fn pyo_here(&self) -> Result<Option<String>, Problem> {
        if !self.own_server || self.install_url != PYO_HERE {
            return Ok(None);
        }
        let to = Kube::K3s.pyo_here(self.ctx);
        to.map(Some).ok_or_else(|| Problem::new("Can't reach Pyo on this machine. Wait a minute, then run the same command again."))
    }

    /// The agent's manifest: Pyo answers and knows this token, before
    /// anything is installed.
    fn fetch_manifest(&self, to: &Path, busy: bool) -> Result<(), Problem> {
        let ctx = self.ctx;
        let url = format!(
            "{}/install/agent.yaml?token={}{}",
            self.install_url,
            self.token,
            if busy { "&webPorts=busy" } else { "" }
        );
        let mut get = Get::new(&url);
        get.http = self.install_url.starts_with("http://");
        let here = self.pyo_here()?;
        get.connect_to = here.as_deref();
        get.seconds = 30;
        get.retries = 0;
        let Err(why) = ctx.get(&get, Some(to)) else { return Ok(()) };
        let at = &self.install_url;
        let plain = match status_of(&why) {
            Some(404) => format!("Pyo at {at} doesn't know this token. Was the cluster removed, or the token rotated? Copy a fresh command from Pyo."),
            Some(409) => "This command was used already. Get a new one in Pyo: open the cluster and show its install command.".to_owned(),
            Some(410) => "This command expired. Get a new one in Pyo: open the cluster and show its install command.".to_owned(),
            Some(code) => format!("Pyo at {at} answered {code} for the agent's manifest. Copy the command from Pyo again and run that."),
            None => {
                let port = at.rsplit(':').next().filter(|p| p.bytes().all(|b| b.is_ascii_digit())).unwrap_or(if at.starts_with("https") { "443" } else { "80" });
                format!("Can't reach Pyo at {at} from this machine. Check that it's on the same network or tailnet and that port {port} is open, then run the same command again.")
            }
        };
        Err(Problem::with(plain, why))
    }

    fn install_k3s(&self, work: &Path, gpu: &[String]) -> Result<(), Problem> {
        let ctx = self.ctx;
        let dir = work.join("k3s");
        ctx.ui.start("Downloading k3s…");
        if let Err(p) = k3s::fetch(ctx, &dir, pin().version) {
            ctx.ui.fail();
            return Err(p);
        }
        ctx.ui.ok();
        // Secrets are encrypted in the datastore. Pyo's gateway answers on
        // 80 and 443, not k3s's Traefik.
        let mut config = "secrets-encryption: true\nsecrets-encryption-provider: secretbox\ndisable:\n  - traefik\n".to_owned();
        if !gpu.is_empty() {
            config.push_str("node-label:\n");
            for l in gpu {
                config.push_str(&format!("  - \"{l}\"\n"));
            }
        }
        ctx.write(K3S_CONFIG, config.as_bytes(), 0o644)?;
        if !self.ts_ip.is_empty() {
            let mut names = vec![self.ts_ip.as_str()];
            if !self.ts_name.is_empty() {
                names.push(&self.ts_name);
            }
            k3s::tailnet_config(ctx, &self.ts_ip, &names)?;
        }
        k3s::small_machine(ctx, "k3s")?;
        k3s::install(ctx, "Installing k3s…", &dir, &["server"], &[])
    }

    /// Pyo Gateway's APIs, before the manifest installs Envoy Gateway:
    /// Envoy Gateway's own, and the Gateway API's standard channel on a
    /// cluster without one. k3s 1.37+ brings its own Gateway API: wait
    /// for that instead.
    fn gateway_crds(&self, work: &Path) -> Result<(), Problem> {
        let ctx = self.ctx;
        let k = Kube::K3s;
        let crd = "customresourcedefinition.apiextensions.k8s.io";
        let api = format!("{crd}/gateways.gateway.networking.k8s.io");
        let udp = format!("{crd}/udproutes.gateway.networking.k8s.io");
        let mut query = "";
        if ctx.path("/var/lib/rancher/k3s/server/manifests/gateway-api-crd.yaml").exists()
            || k.has(ctx, &["-n", "kube-system", "helmchart.helm.cattle.io", "gateway-api-crd"])
        {
            if !k.has(ctx, &[&udp]) {
                let mut there = || k.has(ctx, &[&udp]);
                steps::wait_until(ctx, "Getting the gateway ready…", 180, false, &mut there);
                let tcp = format!("{crd}/tcproutes.gateway.networking.k8s.io");
                if !k
                    .run(ctx, &["wait", "--for=condition=Established", "--timeout=60s", &api, &tcp, &udp])
                    .ok
                {
                    ctx.ui.err_line("k3s hasn't installed the Gateway API yet. Domains start answering once it has.");
                }
            }
        } else if let Some(v) = k.json(ctx, &[&api]) {
            if kube::label(&v, "pyo.dev/gateway-api") == "true" {
                query = "?gatewayApi=1";
            }
        } else {
            query = "?gatewayApi=1";
        }
        let restart = !k.has(ctx, &[&format!("{crd}/backends.gateway.envoyproxy.io")]);
        let file = work.join("gateway-crds.yaml");
        let url = format!("{}/install/gateway-crds.yaml{query}", self.install_url);
        let mut get = Get::new(&url);
        get.http = self.install_url.starts_with("http://");
        let here = self.pyo_here()?;
        get.connect_to = here.as_deref();
        get.seconds = 60;
        get.retries = 3;
        ctx.get(&get, Some(&file)).map_err(|why| {
            Problem::with(
                format!("Couldn't get the gateway's CRDs from Pyo at {}. Run the same command again.", self.install_url),
                why,
            )
        })?;
        let path = file.to_string_lossy().into_owned();
        let applied = k.run(ctx, &["apply", "--server-side", "--force-conflicts", "--field-manager=pyo", "-f", &path]);
        if !applied.ok {
            steps::show_tail(ctx, &applied);
            return Err(Problem::new("Couldn't install the gateway's CRDs. Their errors are above. Run the same command again."));
        }
        if restart && k.has(ctx, &["-n", "pyo-gateway", "deployment", "envoy-gateway"]) {
            k.run(ctx, &["-n", "pyo-gateway", "rollout", "restart", "deployment", "envoy-gateway"]);
        }
        Ok(())
    }

    fn local_registry_objects(&self, work: &Path) -> Result<(), Problem> {
        let ctx = self.ctx;
        let file = work.join("local-registry.yaml");
        std::fs::write(&file, LOCAL_REGISTRY).map_err(|e| cannot_write("the registry's objects", &e))?;
        let path = file.to_string_lossy().into_owned();
        let out = steps::quietly(
            ctx,
            "Setting up this cluster's registry…",
            &["k3s", "kubectl", "apply", "--server-side", "--force-conflicts", "--field-manager=pyo", "-f", &path],
        );
        if !out.ok {
            return Err(Problem::new("Couldn't set up this cluster's registry. Its errors are above. Run the same command again."));
        }
        Ok(())
    }

    /// The agent and the admission policy that holds it to its limits.
    /// Right after k3s starts, or on a small server under load, its API
    /// can take longer than a write is given: each try asks for 2
    /// minutes, and tries go on for 5 minutes. Kubernetes older than 1.30
    /// (no admission policies) goes on without the policy.
    fn apply_agent(&self, manifest: &Path) -> Result<(), Problem> {
        let ctx = self.ctx;
        let k = Kube::K3s;
        let path = manifest.to_string_lossy().into_owned();
        ctx.ui.start("Installing the Pyo agent…");
        let until = ctx.clock.now() + 300;
        let mut delay = 5;
        let mut last = None;
        loop {
            if k.run(ctx, &["get", "--raw=/readyz", "--request-timeout=20s"]).ok {
                let out = k.run(
                    ctx,
                    &["apply", "--server-side", "--force-conflicts", "--field-manager=pyo", "--request-timeout=120s", "-f", &path],
                );
                if out.ok {
                    ctx.ui.ok();
                    return Ok(());
                }
                last = Some(out);
            }
            let minor = k
                .run(ctx, &["version", "-o", "json"])
                .stdout;
            let minor: Option<u32> = serde_json::from_slice::<Value>(&minor)
                .ok()
                .and_then(|v| v["serverVersion"]["minor"].as_str().map(str::to_owned))
                .and_then(|m| m.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok());
            if minor.is_some_and(|m| m < 30) {
                ctx.ui.ok();
                return Ok(());
            }
            if ctx.clock.now() >= until {
                ctx.ui.fail();
                if let Some(out) = &last {
                    steps::show_tail(ctx, out);
                }
                return Err(Problem::new(
                    "Couldn't install the Pyo agent. Run the same command again in a minute.",
                ));
            }
            ctx.clock.sleep(std::time::Duration::from_secs(delay));
            delay = (delay * 2).min(30);
        }
    }

    /// Pyo's verifier, from this release as its signed release.json lists
    /// it. Nothing here stops a connect: a step that fails says so.
    fn auto_update_on(&self) {
        let ctx = self.ctx;
        let Build::Release(v) = &ctx.build else {
            if !ctx.path(VERIFY_BIN).exists() {
                ctx.ui.dot(Dot::Yellow, "Automatic updates aren't available here. They stay off on this server.");
            }
            return;
        };
        ctx.ui.start("Setting up automatic updates…");
        let want = v.to_string();
        let have = if crate::sys::executable(&ctx.path(VERIFY_BIN)) {
            ctx.run(&[ctx.at(VERIFY_BIN).as_str(), "version"]).text()
        } else {
            String::new()
        };
        let newer_or_same = pyo_verify::version::Version::parse(&have).is_some_and(|h| h >= *v);
        let new = if newer_or_same {
            ctx.at(VERIFY_BIN)
        } else {
            let sum = match release::signed(ctx)
                .ok()
                .and_then(|f| f.sum("verifier", &format!("linux-{}", ctx.arch)))
            {
                Some(s) => s,
                None => {
                    ctx.ui.wait(Some("Automatic updates aren't set up. This release doesn't list its verifier."));
                    return;
                }
            };
            let staged = "/usr/local/bin/.pyo-verify.new";
            let url = release::release_url(ctx, v, &format!("pyo-verify-linux-{}", ctx.arch));
            let mut get = Get::new(&url);
            get.seconds = 300;
            get.retries = 2;
            if ctx.get(&get, Some(&ctx.path(staged))).is_err() {
                ctx.ui.wait(Some("Automatic updates aren't set up. The download failed."));
                return;
            }
            if crate::cmd::sandbox::sha256_file(&ctx.path(staged)).ok().as_deref() != Some(sum.as_str()) {
                let _ = std::fs::remove_file(ctx.path(staged));
                ctx.ui.wait(Some("Automatic updates aren't set up. The download didn't match its checksum."));
                return;
            }
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(ctx.path(staged), std::fs::Permissions::from_mode(0o755));
            ctx.at(staged)
        };
        let mut argv = vec![new.as_str(), "install", "--url", self.install_url.as_str()];
        if want.contains("-rc.") {
            argv.extend(["--channel", "rc"]);
        }
        let ok = ctx.run(&argv).ok;
        if new != ctx.at(VERIFY_BIN) {
            let _ = std::fs::remove_file(&new);
        }
        if ok {
            ctx.ui.ok_as("Set up automatic updates");
        } else {
            ctx.ui.wait(Some("Automatic updates couldn't be set up on this server."));
        }
    }
}

/// Removes the verifier from this server. When it can't do that itself,
/// its timer and files go anyway. True when it's gone.
pub fn verify_remove(ctx: &Ctx) -> bool {
    if ctx.run(&[ctx.at(VERIFY_BIN).as_str(), "uninstall"]).ok {
        return true;
    }
    ctx.run(&["systemctl", "disable", "--now", "pyo-verify.timer"]);
    for f in [
        "/etc/systemd/system/pyo-verify.timer",
        "/etc/systemd/system/pyo-verify.service",
        VERIFY_BIN,
        "/usr/local/bin/pyo-verify.previous",
        "/usr/local/bin/pyo-verify.new",
        "/usr/local/bin/.pyo-verify.new",
    ] {
        let _ = std::fs::remove_file(ctx.path(f));
    }
    ctx.run(&["systemctl", "daemon-reload"]);
    !ctx.path(VERIFY_BIN).exists()
}

fn auto_update_off(ctx: &Ctx) {
    if !ctx.path(VERIFY_BIN).exists() {
        return;
    }
    if verify_remove(ctx) {
        ctx.ui.ok_line("Turned off automatic updates");
    } else {
        ctx.ui.dot(Dot::Yellow, "Automatic updates couldn't be turned off on this server.");
    }
}

#[cfg(test)]
#[path = "connect_tests.rs"]
mod tests;
