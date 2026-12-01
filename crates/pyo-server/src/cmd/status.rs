//! `pyo-server status`: what this machine is, its release, what runs and
//! how the last run went. It reads; it changes nothing.

use serde_json::Value;

use crate::{
    cmd::{
        connect, join,
        sandbox::{CONFIG, here},
    },
    state::State,
    sys::Ctx,
    ui::Dot,
};

/// `2026-11-29 10:14` of seconds since 1970.
fn when(secs: i64) -> String {
    let t = pyo_verify::status::rfc3339(secs);
    format!("{} {}", &t[..10], &t[11..16])
}

pub fn run(ctx: &Ctx, json: bool) {
    let state = State::load(ctx);
    let cluster = state.str("kind") == Some("cluster") || connect::connected(ctx);
    let server = !cluster && (state.str("kind") == Some("server") || join::joined(ctx));
    let unit = if cluster {
        "k3s"
    } else if server {
        join::UNIT
    } else {
        "pyo-sandbox"
    };
    let running = ctx.run(&["systemctl", "is-active", "--quiet", unit]).ok;
    let config: Value = ctx
        .read(CONFIG)
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let without = config["outbound"]["relay"] == true;
    if json {
        let mut v = state.0.clone();
        if !v.is_object() {
            v = serde_json::json!({});
        }
        v["running"] = running.into();
        if !server && !cluster {
            v["proxied"] = without.into();
        }
        ctx.ui.line(&v.to_string());
        return;
    }
    if cluster {
        let release = state.str("release").unwrap_or("unknown");
        ctx.ui.dot(Dot::Green, &format!("A cluster's first server, Pyo {release}"));
        if let Some(url) = state.str("pyoUrl") {
            ctx.ui.dot(Dot::Green, &format!("Connected to Pyo at {url}"));
        }
        if running {
            ctx.ui.dot(Dot::Green, "k3s is running");
        } else {
            ctx.ui.dot(Dot::Yellow, "k3s isn't running. Run sudo systemctl status k3s to see why.");
        }
        last_run(ctx, &state);
        return;
    }
    if server {
        let name = state.str("name").unwrap_or("");
        let release = state.str("release").unwrap_or("unknown");
        let what = if name.is_empty() { "A cluster's server".to_owned() } else { format!("Server {name} in a cluster") };
        ctx.ui.dot(Dot::Green, &format!("{what}, Pyo {release}"));
        if running {
            ctx.ui.dot(Dot::Green, "k3s is running");
        } else {
            ctx.ui.dot(
                Dot::Yellow,
                "k3s isn't running. Run sudo systemctl status k3s-agent to see why.",
            );
        }
        last_run(ctx, &state);
        return;
    }
    if state.str("kind") != Some("sandbox") && !here(ctx) {
        ctx.ui.line(
            "This machine isn't one of Pyo's servers. Run the command from Pyo to set it up.",
        );
        return;
    }
    let name = state
        .str("name")
        .or(state.str("server"))
        .or(config["serverId"].as_str())
        .unwrap_or("");
    let release = state.str("release").unwrap_or("unknown");
    let what = if name.is_empty() {
        "Sandbox server".to_owned()
    } else {
        format!("Sandbox server {name}")
    };
    ctx.ui.dot(Dot::Green, &format!("{what}, Pyo {release}"));
    match (running, state.str("runtime")) {
        (true, Some(runtime)) => ctx
            .ui
            .dot(Dot::Green, &format!("The sandbox daemon is running ({runtime})")),
        (true, None) => ctx.ui.dot(Dot::Green, "The sandbox daemon is running"),
        (false, _) => ctx.ui.dot(
            Dot::Yellow,
            "The sandbox daemon isn't running. Run the command from Pyo again to start it.",
        ),
    }
    if without {
        ctx.ui.dot(
            Dot::Green,
            "Without Tailscale: the terminal and files open in Pyo",
        );
    } else if let Some(t) = state.str("tailnetName") {
        ctx.ui.dot(Dot::Green, &format!("On your tailnet as {t}"));
    }
    last_run(ctx, &state);
}

/// How the last run went.
fn last_run(ctx: &Ctx, state: &State) {
    let last = &state.0["lastRun"];
    if let (Some(command), Some(at)) = (last["command"].as_str(), last["at"].as_i64()) {
        let how = if last["ok"] == true {
            "done".to_owned()
        } else {
            match last["step"].as_str().filter(|s| !s.is_empty()) {
                Some(step) => format!("failed at \"{step}\""),
                None => "failed".to_owned(),
            }
        };
        ctx.ui
            .line(&format!("  Last run: {command}, {} UTC, {how}", when(at)));
    }
}
