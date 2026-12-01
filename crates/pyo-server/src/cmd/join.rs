//! `pyo-server join`: this machine joins a cluster as one more server, in
//! place of join.sh (docs/pyo-server.md, 2.5). It never talks to Pyo: the
//! token holds the k3s bootstrap token the cluster's agent made, and the
//! new server reaches the control plane over the tailnet.
//!
//! Without a token, on a joined server: brings what Pyo keeps there up to
//! date (registries.yaml, the memory settings, the AppArmor profile) and
//! restarts k3s-agent once when something changed.

use pyo_proto::setup;

use crate::{
    cmd::sandbox::{CONFIG as SANDBOX_CONFIG, UNIT as SANDBOX_UNIT},
    host::{apparmor, firewall, gpu, k3s, registries, tailscale},
    state::State,
    sys::{Ctx, Problem, cannot_write},
};

/// k3s's unit on a joined server.
pub const UNIT: &str = "k3s-agent";
pub const CONFIG: &str = "/etc/rancher/k3s/config.yaml";
const WORK: &str = "/var/lib/pyo-server/work";

/// What `pyo-server join` is asked: the token's parts, or join.sh's flags.
#[derive(Debug, Default, Clone)]
pub struct Ask {
    pub join: setup::Join,
}

/// Whether k3s-agent is set up here: a server that joined a cluster.
pub fn joined(ctx: &Ctx) -> bool {
    ctx.path("/etc/systemd/system/k3s-agent.service").exists()
}

fn usage() -> Problem {
    Problem::new("This command is missing parts. Copy the full command from Pyo.")
}

/// The machine is one this command can set up.
fn check_system(ctx: &Ctx) -> Result<(), Problem> {
    if ctx.arch != "x86_64" {
        return Err(Problem::new(format!(
            "Pyo's images are built for x86-64 (amd64), and this machine is {}.",
            ctx.arch
        )));
    }
    if !ctx.has("curl") {
        return Err(Problem::new("curl is missing. Install it and run this again."));
    }
    // One machine is one kind of server.
    if ctx.path(SANDBOX_CONFIG).exists() || ctx.path(SANDBOX_UNIT).exists() {
        return Err(Problem::new(
            "This machine is a sandbox server. Sandbox servers run nothing else: use another machine, or take it off first with pyo-server uninstall.",
        ));
    }
    Ok(())
}

/// `HH:MM` UTC of a time in ms since 1970.
fn clock_time(ms: u64) -> String {
    pyo_verify::status::rfc3339((ms / 1000) as i64)[11..16].to_owned()
}

pub fn run(ctx: &Ctx, ask: Ask) -> Result<(), Problem> {
    let j = &ask.join;
    let given = !j.server.is_empty() || !j.k3s_token.is_empty() || !j.name.is_empty();
    if !given {
        if joined(ctx) {
            return refresh(ctx);
        }
        return Err(Problem::new(
            "This machine hasn't joined a cluster. Copy the command under Add server in Pyo and run it here.",
        ));
    }
    if j.server.is_empty() || j.k3s_token.is_empty() || j.name.is_empty() || j.k3s_version.is_empty() {
        return Err(usage());
    }
    if !k3s::version_ok(&j.k3s_version) {
        return Err(Problem::new(format!(
            "This command names k3s {}, which isn't a k3s version. Copy the full command from Pyo.",
            j.k3s_version
        )));
    }
    let now_ms = (ctx.clock.now().max(0) as u64) * 1000;
    if j.expires_at > 0 && now_ms > j.expires_at && !joined(ctx) {
        return Err(Problem::new(format!(
            "This command expired at {} UTC. Copy a new one from Pyo.",
            clock_time(j.expires_at)
        )));
    }
    check_system(ctx)?;
    let work = ctx.path(WORK);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| cannot_write(WORK, &e))?;
    let result = go(ctx, j, &work);
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn go(ctx: &Ctx, j: &setup::Join, work: &std::path::Path) -> Result<(), Problem> {
    let mut state = State::load(ctx);
    state.set("kind", "server");
    state.set("name", j.name.as_str());
    state.save(ctx);
    // Tailscale: the cluster talks over the tailnet.
    if !ctx.has("tailscale") {
        ctx.ui.start("Installing Tailscale…");
        tailscale::install(ctx)?;
        ctx.ui.ok();
    }
    if !ctx.run(&["systemctl", "enable", "--now", "tailscaled"]).ok {
        return Err(Problem::new("Tailscale didn't start. Run the same command again."));
    }
    if tailscale::ip(ctx).is_none() {
        let key = j
            .tailscale_key
            .clone()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| Problem::new("Not on the tailnet yet: copy the full command from Pyo."))?;
        tailscale::up(ctx, &key, &j.name)?;
    }
    tailscale::lock_wait(ctx)?;
    let ts_ip = tailscale::ip(ctx).ok_or_else(|| {
        Problem::new(
            "This machine didn't join the tailnet. Copy a fresh command from Pyo and run it again.",
        )
    })?;
    // The control plane and Pyo's registry door by tailnet name, now that
    // this machine is on the tailnet: k3s and containerd keep their IPs.
    let server = tailscale::host(ctx, &j.server);
    let registry = j
        .registry
        .as_ref()
        .filter(|r| !r.host.is_empty() && !r.token.is_empty())
        .map(|r| (tailscale::hostport(ctx, &r.host), r.token.clone()));
    // Firewall: cluster traffic over the tailnet, web traffic from anywhere.
    if firewall::active(ctx) {
        firewall::allow(ctx, &["in", "on", "tailscale0"], "k3s over Tailscale")?;
        firewall::allow(ctx, &["80/tcp"], "Pyo ingress")?;
        firewall::allow(ctx, &["443/tcp"], "Pyo ingress")?;
    }
    let gpu = gpu::setup(ctx);
    // The cluster's k3s, downloaded and checked before anything changes.
    let dir = work.join("k3s");
    ctx.ui.start("Downloading k3s…");
    if let Err(p) = k3s::fetch(ctx, &dir, &j.k3s_version) {
        ctx.ui.fail();
        return Err(p);
    }
    ctx.ui.ok();
    // Images Pyo builds, through its registry door with the cluster's
    // login, and the fallback for Pyo's own images.
    match &registry {
        Some((door, token)) => {
            registries::merge(ctx, registries::Mode::Door { door, token })?;
        }
        None => {
            let _ = registries::merge(ctx, registries::Mode::Plain);
        }
    }
    k3s::tailnet_config(ctx, &ts_ip, &[])?;
    ctx.write(CONFIG, config(&j.name, &gpu.labels, j.builder).as_bytes(), 0o644)?;
    apparmor::workaround(ctx)?;
    // k3s's memory reserve, as on the cluster's first server: k3s starts
    // with it.
    k3s::small_machine(ctx, UNIT)?;
    let url = format!("https://{server}:6443");
    k3s::install(
        ctx,
        "Installing k3s and joining the cluster…",
        &dir,
        &["agent"],
        &[("K3S_URL", url.as_str()), ("K3S_TOKEN", j.k3s_token.as_str())],
    )?;
    let mut state = State::load(ctx);
    state.set("release", ctx.build.version().to_string());
    state.save(ctx);
    if j.builder {
        ctx.ui.ok_line(&format!(
            "Joined as {}, for builds only. The builder starts on it in a minute.",
            j.name
        ));
    } else {
        ctx.ui.ok_line(&format!(
            "Joined as {}. It shows up in Pyo in a few seconds.",
            j.name
        ));
    }
    Ok(())
}

/// k3s's config: the node's name, its labels, and for a build-only server
/// the label and the taint that keep everything but the builder off it.
pub fn config(name: &str, gpu: &[String], builder: bool) -> String {
    let mut c = format!("node-name: \"{name}\"\nnode-label:\n  - \"pyo/via=tailscale\"\n");
    for l in gpu {
        c.push_str(&format!("  - \"{l}\"\n"));
    }
    if builder {
        c.push_str("  - \"pyo/builder=true\"\nnode-taint:\n  - \"pyo/builder=true:NoSchedule\"\n");
    }
    c
}

/// A joined server brought up to date: what join.sh wrote, as this
/// release writes it. k3s-agent restarts once when something changed.
fn refresh(ctx: &Ctx) -> Result<(), Problem> {
    let registries = registries::merge(ctx, registries::Mode::Plain)?;
    apparmor::workaround(ctx)?;
    let memory = k3s::memory_refresh(ctx, UNIT)?;
    if registries || memory {
        ctx.ui.start("Restarting k3s…");
        if !ctx.run(&["systemctl", "restart", UNIT]).ok {
            ctx.ui.fail();
            return Err(Problem::new(
                "k3s-agent didn't restart. Run sudo systemctl status k3s-agent to see why, then run the same command again.",
            ));
        }
        ctx.ui.ok();
    }
    let mut state = State::load(ctx);
    state.set("kind", "server");
    state.set("release", ctx.build.version().to_string());
    state.save(ctx);
    ctx.ui.ok_line("This server is up to date. Its containers kept running.");
    Ok(())
}

#[cfg(test)]
#[path = "join_tests.rs"]
mod tests;
