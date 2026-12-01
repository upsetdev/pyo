//! Reading a token: what each refusal says, and `pyo-server token show`.

use pyo_proto::setup::{self, Kind, Refused};
use serde_json::Value;

use crate::sys::{Ctx, Problem};

/// What's wrong with a token given for `want`, and what to do.
pub fn refused(r: Refused, want: Kind) -> Problem {
    Problem::new(match r {
        Refused::NotAToken => {
            "That isn't a token from Pyo. Copy the command from Pyo again.".to_owned()
        }
        Refused::CutOff => {
            "The token is cut off: part of it is missing. Copy the whole command from Pyo again."
                .to_owned()
        }
        Refused::Other(kind) if kind != want => format!(
            "This is {}. Run it with pyo-server {}.",
            kind.what(),
            kind.command()
        ),
        Refused::Other(_) | Refused::Unreadable => {
            "The token can't be read. Copy the command from Pyo again.".to_owned()
        }
        Refused::Newer => "This command is from a newer Pyo. Copy it again.".to_owned(),
    })
}

/// Fields that hold a secret: shown as their length only.
const SECRETS: &[&str] = &["code", "tailscaleKey", "connectToken", "k3sToken", "token"];

fn lines(prefix: &str, v: &Value, out: &mut Vec<String>) {
    let Value::Object(map) = v else { return };
    for (key, value) in map {
        let name = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            Value::Object(_) => lines(&name, value, out),
            Value::String(s) if SECRETS.contains(&key.as_str()) => {
                out.push(format!("  {name}: (hidden, {} characters)", s.chars().count()));
            }
            Value::String(s) => out.push(format!("  {name}: {s}")),
            Value::Number(n) if key == "expiresAt" => {
                let secs = n.as_i64().unwrap_or(0) / 1000;
                out.push(format!("  {name}: {}", pyo_verify::status::rfc3339(secs)));
            }
            other => out.push(format!("  {name}: {other}")),
        }
    }
}

/// What a token carries, its secrets hidden.
pub fn show(ctx: &Ctx, token: &str) -> Result<(), Problem> {
    let kind = setup::kind_of(token).ok_or_else(|| refused(Refused::NotAToken, Kind::Sandbox))?;
    let v: Value = setup::decode(kind, token).map_err(|r| refused(r, kind))?;
    ctx.ui.line(&format!(
        "This is {}, for pyo-server {}.",
        kind.what(),
        kind.command()
    ));
    let mut out = Vec::new();
    lines("", &v, &mut out);
    for l in out {
        ctx.ui.line(&l);
    }
    Ok(())
}
