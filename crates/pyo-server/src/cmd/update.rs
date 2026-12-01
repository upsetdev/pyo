//! `pyo-server update`: brings pyo-server to the release Pyo runs, then
//! runs this machine's refresh with the new binary (docs/pyo-server.md,
//! 4.5). Never to an older release. The new binary is held against the
//! SHA-256 in that release's signed release.json, written next to this
//! one, asked for its version, and only then renamed over it. The one it
//! replaces stays as `pyo-server.previous`.

use std::path::{Path, PathBuf};

use pyo_verify::version::Version;
use serde_json::Value;

use crate::{
    cmd::{
        connect, join,
        sandbox::{CONFIG, sha256_file},
    },
    state::State,
    release::{self, Build},
    sys::{Ctx, Get, Problem, cannot_write},
};

/// What comes after an update.
#[derive(Debug, PartialEq)]
pub enum Next {
    /// This binary is the release's: its refresh runs here.
    Refresh,
    /// The new binary runs the refresh.
    HandedOver,
}

fn beside(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    exe.with_file_name(name)
}

/// The release Pyo runs, from its `/install/version`.
fn ask_pyo(ctx: &Ctx, url: &str) -> Result<Version, Problem> {
    let unknown = || {
        Problem::new(format!(
            "Couldn't ask Pyo at {url} which release it runs. Run pyo-server update --version X, with the release your Pyo shows."
        ))
    };
    let at = format!("{url}/install/version");
    let mut get = Get::new(&at);
    get.http = url.starts_with("http://");
    get.seconds = 30;
    let body = ctx.get(&get, None).map_err(|_| unknown())?;
    let v: Value = serde_json::from_slice(&body).map_err(|_| unknown())?;
    v["version"]
        .as_str()
        .and_then(Version::parse)
        .ok_or_else(unknown)
}

/// What this machine is: the command that refreshes it, and where Pyo
/// is (none for a joined server, which never talks to Pyo).
fn machine(ctx: &Ctx) -> Result<(&'static str, Option<String>), Problem> {
    if let Some(config) = ctx.read(CONFIG).and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        let url = config["outbound"]["pyoUrl"].as_str().map(|u| u.trim_end_matches('/').to_owned());
        return Ok(("sandbox", url.filter(|u| !u.is_empty())));
    }
    if ctx.path(connect::OWN_SERVER).exists() {
        return Err(Problem::new(
            "Pyo runs on this machine. Update it with its install command: curl -fsSL https://pyo.dev/install.sh | bash",
        ));
    }
    let state = State::load(ctx);
    if state.str("kind") == Some("cluster") || connect::connected(ctx) {
        let url = ctx
            .read(connect::INSTALL_URL_FILE)
            .and_then(|u| u.lines().next().map(|l| l.trim().trim_end_matches('/').to_owned()))
            .filter(|u| u.starts_with("http"))
            .or_else(|| state.str("pyoUrl").map(|u| u.trim_end_matches('/').to_owned()));
        return Ok(("connect", url));
    }
    if join::joined(ctx) {
        return Ok(("join", None));
    }
    Err(Problem::new(
        "This machine isn't one of Pyo's servers yet. Copy the command for it from Pyo.",
    ))
}

pub fn run(ctx: &Ctx, version: Option<&str>) -> Result<Next, Problem> {
    let (refresh, url) = machine(ctx)?;
    let own = match &ctx.build {
        Build::Release(v) => *v,
        Build::Dev { .. } => {
            return Err(Problem::new(
                "This is a development build of pyo-server. Run the command from your Pyo again to update it.",
            ));
        }
    };
    let wanted = match version {
        Some(v) => Version::parse(v.trim_start_matches('v')).ok_or_else(|| {
            Problem::new(format!("\"{v}\" isn't a release version, like {own}."))
        })?,
        None => match &url {
            Some(url) => ask_pyo(ctx, url)?,
            None => {
                return Err(Problem::new(format!(
                    "This server doesn't know where Pyo is. Run pyo-server update --version X, with the release your Pyo shows (this is {own})."
                )));
            }
        },
    };
    if wanted < own {
        return Err(Problem::new(format!(
            "This server has pyo-server {own}, which is newer than {wanted}. It doesn't go back to an older release."
        )));
    }
    if wanted == own {
        ctx.ui.line(&format!("pyo-server is at {own} already."));
        return Ok(Next::Refresh);
    }
    replace(ctx, &wanted)?;
    let exe = ctx.exe.to_string_lossy().into_owned();
    match ctx.handover.exec(&ctx.exe, &[refresh]) {
        Ok(()) => Ok(Next::HandedOver),
        Err(e) => Err(Problem::with(
            format!("pyo-server {wanted} is in place but didn't start. Run sudo {exe} {refresh}."),
            e.to_string(),
        )),
    }
}

/// Puts release `v`'s pyo-server in this binary's place. On any error the
/// current binary is untouched.
fn replace(ctx: &Ctx, v: &Version) -> Result<(), Problem> {
    let (manifest, bundle) = release::fetch_release_json(ctx, v)?;
    let json = release::check_release_json(ctx, v, &manifest, &bundle)?;
    let platform = format!("linux-{}", ctx.arch);
    let sum = json["server"][platform.as_str()]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(|| {
            Problem::new(format!(
                "Pyo {v} doesn't list pyo-server's checksum for this server's processor, so it can't be checked. Use a newer release."
            ))
        })?
        .to_owned();
    let new = beside(&ctx.exe, ".new");
    let _ = std::fs::remove_file(&new);
    let url = release::release_url(ctx, v, &format!("pyo-server-{platform}"));
    ctx.ui.start(&format!("Downloading pyo-server {v}…"));
    let mut get = Get::new(&url);
    get.http = true;
    ctx.get(&get, Some(&new)).map_err(|why| {
        Problem::with(
            format!(
                "Couldn't download pyo-server {v}. Check this machine's internet connection and run the same command again."
            ),
            why,
        )
    })?;
    ctx.ui.ok();
    let gone = |p: Problem| {
        let _ = std::fs::remove_file(&new);
        p
    };
    if sha256_file(&new).ok().as_deref() != Some(sum.as_str()) {
        return Err(gone(Problem::new(format!(
            "The downloaded pyo-server {v} doesn't match its signed checksum. Nothing was changed."
        ))));
    }
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| gone(cannot_write("pyo-server", &e)))?;
    }
    // A binary that doesn't start here, or is another version than its
    // release says, never takes this one's place.
    let new_str = new.to_string_lossy().into_owned();
    let says = ctx.run(&[new_str.as_str(), "version"]).text();
    if says.lines().next() != Some(v.to_string().as_str()) {
        return Err(gone(Problem::with(
            format!("pyo-server {v} doesn't run on this server. Nothing was changed."),
            format!("it answered {says:?}"),
        )));
    }
    let previous = beside(&ctx.exe, ".previous");
    let _ = std::fs::remove_file(&previous);
    let kept = std::fs::hard_link(&ctx.exe, &previous)
        .or_else(|_| std::fs::copy(&ctx.exe, &previous).map(|_| ()));
    kept.and_then(|()| std::fs::rename(&new, &ctx.exe))
        .map_err(|e| gone(cannot_write("pyo-server", &e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Kit;

    #[test]
    fn what_this_machine_is_and_where_pyo_is() {
        let k = Kit::new();
        k.tools.says("k3s kubectl get", false, "");
        assert!(machine(&k.ctx()).unwrap_err().plain.contains("isn't one of Pyo's servers"));
        // A joined server never talks to Pyo: it needs --version.
        k.write("/etc/systemd/system/k3s-agent.service", "[Unit]\n");
        assert_eq!(machine(&k.ctx()).unwrap(), ("join", None));
        assert!(run(&k.ctx(), None).unwrap_err().plain.contains("--version X"));
        // A cluster's first server: the install address it kept.
        let mut st = State::default();
        st.set("kind", "cluster");
        st.set("pyoUrl", "https://agent.pyo.example");
        st.save(&k.ctx());
        assert_eq!(machine(&k.ctx()).unwrap(), ("connect", Some("https://agent.pyo.example".into())));
        k.write(connect::INSTALL_URL_FILE, "https://pyo.example/\n");
        assert_eq!(machine(&k.ctx()).unwrap(), ("connect", Some("https://pyo.example".into())));
        // The machine Pyo runs on updates with install.sh.
        k.write(connect::OWN_SERVER, "#!/bin/sh\n");
        assert!(machine(&k.ctx()).unwrap_err().plain.contains("install.sh"));
        // A sandbox server: its config.
        k.write(CONFIG, r#"{"outbound":{"pyoUrl":"https://pyo.example/"}}"#);
        assert_eq!(machine(&k.ctx()).unwrap(), ("sandbox", Some("https://pyo.example".into())));
    }
}
