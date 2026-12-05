//! `pyo-server tailnet`: a cluster's server joins a tailnet, and k3s moves
//! onto it, in place of `connect.sh --tailnet-only`. With a tailnet named
//! in the token, a machine on another one leaves it first. If k3s doesn't
//! come back on the tailnet, its drop-in goes back as it was, k3s restarts
//! again, and the command exits with 3.
//!
//! It doesn't take the setup lock, as `connect.sh --tailnet-only` didn't.

use pyo_proto::setup;
use serde_json::Value;

use crate::{
    host::{k3s, kube::Kube, tailscale},
    steps,
    sys::{Ctx, Problem},
};

/// How it ended: on the tailnet, or k3s back as it was.
#[derive(Debug, PartialEq)]
pub enum Moved {
    Done,
    PutBack,
}

fn hostname(ctx: &Ctx) -> String {
    ctx.run(&["hostname"]).text()
}

/// The tailnet this machine is on (`tail1234.ts.net`).
fn suffix(ctx: &Ctx) -> String {
    let out = ctx.run(&["tailscale", "status", "--json"]);
    serde_json::from_slice::<Value>(&out.stdout)
        .ok()
        .and_then(|v| v["MagicDNSSuffix"].as_str().map(str::to_owned))
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_owned()
}

pub fn run(ctx: &Ctx, t: setup::Tailnet) -> Result<Moved, Problem> {
    if t.tailscale_key.is_empty() {
        return Err(Problem::new("This command is missing parts. Copy the full command from Pyo."));
    }
    if !ctx.has("curl") {
        return Err(Problem::new("curl is missing. Install it and run this again."));
    }
    let host = hostname(ctx);
    if !ctx.has("tailscale") {
        ctx.ui.start("Installing Tailscale…");
        tailscale::install(ctx)?;
        ctx.ui.ok();
    }
    if !ctx.run(&["systemctl", "enable", "--now", "tailscaled"]).ok {
        return Err(Problem::new("Tailscale didn't start. Run the same command again."));
    }
    // On another tailnet than the one named: logged out of the old one
    // first, so the key puts it on the new one.
    if let Some(want) = t.tailnet.as_deref().map(|s| s.trim_end_matches('.')).filter(|s| !s.is_empty())
        && tailscale::ip(ctx).is_some()
    {
        let now = suffix(ctx);
        if now != want {
            let from = if now.is_empty() { "the old tailnet".to_owned() } else { now };
            ctx.ui.line(&format!("Leaving {from} for {want}."));
            ctx.run(&["tailscale", "logout"]);
        }
    }
    if tailscale::ip(ctx).is_none() {
        tailscale::up(ctx, &t.tailscale_key, &host)?;
    }
    tailscale::lock_wait(ctx)?;
    let ip = tailscale::ip(ctx).ok_or_else(|| {
        Problem::new(
            "This machine didn't join your tailnet. Copy a fresh command from Pyo and run it again.",
        )
    })?;
    let name = tailscale::me(ctx).map(|m| m.name).unwrap_or_default();
    ctx.ui.line(&format!("{host} is on your tailnet."));
    if ctx.has("k3s") && ctx.run(&["systemctl", "is-active", "--quiet", "k3s"]).ok {
        return move_k3s(ctx, &host, &ip, &name);
    }
    Ok(Moved::Done)
}

/// The node's address, as k3s has it.
fn node_ip(ctx: &Ctx, node: &str) -> String {
    Kube::K3s
        .json(ctx, &["node", node])
        .and_then(|v| {
            v["status"]["addresses"]
                .as_array()?
                .iter()
                .find(|a| a["type"] == "InternalIP")
                .and_then(|a| a["address"].as_str().map(str::to_owned))
        })
        .unwrap_or_default()
}

/// The server at `ip` and Ready, then every rollout in pyo-system.
fn ready(ctx: &Ctx, node: &str, ip: &str) -> bool {
    let k = Kube::K3s;
    let mut up = || {
        node_ip(ctx, node) == ip
            && k.run(ctx, &["wait", "--for=condition=Ready", &format!("node/{node}"), "--timeout=5s"]).ok
    };
    if !steps::wait_until(ctx, "Waiting for k3s…", 600, true, &mut up) {
        return false;
    }
    let list = k.run(ctx, &["-n", "pyo-system", "get", "deployments,statefulsets", "-o", "name"]);
    String::from_utf8_lossy(&list.stdout).lines().filter(|l| !l.trim().is_empty()).all(|d| {
        k.run(ctx, &["-n", "pyo-system", "rollout", "status", d.trim(), "--timeout=300s"]).ok
    })
}

fn move_k3s(ctx: &Ctx, host: &str, ip: &str, name: &str) -> Result<Moved, Problem> {
    let old = ctx.read(k3s::TAILNET_CONFIG);
    let mut names = vec![ip];
    if !name.is_empty() {
        names.push(name);
    }
    // A k3s set up by hand may pin its address in its unit, which wins over
    // the drop-in: those flags go (and come back if k3s doesn't move).
    let unit = ctx.read(k3s::SERVER_UNIT);
    let pinned = unit.as_deref().and_then(k3s::without_address_flags);
    let node = host.to_ascii_lowercase();
    let wrote = k3s::tailnet_config(ctx, ip, &names)?;
    if !wrote && pinned.is_none() && node_ip(ctx, &node) == ip {
        return Ok(Moved::Done);
    }
    if let Some(text) = &pinned {
        ctx.write(k3s::SERVER_UNIT, text.as_bytes(), 0o644)?;
        ctx.run(&["systemctl", "daemon-reload"]);
        ctx.ui.line("k3s's own settings kept it on another address. Pyo took them out.");
    }
    ctx.ui.line("Moving k3s to your tailnet. It restarts once. Services keep running.");
    ctx.run(&["systemctl", "restart", "k3s"]);
    if ready(ctx, &node, ip) {
        // Flannel's address for this server, as other servers reach it.
        Kube::K3s.run(
            ctx,
            &["annotate", "node", &node, "--overwrite", &format!("flannel.alpha.coreos.com/public-ip={ip}")],
        );
        ctx.ui.line("k3s is on your tailnet.");
        return Ok(Moved::Done);
    }
    ctx.ui.err_line("k3s didn't come back on your tailnet. Putting it back.");
    match old {
        Some(text) => ctx.write(k3s::TAILNET_CONFIG, text.as_bytes(), 0o644)?,
        None => {
            let _ = std::fs::remove_file(ctx.path(k3s::TAILNET_CONFIG));
        }
    }
    if let (Some(_), Some(text)) = (&pinned, &unit) {
        ctx.write(k3s::SERVER_UNIT, text.as_bytes(), 0o644)?;
        ctx.run(&["systemctl", "daemon-reload"]);
    }
    ctx.run(&["systemctl", "restart", "k3s"]);
    let was = node_ip(ctx, &node);
    ready(ctx, &node, &was);
    ctx.ui.line("k3s couldn't move to the tailnet, so it's back as it was.");
    Ok(Moved::PutBack)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{Kit, out};

    const KEY: &str = "tskey-auth-kSECRET";

    fn machine(k: &Kit) {
        k.tools.give(&["curl", "systemctl", "tailscale", "k3s"]);
        k.tools.says("hostname", true, "Server-1\n");
        k.tools.says("tailscale ip -4", true, "100.64.0.7\n");
        k.tools.says("k3s kubectl get", false, "");
    }

    fn tailnet() -> setup::Tailnet {
        setup::Tailnet { tailscale_key: KEY.into(), tailnet: None, expires_at: 0 }
    }

    #[test]
    fn k3s_moves_onto_the_tailnet() {
        let k = Kit::new();
        machine(&k);
        k.tools.says(
            "k3s kubectl get node server-1 -o json",
            true,
            r#"{"status":{"addresses":[{"type":"InternalIP","address":"100.64.0.7"}]}}"#,
        );
        k.tools.says("k3s kubectl -n pyo-system get deployments,statefulsets -o name", true, "deployment.apps/pyo-agent\n");
        assert_eq!(run(&k.ctx(), tailnet()).unwrap(), Moved::Done);
        assert!(k.tools.ran("systemctl restart k3s"));
        assert!(k.tools.ran("k3s kubectl annotate node server-1 --overwrite flannel.alpha.coreos.com/public-ip=100.64.0.7"));
        assert!(k.tools.ran("k3s kubectl -n pyo-system rollout status deployment.apps/pyo-agent --timeout=300s"));
        assert!(k.said().contains("k3s is on your tailnet."));
        // Again: nothing to move.
        k.tools.clear();
        assert_eq!(run(&k.ctx(), tailnet()).unwrap(), Moved::Done);
        assert!(!k.tools.ran("systemctl restart k3s"));
    }

    #[test]
    fn k3s_that_doesn_t_come_back_is_put_back() {
        let k = Kit::new();
        machine(&k);
        k.write(k3s::TAILNET_CONFIG, "node-ip: \"100.64.0.1\"\nflannel-iface: tailscale0\n");
        k.tools.says(
            "k3s kubectl get node server-1 -o json",
            true,
            r#"{"status":{"addresses":[{"type":"InternalIP","address":"203.0.113.10"}]}}"#,
        );
        assert_eq!(run(&k.ctx(), tailnet()).unwrap(), Moved::PutBack);
        assert_eq!(k.read(k3s::TAILNET_CONFIG), "node-ip: \"100.64.0.1\"\nflannel-iface: tailscale0\n");
        assert_eq!(k.tools.calls.borrow().iter().filter(|c| *c == "systemctl restart k3s").count(), 2);
        assert!(k.said().contains("it's back as it was"));
    }

    const PINNED: &str = "[Service]\nExecStart=/usr/local/bin/k3s \\\n    server \\\n\t'--node-ip' \\\n\t'10.0.0.10' \\\n\n";

    #[test]
    fn an_address_pinned_in_k3s_s_unit_goes() {
        let k = Kit::new();
        machine(&k);
        // The drop-in alone wouldn't move it: the unit's flag wins.
        k.write(k3s::TAILNET_CONFIG, "node-ip: \"100.64.0.7\"\nflannel-iface: tailscale0\ntls-san+:\n  - \"100.64.0.7\"\n");
        k.write(k3s::SERVER_UNIT, PINNED);
        k.tools.says(
            "k3s kubectl get node server-1 -o json",
            true,
            r#"{"status":{"addresses":[{"type":"InternalIP","address":"100.64.0.7"}]}}"#,
        );
        assert_eq!(run(&k.ctx(), tailnet()).unwrap(), Moved::Done);
        assert_eq!(k.read(k3s::SERVER_UNIT), "[Service]\nExecStart=/usr/local/bin/k3s \\\n    server \\\n\n");
        assert!(k.tools.ran("systemctl daemon-reload"));
        assert!(k.tools.ran("systemctl restart k3s"));
        assert!(k.said().contains("Pyo took them out."));
    }

    #[test]
    fn a_pinned_address_comes_back_when_k3s_doesn_t_move() {
        let k = Kit::new();
        machine(&k);
        k.write(k3s::SERVER_UNIT, PINNED);
        k.tools.says(
            "k3s kubectl get node server-1 -o json",
            true,
            r#"{"status":{"addresses":[{"type":"InternalIP","address":"10.0.0.10"}]}}"#,
        );
        assert_eq!(run(&k.ctx(), tailnet()).unwrap(), Moved::PutBack);
        assert_eq!(k.read(k3s::SERVER_UNIT), PINNED);
        // tailscaled's new drop-in, the unit without its flags, then put back.
        assert_eq!(k.tools.calls.borrow().iter().filter(|c| *c == "systemctl daemon-reload").count(), 3);
    }

    #[test]
    fn another_tailnet_is_left_first() {
        let k = Kit::new();
        machine(&k);
        k.tools.take("k3s");
        k.tools.says("tailscale status --json", true, r#"{"MagicDNSSuffix":"tail9999.ts.net."}"#);
        let t = setup::Tailnet { tailnet: Some("tail1234.ts.net".into()), ..tailnet() };
        run(&k.ctx(), t.clone()).unwrap();
        assert!(k.tools.ran("tailscale logout"));
        assert!(k.said().contains("Leaving tail9999.ts.net for tail1234.ts.net."));
        // On the right one: it stays.
        k.tools.clear();
        k.tools.says("tailscale status --json", true, r#"{"MagicDNSSuffix":"tail1234.ts.net."}"#);
        run(&k.ctx(), t).unwrap();
        assert!(!k.tools.ran("tailscale logout"));
    }

    #[test]
    fn joining_with_the_key_in_a_file() {
        let k = Kit::new();
        machine(&k);
        k.tools.take("k3s");
        let on = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = on.clone();
        k.tools.on("tailscale ip -4", move |_| if seen.get() { out(true, "100.64.0.7\n") } else { out(false, "") });
        let set = on.clone();
        k.tools.on("tailscale up", move |_| {
            set.set(true);
            out(true, "")
        });
        run(&k.ctx(), tailnet()).unwrap();
        assert!(k.tools.ran("tailscale up --auth-key=file:/run/pyo-server/tailscale-key --hostname Server-1"));
        assert!(!k.tools.log().contains(KEY) && !k.log.text().contains(KEY));
    }
}
