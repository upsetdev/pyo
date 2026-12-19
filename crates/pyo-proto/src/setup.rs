//! The token a setup command carries: what `pyo-server` needs to set a
//! machine up, in one value instead of a flag each (docs/pyo-server.md,
//! "The token"). Pyo writes it and `pyo-server` reads it, with this one
//! type.
//!
//! ```text
//! pyos1_<payload>.<check>
//! ```
//!
//! The prefix names the command and the format's version. `<payload>` is
//! JSON in base64url without padding. `<check>` is the first 8 hex digits
//! of the payload's SHA-256, so a token cut off when pasted is told apart
//! from a wrong one. It is not encrypted and not signed: it is as secret
//! as the flags it replaces, and its lifetime is that of the secrets
//! inside it.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The format's version, in every prefix.
const FORMAT: u32 = 1;
/// Longer than any token Pyo writes.
const MAX_LEN: usize = 16 * 1024;

/// Which command a token is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Sandbox,
    Join,
    Connect,
    Tailnet,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::Sandbox, Kind::Join, Kind::Connect, Kind::Tailnet];

    /// The letter after `pyo` in the prefix.
    fn letter(self) -> char {
        match self {
            Kind::Sandbox => 's',
            Kind::Join => 'j',
            Kind::Connect => 'c',
            Kind::Tailnet => 't',
        }
    }

    /// The `pyo-server` command that takes it.
    pub fn command(self) -> &'static str {
        match self {
            Kind::Sandbox => "sandbox",
            Kind::Join => "join",
            Kind::Connect => "connect",
            Kind::Tailnet => "tailnet",
        }
    }

    /// What the token is, for a person.
    pub fn what(self) -> &'static str {
        match self {
            Kind::Sandbox => "a sandbox server's token",
            Kind::Join => "a token for joining a cluster",
            Kind::Connect => "a token for connecting a cluster",
            Kind::Tailnet => "a token for joining a tailnet",
        }
    }
}

/// What a sandbox server's token carries: `Joining`'s parts in pyo-api.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sandbox {
    /// Where the daemon reaches Pyo.
    pub pyo_url: String,
    /// The server's ID in Pyo.
    pub server_id: String,
    /// Its name.
    pub name: String,
    /// The one-time join code.
    pub code: String,
    /// The keys Pyo signs its commands with (base64url, comma separated).
    pub command_keys: String,
    /// Joins the tailnet. None for a server without Tailscale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_key: Option<String>,
    /// The server joins without Tailscale.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relay: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge_domain: Option<String>,
    /// When the code runs out (ms since 1970). 0: not said.
    #[serde(default)]
    pub expires_at: u64,
}

/// What a token for joining a cluster carries: `join.sh`'s flags in
/// pyo-api's `join_command`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Join {
    /// The control plane: its tailnet name or address.
    pub server: String,
    /// The k3s bootstrap token, `<id>.<secret>`.
    pub k3s_token: String,
    /// This server's name in the cluster.
    pub name: String,
    /// The cluster's k3s version, like `v1.37.2+k3s1`.
    pub k3s_version: String,
    /// A build-only server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub builder: bool,
    /// Joins the tailnet. None when the machine is on it already.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_key: Option<String>,
    /// Pyo's registry door and the cluster's login there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<Registry>,
    /// When the k3s token runs out (ms since 1970). 0: not said.
    #[serde(default)]
    pub expires_at: u64,
}

/// What a token for connecting a cluster's first server carries:
/// `connect.sh`'s flags in pyo-api's `connect_command`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Connect {
    /// Where the agent reaches Pyo.
    pub api: String,
    /// The connect token: one agent, one hour.
    pub connect_token: String,
    /// Where the server gets the agent's manifest when that isn't `api`
    /// (a hosted Pyo's public address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    /// Joins the tailnet first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_key: Option<String>,
    /// Pyo's registry door and the cluster's login there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<Registry>,
    /// A registry in this cluster instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_registry: bool,
    /// When the connect token runs out (ms since 1970). 0: not said.
    #[serde(default)]
    pub expires_at: u64,
}

/// What a token for putting a cluster's server on a tailnet carries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tailnet {
    pub tailscale_key: String,
    /// The tailnet to be on (`tail1234.ts.net`): another one is left first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<String>,
    #[serde(default)]
    pub expires_at: u64,
}

/// Pyo's registry door, `host:port`, and the cluster's pull login there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Registry {
    pub host: String,
    pub token: String,
}

/// Why a token can't be used. Each one is told apart for the person who
/// pasted it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Not a token at all.
    NotAToken,
    /// Its end is missing, or it was changed: the check doesn't match.
    CutOff,
    /// A token for another command.
    Other(Kind),
    /// Written by a newer Pyo than this reader knows.
    Newer,
    /// The check matches and the payload still doesn't read.
    Unreadable,
}

/// A token for `kind` that carries `payload`.
pub fn encode<T: Serialize>(kind: Kind, payload: &T) -> String {
    let json = serde_json::to_vec(payload).expect("a token's payload is plain data");
    let body = B64.encode(json);
    format!("pyo{}{FORMAT}_{body}.{}", kind.letter(), check(&body))
}

/// The first 8 hex digits of the payload's SHA-256.
fn check(body: &str) -> String {
    Sha256::digest(body.as_bytes())
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The command a token is for and its format's version, from its prefix.
fn prefix(token: &str) -> Option<(Kind, u32, &str)> {
    let rest = token.strip_prefix("pyo")?;
    let letter = rest.chars().next()?;
    let kind = Kind::ALL.into_iter().find(|k| k.letter() == letter)?;
    let (version, body) = rest[1..].split_once('_')?;
    if version.is_empty() || version.len() > 4 || !version.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((kind, version.parse().ok()?, body))
}

/// Which command a token is for, when it is one.
pub fn kind_of(token: &str) -> Option<Kind> {
    prefix(token.trim()).map(|(kind, _, _)| kind)
}

/// Reads a token for `kind`. Fields the payload has and `T` doesn't are
/// ignored.
pub fn decode<T: for<'de> Deserialize<'de>>(kind: Kind, token: &str) -> Result<T, Refused> {
    let token = token.trim();
    if token.len() > MAX_LEN {
        return Err(Refused::NotAToken);
    }
    let (found, version, rest) = prefix(token).ok_or(Refused::NotAToken)?;
    if found != kind {
        return Err(Refused::Other(found));
    }
    if version > FORMAT {
        return Err(Refused::Newer);
    }
    let (body, sum) = rest.rsplit_once('.').ok_or(Refused::CutOff)?;
    if body.is_empty() || sum != check(body) {
        return Err(Refused::CutOff);
    }
    let json = B64.decode(body).map_err(|_| Refused::Unreadable)?;
    serde_json::from_slice(&json).map_err(|_| Refused::Unreadable)
}

/// The first 8 hex digits of a secret's SHA-256: tells two secrets apart
/// without keeping either.
pub fn mark(secret: &str) -> String {
    check(secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox() -> Sandbox {
        Sandbox {
            pyo_url: "https://pyo.example".into(),
            server_id: "sbs_abc123".into(),
            name: "sbx-1".into(),
            code: "0".repeat(64),
            command_keys: "k".repeat(43),
            tailscale_key: Some("tskey-auth-x".into()),
            relay: false,
            edge_domain: None,
            expires_at: 1_795_000_000_000,
        }
    }

    #[test]
    fn a_token_reads_back_as_it_was_written() {
        let t = encode(Kind::Sandbox, &sandbox());
        assert!(t.starts_with("pyos1_"), "{t}");
        assert_eq!(decode::<Sandbox>(Kind::Sandbox, &t), Ok(sandbox()));
        // Pasted with spaces or a line end around it.
        assert_eq!(
            decode::<Sandbox>(Kind::Sandbox, &format!("  {t}\n")),
            Ok(sandbox())
        );
        assert_eq!(kind_of(&t), Some(Kind::Sandbox));
        // Only what a shell takes as one plain word.
        assert!(
            t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')),
            "{t}"
        );
    }

    #[test]
    fn a_server_without_tailscale_carries_no_key() {
        let mut s = sandbox();
        s.tailscale_key = None;
        s.relay = true;
        s.edge_domain = Some("sbx.example.com".into());
        let t = encode(Kind::Sandbox, &s);
        let json = String::from_utf8(
            B64.decode(t["pyos1_".len()..].rsplit_once('.').unwrap().0)
                .unwrap(),
        )
        .unwrap();
        assert!(
            json.contains(r#""relay":true"#) && !json.contains("tailscaleKey"),
            "{json}"
        );
        assert!(json.contains(r#""edgeDomain":"sbx.example.com""#), "{json}");
        assert_eq!(decode::<Sandbox>(Kind::Sandbox, &t), Ok(s));
    }

    #[test]
    fn a_cut_off_token_is_told_apart_from_a_wrong_one() {
        let t = encode(Kind::Sandbox, &sandbox());
        for cut in [t.len() - 1, t.len() - 9, t.len() / 2, "pyos1_".len()] {
            assert_eq!(
                decode::<Sandbox>(Kind::Sandbox, &t[..cut]),
                Err(Refused::CutOff),
                "{cut}"
            );
        }
        // One character changed.
        let mut changed = t.clone().into_bytes();
        changed[20] = if changed[20] == b'A' { b'B' } else { b'A' };
        assert_eq!(
            decode::<Sandbox>(Kind::Sandbox, &String::from_utf8(changed).unwrap()),
            Err(Refused::CutOff)
        );
        for not in [
            "",
            "abc",
            "--pyo-url",
            "tskey-auth-x",
            "pyox1_abc.12345678",
            "pyos_abc.12345678",
            "pyosx_abc",
        ] {
            assert_eq!(
                decode::<Sandbox>(Kind::Sandbox, not),
                Err(Refused::NotAToken),
                "{not:?}"
            );
        }
    }

    #[test]
    fn a_token_for_another_command_says_which() {
        let t = encode(Kind::Join, &sandbox());
        assert!(t.starts_with("pyoj1_"));
        assert_eq!(
            decode::<Sandbox>(Kind::Sandbox, &t),
            Err(Refused::Other(Kind::Join))
        );
        assert_eq!(Kind::Join.command(), "join");
        assert_eq!(kind_of("pyoc1_x"), Some(Kind::Connect));
        assert_eq!(kind_of("pyot1_x"), Some(Kind::Tailnet));
        assert_eq!(kind_of("sandbox"), None);
    }

    #[test]
    fn an_unknown_field_is_ignored_and_a_newer_format_is_not() {
        let mut v = serde_json::to_value(sandbox()).unwrap();
        v["laterField"] = serde_json::json!({"a": 1});
        let body = B64.encode(serde_json::to_vec(&v).unwrap());
        let t = format!("pyos1_{body}.{}", check(&body));
        assert_eq!(decode::<Sandbox>(Kind::Sandbox, &t), Ok(sandbox()));
        let newer = format!("pyos2_{body}.{}", check(&body));
        assert_eq!(
            decode::<Sandbox>(Kind::Sandbox, &newer),
            Err(Refused::Newer)
        );
        // A payload that isn't a sandbox server's.
        let body = B64.encode(br#"{"name":7}"#);
        let t = format!("pyos1_{body}.{}", check(&body));
        assert_eq!(
            decode::<Sandbox>(Kind::Sandbox, &t),
            Err(Refused::Unreadable)
        );
    }

    #[test]
    fn a_join_token_reads_back_as_it_was_written() {
        let j = Join {
            server: "pyo-cp.tail1234.ts.net".into(),
            k3s_token: "abcdef.0123456789abcdef".into(),
            name: "server-2".into(),
            k3s_version: "v1.37.2+k3s1".into(),
            builder: true,
            tailscale_key: Some("tskey-auth-x".into()),
            registry: Some(Registry {
                host: "pyo-cp.tail1234.ts.net:5443".into(),
                token: "r".repeat(40),
            }),
            expires_at: 1_795_000_000_000,
        };
        let t = encode(Kind::Join, &j);
        assert!(t.starts_with("pyoj1_"), "{t}");
        assert_eq!(decode::<Join>(Kind::Join, &t), Ok(j));
        // Without the parts a join can go without.
        let bare = Join {
            builder: false,
            tailscale_key: None,
            registry: None,
            ..Join::default()
        };
        assert_eq!(decode::<Join>(Kind::Join, &encode(Kind::Join, &bare)), Ok(bare));
    }

    #[test]
    fn a_mark_tells_secrets_apart() {
        assert_eq!(mark("a").len(), 8);
        assert_eq!(mark("a"), mark("a"));
        assert_ne!(mark("a"), mark("b"));
    }
}
