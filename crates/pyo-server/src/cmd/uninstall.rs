//! `pyo-server uninstall` on a sandbox server: what `sandbox.sh
//! --uninstall` does. Sandboxes end, Tailscale stays, and so does the user
//! `pyo-sandbox`.

use crate::{
    cmd::sandbox::{
        BIN, CERT_SERVICE, CERT_TIMER, DATA, ETC, LIB, OLD_PORT, TLS_PORT, UNIT, here,
    },
    host::{firewall, tailscale},
    state,
    sys::{Ctx, Problem, executable},
};

/// The processes named `name` whose working directory is under `under`.
pub fn processes_in(ctx: &Ctx, name: &str, under: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(ctx.path("/proc")) else {
        return Vec::new();
    };
    let mut pids: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
        .filter(|pid| {
            let comm = ctx.read(&format!("/proc/{pid}/comm")).unwrap_or_default();
            let cwd = std::fs::read_link(ctx.path(&format!("/proc/{pid}/cwd")))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            comm.trim() == name && cwd.starts_with(&format!("{under}/"))
        })
        .collect();
    pids.sort();
    pids
}

/// What is mounted under `under`, deepest first.
pub fn mounts_under(ctx: &Ctx, under: &str) -> Vec<String> {
    let info = ctx.read("/proc/self/mountinfo").unwrap_or_default();
    let mut points: Vec<String> = info
        .lines()
        .filter_map(|l| l.split_whitespace().nth(4))
        .filter(|p| p.starts_with(&format!("{under}/")))
        .map(str::to_owned)
        .collect();
    points.sort();
    points.reverse();
    points
}

/// The iptables rules the daemon added to `chain` (they carry its
/// comment), as the arguments that delete each.
pub fn own_rules(listed: &str) -> Vec<Vec<String>> {
    listed
        .lines()
        .filter(|l| l.contains("--comment pyo-sandbox "))
        .filter_map(|l| l.strip_prefix("-A "))
        .map(|rule| {
            std::iter::once("-D".to_owned())
                .chain(rule.split_whitespace().map(str::to_owned))
                .collect()
        })
        .collect()
}

pub fn run(ctx: &Ctx, dry_run: bool) -> Result<(), Problem> {
    if !here(ctx) {
        ctx.ui
            .line("This machine has no Pyo sandbox daemon. Nothing was changed.");
        return Ok(());
    }
    if dry_run {
        let sandboxes = processes_in(ctx, "firecracker", DATA).len();
        ctx.ui.line("Dry run: nothing is changed. This removes the Pyo sandbox daemon:");
        ctx.ui.line(&format!("  - stops pyo-sandbox and ends its sandboxes ({sandboxes} running on Firecracker, and any on gVisor)"));
        ctx.ui.line("  - removes its network namespaces, its nftables table and the iptables and ufw rules it added");
        for f in [UNIT, BIN, CERT_SERVICE, CERT_TIMER, LIB, ETC, DATA, state::DIR] {
            if ctx.path(f).exists() {
                ctx.ui.line(&format!("  - removes {f}"));
            }
        }
        ctx.ui.line("Tailscale and the pyo-sandbox user stay.");
        return Ok(());
    }
    ctx.ui.say("Removing the Pyo sandbox daemon");
    // One at a time: the certificate's timer is there only with an edge
    // domain, and systemctl refuses a list with a unit it doesn't have,
    // which left the daemon running.
    ctx.run(&["systemctl", "disable", "--now", "pyo-sandbox"]);
    ctx.run(&["systemctl", "disable", "--now", "pyo-sandbox-cert.timer"]);
    // Its sandboxes: the VMs it started outlive it by design.
    for pid in processes_in(ctx, "firecracker", DATA) {
        ctx.run(&["kill", "-9", pid.as_str()]);
    }
    // gVisor's sandboxes, their disks and network namespaces.
    let runsc = format!("{LIB}/runsc");
    if executable(&ctx.path(&runsc)) {
        let root = format!("--root={DATA}/runsc");
        for c in ctx.run(&[runsc.as_str(), root.as_str(), "list", "--quiet"]).text().lines() {
            ctx.run(&[runsc.as_str(), root.as_str(), "delete", "--force", c.trim()]);
        }
    }
    for m in mounts_under(ctx, DATA) {
        if !ctx.run(&["umount", m.as_str()]).ok {
            ctx.run(&["umount", "-l", m.as_str()]);
        }
    }
    for line in ctx.run(&["ip", "netns", "list"]).text().lines() {
        let name = line.split_whitespace().next().unwrap_or("");
        let numbered = name
            .strip_prefix("pyosbx")
            .is_some_and(|n| n.bytes().next().is_some_and(|b| b.is_ascii_digit()));
        if numbered {
            ctx.run(&["ip", "netns", "del", name]);
        }
    }
    // Its firewall rules: the nftables table, and the iptables rules it
    // adds when another firewall drops forwarded traffic.
    ctx.run(&["nft", "delete", "table", "inet", "pyo_sandbox"]);
    if ctx.has("iptables") {
        for chain in ["FORWARD", "DOCKER-USER"] {
            let listed = ctx.run(&["iptables", "-w", "-S", chain]).text();
            for rule in own_rules(&listed) {
                let mut argv = vec!["iptables", "-w"];
                argv.extend(rule.iter().map(String::as_str));
                ctx.run(&argv);
            }
        }
    }
    for f in [UNIT, BIN, CERT_SERVICE, CERT_TIMER] {
        let _ = std::fs::remove_file(ctx.path(f));
    }
    ctx.run(&["systemctl", "daemon-reload"]);
    for d in [LIB, ETC, DATA, state::DIR] {
        let _ = std::fs::remove_dir_all(ctx.path(d));
    }
    if firewall::active(ctx) {
        let rule = |port: &'static str| ["in", "on", "tailscale0", "to", "any", "port", port, "proto", "tcp"];
        firewall::delete(ctx, &rule(OLD_PORT));
        firewall::delete(ctx, &rule(TLS_PORT));
        // Only the edge rules Pyo added: they carry its comment.
        if firewall::status(ctx).contains("Pyo sandbox edge") {
            firewall::delete(ctx, &["80/tcp"]);
            firewall::delete(ctx, &["443/tcp"]);
        }
    }
    ctx.ui.ok_line("Removed the Pyo sandbox daemon");
    if ctx.has("tailscale") && tailscale::ip(ctx).is_some() {
        ctx.ui.line(
            "This machine is still on your tailnet. You can remove it in the Tailscale admin console.",
        );
    }
    Ok(())
}
