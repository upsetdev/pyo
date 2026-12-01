//! `pyo-server boot PYO SERVER CLUSTER ROLE NAME`: a server Pyo made at
//! Hetzner, on its first boot (docs/pyo-server.md 6.4). Its user data
//! holds two one-time values, a Tailscale key and a code, in /run/pyo-boot
//! (root only, in memory). This joins the tailnet with the key, trades the
//! code at Pyo's tailnet door for the role's token, and runs the role's
//! command with it: `join`, `connect` or `sandbox`. Both files go once
//! used. The token never reaches a file or a command line.

use pyo_proto::setup::{self, Kind};

use crate::{
    cmd::{connect, join, sandbox, token},
    host::tailscale,
    sys::{Ctx, Problem},
};

pub const DIR: &str = "/run/pyo-boot";
const KEY: &str = "/run/pyo-boot/tailscale-key";
const CODE: &str = "/run/pyo-boot/code";
/// The code lasts 15 minutes from when Pyo made the server.
const WAIT: i64 = 900;

#[derive(Debug, Clone)]
pub struct Ask {
    pub pyo: String,
    pub server: String,
    pub cluster: String,
    pub role: String,
    pub name: String,
}

/// What Pyo's door answered: the command, its token, and for a cluster
/// whether automatic updates are on.
#[derive(Debug, Default, PartialEq)]
pub struct Answer {
    pub command: String,
    pub token: String,
    pub auto_update: Option<bool>,
}

pub fn answer(body: &str) -> Answer {
    let mut a = Answer::default();
    for line in body.lines() {
        if let Some(v) = line.strip_prefix("command=") {
            a.command = v.trim().to_owned();
        } else if let Some(v) = line.strip_prefix("token=") {
            a.token = v.trim().to_owned();
        } else if let Some(v) = line.strip_prefix("autoUpdate=") {
            a.auto_update = match v.trim() {
                "on" => Some(true),
                "off" => Some(false),
                _ => None,
            };
        }
    }
    a
}

fn label_ok(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub fn run(ctx: &Ctx, ask: Ask) -> Result<(), Problem> {
    let result = go(ctx, &ask);
    // Both one-time values go, whatever happened.
    let _ = std::fs::remove_file(ctx.path(KEY));
    let _ = std::fs::remove_file(ctx.path(CODE));
    result
}

fn go(ctx: &Ctx, ask: &Ask) -> Result<(), Problem> {
    if !matches!(ask.role.as_str(), "join" | "connect" | "sandbox")
        || !label_ok(&ask.server)
        || !label_ok(&ask.cluster)
        || !label_ok(&ask.name)
        || !(ask.pyo.starts_with("http://") || ask.pyo.starts_with("https://"))
    {
        return Err(Problem::new("This server's first boot was given odd values. Delete it in Pyo and make a new one."));
    }
    if !ctx.has("tailscale") {
        ctx.ui.start("Installing Tailscale…");
        tailscale::install(ctx)?;
        ctx.ui.ok();
    }
    if !ctx.run(&["systemctl", "enable", "--now", "tailscaled"]).ok {
        return Err(Problem::new("Tailscale didn't start."));
    }
    if tailscale::ip(ctx).is_none() {
        let key = ctx.read(KEY).unwrap_or_default();
        let key = key.trim();
        if key.is_empty() {
            return Err(Problem::new("This server's Tailscale key is gone. Delete it in Pyo and make a new one."));
        }
        tailscale::up(ctx, key, &ask.name)?;
    }
    let _ = std::fs::remove_file(ctx.path(KEY));
    if tailscale::ip(ctx).is_none() {
        return Err(Problem::new("This server didn't join your tailnet. Delete it in Pyo and make a new one."));
    }
    // Until Pyo answers: with Tailnet Lock on, nothing does until this
    // server's key is signed (Pyo shows the command).
    let url = format!(
        "{}/cloud/bootstrap?server={}&cluster={}&role={}",
        ask.pyo.trim_end_matches('/'),
        ask.server,
        ask.cluster,
        ask.role
    );
    let code = ctx.at(CODE);
    let data = format!("@{code}");
    let until = ctx.clock.now() + WAIT;
    ctx.ui.start("Asking Pyo for this server's join details…");
    let body = loop {
        let out = ctx.run(&[
            "curl", "-sS", "-m", "30", "-w", "\n%{http_code}", "-X", "POST", "-H",
            "Content-Type: text/plain", "--data-binary", &data, &url,
        ]);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (body, status) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
        match status.trim() {
            "200" => break body.to_owned(),
            s if s == "000" || s == "429" || s.starts_with('5') || s.is_empty() => {}
            _ => {
                ctx.ui.fail();
                return Err(Problem::new(format!(
                    "Pyo refused this server: {}. Delete it in Pyo and make a new one.",
                    body.lines().next().unwrap_or("").trim()
                )));
            }
        }
        if ctx.clock.now() >= until {
            ctx.ui.fail();
            return Err(Problem::new("Pyo didn't answer over the tailnet in 15 minutes. Delete this server in Pyo and make a new one."));
        }
        ctx.clock.sleep(std::time::Duration::from_secs(5));
    };
    ctx.ui.ok();
    let _ = std::fs::remove_file(ctx.path(CODE));
    let a = answer(&body);
    if a.command != ask.role || a.token.is_empty() {
        return Err(Problem::new(format!(
            "Pyo's answer has no {} token. Update Pyo, then delete this server in Pyo and make a new one.",
            ask.role
        )));
    }
    match ask.role.as_str() {
        "join" => {
            let j = setup::decode::<setup::Join>(Kind::Join, &a.token).map_err(|r| token::refused(r, Kind::Join))?;
            join::run(ctx, join::Ask { join: j })
        }
        "connect" => {
            let c = setup::decode::<setup::Connect>(Kind::Connect, &a.token)
                .map_err(|r| token::refused(r, Kind::Connect))?;
            connect::run(ctx, connect::Ask { connect: c, auto_update: a.auto_update })
        }
        _ => {
            let s = setup::decode::<setup::Sandbox>(Kind::Sandbox, &a.token)
                .map_err(|r| token::refused(r, Kind::Sandbox))?;
            sandbox::run(ctx, sandbox::Ask { join: s, ..sandbox::Ask::default() })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{Kit, out};

    fn ask(role: &str) -> Ask {
        Ask {
            pyo: "http://100.64.0.1:8000".into(),
            server: "cs_1".into(),
            cluster: "cl_1".into(),
            role: role.into(),
            name: "server-3".into(),
        }
    }

    #[test]
    fn the_answer_s_lines() {
        assert_eq!(
            answer("script=https://x/join.sh\narg=--k3s\ncommand=join\ntoken=pyoj1_abc.12345678\nautoUpdate=on\n"),
            Answer { command: "join".into(), token: "pyoj1_abc.12345678".into(), auto_update: Some(true) }
        );
        assert_eq!(answer("script=x\n"), Answer::default());
    }

    #[test]
    fn the_key_joins_and_both_secrets_go() {
        let k = Kit::new();
        k.tools.give(&["tailscale", "curl"]);
        k.write(KEY, "tskey-auth-kSECRET\n");
        k.write(CODE, "code-SECRET");
        let on = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = on.clone();
        k.tools.on("tailscale ip -4", move |_| if seen.get() { out(true, "100.64.0.9\n") } else { out(false, "") });
        let set = on.clone();
        k.tools.on("tailscale up", move |_| {
            set.set(true);
            out(true, "")
        });
        // Pyo refuses: the run stops, and nothing secret is left.
        k.tools.says("curl -sS", true, "That server isn't one Pyo is making.\n403");
        let e = run(&k.ctx(), ask("join")).unwrap_err().plain;
        assert!(e.contains("Pyo refused this server: That server isn't one Pyo is making."), "{e}");
        assert!(k.tools.ran("tailscale up --auth-key=file:/run/pyo-server/tailscale-key --hostname server-3"));
        assert!(!k.at(KEY).exists() && !k.at(CODE).exists());
        assert!(!k.tools.log().contains("SECRET"), "{}", k.tools.log());
        assert!(k.tools.ran("curl -sS -m 30") && k.tools.log().contains("--data-binary @"));
    }

    #[test]
    fn it_waits_for_pyo_then_runs_the_role_s_command() {
        let k = Kit::new();
        k.tools.give(&["tailscale", "curl"]);
        k.tools.says("tailscale ip -4", true, "100.64.0.9\n");
        k.write(CODE, "c");
        let n = std::rc::Rc::new(std::cell::Cell::new(0));
        let tries = n.clone();
        // Two tries with no answer, then a token for another role.
        k.tools.on("curl -sS", move |_| {
            tries.set(tries.get() + 1);
            if tries.get() < 3 { out(true, "\n000") } else { out(true, "command=connect\ntoken=pyoc1_x.0\n200") }
        });
        let e = run(&k.ctx(), ask("join")).unwrap_err().plain;
        assert_eq!(n.get(), 3);
        assert!(e.contains("Pyo's answer has no join token"), "{e}");
        // No answer for 15 minutes.
        let k = Kit::new();
        k.tools.give(&["tailscale", "curl"]);
        k.tools.says("tailscale ip -4", true, "100.64.0.9\n");
        k.tools.says("curl -sS", true, "\n000");
        assert!(run(&k.ctx(), ask("sandbox")).unwrap_err().plain.contains("in 15 minutes"));
        // A join token runs the join, which then needs its parts.
        let k = Kit::new();
        k.tools.give(&["tailscale", "curl"]);
        k.tools.says("tailscale ip -4", true, "100.64.0.9\n");
        let t = setup::encode(Kind::Join, &setup::Join::default());
        k.tools.says("curl -sS", true, &format!("command=join\ntoken={t}\n200"));
        let e = run(&k.ctx(), ask("join")).unwrap_err().plain;
        assert!(e.contains("hasn't joined a cluster"), "the join ran: {e}");
    }

    #[test]
    fn odd_values_are_refused() {
        let k = Kit::new();
        for a in [
            Ask { role: "rm".into(), ..ask("join") },
            Ask { server: "a b".into(), ..ask("join") },
            Ask { pyo: "file:///etc".into(), ..ask("join") },
        ] {
            assert!(run(&k.ctx(), a).unwrap_err().plain.contains("odd values"));
        }
    }
}
