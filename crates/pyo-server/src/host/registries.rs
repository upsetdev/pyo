//! /etc/rancher/k3s/registries.yaml, the registry mirrors and logins k3s
//! reads when it starts: the scripts' `pyo:registries` block, the same
//! line-based reader (a YAML library would drop comments and reorder what
//! isn't Pyo's). Pyo keeps its own entries and leaves the others as they
//! are:
//!
//! - mirrors "127.0.0.1:5005": the images Pyo builds, from the registry on
//!   this machine or through Pyo's registry door, with the cluster's
//!   login under configs (user pyo-cluster).
//! - mirrors "ghcr.io": Pyo's own images from Docker Hub's copy when
//!   ghcr.io doesn't answer (docs/registry-fallback.md). Someone else's
//!   entry for ghcr.io stays as it is, without the fallback.

use crate::sys::{Ctx, Problem};

pub const FILE: &str = "/etc/rancher/k3s/registries.yaml";

/// Which of Pyo's entries go in besides the ghcr.io fallback.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode<'a> {
    /// Only the fallback.
    Plain,
    /// The registry on this machine, unless there's an entry for
    /// 127.0.0.1:5005 already.
    Local,
    /// Pyo's registry door at `door`, with the cluster's login `token`.
    Door { door: &'a str, token: &'a str },
}

const GHCR: &str = "  \"ghcr.io\":\n    endpoint:\n      - \"https://ghcr.io:443\"\n      - \"https://registry-1.docker.io\"\n    rewrite:\n      \"^(upsetdev/pyo(?:-[a-z0-9._-]+)?)$|^(.+)$\": \"${1}${2}${2}\"\n";

struct Entry {
    sec: &'static str,
    key: String,
    text: String,
}

/// What the file reads as: Pyo's entries merged in, and whether its
/// ghcr.io entry is someone else's. Err: the line it can't read.
pub fn merged(old: &str, mode: Mode) -> Result<(String, bool), usize> {
    let mut sec: &'static str = "";
    let mut head = String::new();
    let mut entries: Vec<Entry> = Vec::new();
    let mut open = false;
    for (i, line) in old.lines().enumerate() {
        let nr = i + 1;
        if line.bytes().all(|b| b == b' ') || line.starts_with("# Pyo:") {
            continue;
        }
        if line.trim_start_matches(' ').starts_with('#') {
            match entries.last_mut() {
                Some(e) if open => {
                    e.text.push_str(line);
                    e.text.push('\n');
                }
                _ => {
                    head.push_str(line);
                    head.push('\n');
                }
            }
            continue;
        }
        if let Some(s) = section(line) {
            sec = s;
            open = false;
            continue;
        }
        let b = line.as_bytes();
        if b.len() >= 3 && b[0] == b' ' && b[1] == b' ' && b[2] != b' ' {
            if sec.is_empty() {
                return Err(nr);
            }
            let k = &line[2..];
            let q = k.as_bytes()[0];
            let (key, rest) = if q == b'"' || q == b'\'' {
                let Some(i) = k[1..].find(q as char) else { return Err(nr) };
                (&k[1..1 + i], &k[2 + i..])
            } else {
                match colon(k) {
                    Some(at) => (&k[..at], &k[at..]),
                    None => return Err(nr),
                }
            };
            if !rest.starts_with(':') {
                return Err(nr);
            }
            entries.push(Entry {
                sec,
                key: key.to_owned(),
                text: format!("{line}\n"),
            });
            open = true;
            continue;
        }
        if line.starts_with("   ") {
            match entries.last_mut() {
                Some(e) if open => {
                    e.text.push_str(line);
                    e.text.push('\n');
                }
                _ => return Err(nr),
            }
            continue;
        }
        return Err(nr);
    }
    let local_text = |door: Option<&str>| {
        format!(
            "  \"127.0.0.1:5005\":\n    endpoint:\n      - \"http://{}\"\n",
            door.unwrap_or("127.0.0.1:5005")
        )
    };
    let door_text = |door: &str, token: &str| {
        format!("  \"{door}\":\n    auth:\n      username: pyo-cluster\n      password: \"{token}\"\n")
    };
    let first = |sec: &str, key: &str| {
        entries
            .iter()
            .position(|e| e.sec == sec && e.key == key)
    };
    let loc = first("mirrors", "127.0.0.1:5005");
    let gh = first("mirrors", "ghcr.io");
    let (mut dr, mut drop) = (None, Vec::new());
    if let Mode::Door { door, .. } = mode {
        for (i, e) in entries.iter().enumerate() {
            if e.sec == "configs"
                && (e.key == door || e.text.contains("\n      username: pyo-cluster\n"))
            {
                if dr.is_none() {
                    dr = Some(i);
                } else {
                    drop.push(i);
                }
            }
        }
    }
    let own_ghcr = gh.is_some_and(|i| entries[i].text != GHCR);
    let mut out = head;
    out.push_str("# Pyo: keeps its entries here (127.0.0.1:5005, ghcr.io and its registry\n");
    out.push_str("# Pyo: door's login) and leaves the others as they are.\n");
    out.push_str("mirrors:\n");
    let door = match mode {
        Mode::Door { door, .. } => Some(door),
        _ => None,
    };
    for (i, e) in entries.iter().enumerate() {
        if e.sec != "mirrors" {
            continue;
        }
        if Some(i) == loc && door.is_some() {
            out.push_str(&local_text(door));
        } else {
            out.push_str(&e.text);
        }
    }
    if loc.is_none() && mode != Mode::Plain {
        out.push_str(&local_text(door));
    }
    if gh.is_none() {
        out.push_str(GHCR);
    }
    let mut configs = String::new();
    for (i, e) in entries.iter().enumerate() {
        if e.sec != "configs" || drop.contains(&i) {
            continue;
        }
        match (Some(i) == dr, mode) {
            (true, Mode::Door { door, token }) => configs.push_str(&door_text(door, token)),
            _ => configs.push_str(&e.text),
        }
    }
    if let (Mode::Door { door, token }, None) = (mode, dr) {
        configs.push_str(&door_text(door, token));
    }
    if !configs.is_empty() {
        out.push_str("configs:\n");
        out.push_str(&configs);
    }
    Ok((out, own_ghcr))
}

/// `mirrors:` or `configs:`, with nothing after but spaces and a comment.
fn section(line: &str) -> Option<&'static str> {
    for s in ["mirrors", "configs"] {
        if let Some(rest) = line.strip_prefix(s).and_then(|r| r.strip_prefix(':')) {
            let rest = rest.trim_start_matches(' ');
            if rest.is_empty() || rest.starts_with('#') {
                return Some(s);
            }
        }
    }
    None
}

/// Where `key: value` (or `key:` at the end) has its colon.
fn colon(k: &str) -> Option<usize> {
    let b = k.as_bytes();
    (0..b.len()).find(|&i| b[i] == b':' && (i + 1 == b.len() || b[i + 1] == b' '))
}

/// Pyo's entries into the file. True when it changed (k3s reads it only
/// when it starts). A file it can't read stays as it is: what to add
/// shows, and the run stops.
pub fn merge(ctx: &Ctx, mode: Mode) -> Result<bool, Problem> {
    let old = ctx.read(FILE).unwrap_or_default();
    let (new, own_ghcr) = match merged(&old, mode) {
        Ok(m) => m,
        Err(line) => {
            let hint = match mode {
                Mode::Door { door, .. } => Mode::Door {
                    door,
                    token: "<the registry token of Pyo's command>",
                },
                other => other,
            };
            let (entries, _) = merged("", hint).unwrap_or_default();
            ctx.ui.err_line(&format!("Add these entries to {FILE}:"));
            for l in entries.lines().filter(|l| !l.starts_with("# Pyo:")) {
                ctx.ui.err_line(&format!("  {l}"));
            }
            return Err(Problem::new(format!(
                "Pyo can't read {FILE} (line {line}), so it stays as it is. Add the entries above to it, then run the same command again."
            )));
        }
    };
    if own_ghcr {
        ctx.ui.err_line(&format!(
            "{FILE} has its own entry for ghcr.io, which stays. Pyo's images won't come from Docker Hub here when ghcr.io is down."
        ));
    }
    let new = format!("{}\n", new.trim_end_matches('\n'));
    let changed = old.trim_end_matches('\n') != new.trim_end_matches('\n');
    if changed {
        ctx.write(FILE, new.as_bytes(), 0o600)?;
    } else {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(ctx.path(FILE), std::fs::Permissions::from_mode(0o600));
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scripts' own awk, out of join.sh, on the same input.
    fn awk(old: &str, mode: Mode) -> Option<String> {
        let script = include_str!("../../../pyo-api/assets/join.sh");
        let start = script.find("registries_yaml() {").expect("the function");
        let end = start + script[start..].find("\n}\n").expect("its end") + 3;
        let (m, door, token) = match mode {
            Mode::Plain => ("", "", ""),
            Mode::Local => ("--local", "", ""),
            Mode::Door { door, token } => ("--door", door, token),
        };
        let mut child = std::process::Command::new("bash")
            .args(["-c", &format!("{}\nregistries_yaml \"$@\"", &script[start..end]), "x", m, door, token])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .ok()?;
        use std::io::Write;
        child.stdin.take()?.write_all(old.as_bytes()).ok()?;
        let out = child.wait_with_output().ok()?;
        Some(if out.status.success() {
            String::from_utf8_lossy(&out.stdout).into_owned()
        } else {
            format!("exit {} {}", out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).trim())
        })
    }

    fn rust(old: &str, mode: Mode) -> String {
        match merged(old, mode) {
            Ok((text, _)) => text,
            Err(line) => format!("exit 3 line {line}"),
        }
    }

    const CASES: &[&str] = &[
        "",
        "mirrors:\n  docker.io:\n    endpoint:\n      - \"https://mirror.example.com\"\n",
        "# my registries\nmirrors:\n  \"127.0.0.1:5005\":\n    endpoint:\n      - \"http://10.0.0.9:5000\"\nconfigs:\n  \"registry.example.com\":\n    auth:\n      username: me\n      password: \"x\"\n",
        "mirrors:\n  'ghcr.io':\n    endpoint:\n      - \"https://ghcr-mirror.example.com\"\n",
        "configs:\n  \"pyo-cp.tail1234.ts.net:5443\":\n    auth:\n      username: pyo-cluster\n      password: \"old\"\n  \"100.64.0.1:5443\":\n    auth:\n      username: pyo-cluster\n      password: \"older\"\n",
        "mirrors:\n  docker.io: # a comment\n    endpoint:\n      # inside\n      - \"https://m.example.com\"\n\n\n",
        "mirrors: {}\n",
        "foo: bar\n",
        "mirrors:\n\tdocker.io:\n",
        "  docker.io:\n",
        "mirrors:\n  docker.io\n",
        "mirrors:\n   endpoint: x\n",
    ];

    #[test]
    fn the_same_file_as_the_scripts_awk() {
        if std::process::Command::new("awk").arg("BEGIN{}").output().is_err() {
            eprintln!("no awk here: parity not checked");
            return;
        }
        let modes = [
            Mode::Plain,
            Mode::Local,
            Mode::Door { door: "pyo-cp.tail1234.ts.net:5443", token: "t0k3n" },
            Mode::Door { door: "100.64.0.1:5443", token: "t0k3n" },
        ];
        for old in CASES {
            for mode in modes {
                let first = rust(old, mode);
                assert_eq!(awk(old, mode).as_deref(), Some(first.as_str()), "{old:?} {mode:?}");
                // Merging again changes nothing.
                if !first.starts_with("exit") {
                    assert_eq!(rust(&first, mode), first, "again: {old:?} {mode:?}");
                }
            }
        }
    }

    #[test]
    fn the_file_on_the_machine() {
        let k = crate::testkit::Kit::new();
        let ctx = k.ctx();
        let door = Mode::Door { door: "100.64.0.1:5443", token: "t0k3n" };
        assert!(merge(&ctx, door).unwrap(), "a new file");
        let text = k.read(FILE);
        assert!(text.contains("password: \"t0k3n\"") && text.ends_with("\n") && !text.ends_with("\n\n"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(k.at(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!merge(&ctx, door).unwrap(), "the same again changes nothing");
        // Someone else's ghcr.io entry stays, and they're told.
        k.write(FILE, "mirrors:\n  ghcr.io:\n    endpoint:\n      - \"https://m.example.com\"\n");
        merge(&ctx, Mode::Plain).unwrap();
        assert!(k.said().contains("has its own entry for ghcr.io, which stays"));
        // A file it can't read stays, and says what to add, without the token.
        k.write(FILE, "foo: bar\n");
        let e = merge(&ctx, door).unwrap_err().plain;
        assert!(e.contains("(line 1)"), "{e}");
        assert_eq!(k.read(FILE), "foo: bar\n");
        assert!(k.said().contains("<the registry token of Pyo's command>") && !k.said().contains("t0k3n"));
    }
}
