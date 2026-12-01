//! Tailscale on this machine: installed from Tailscale's own package
//! repository with its signing key checked by fingerprint, joined with a
//! key that never shows in a tool's arguments, Tailnet Lock waited for, and
//! this machine's names on the tailnet. The setup scripts' `pyo:repos`,
//! `pyo:tailnet-lock` and `pyo:tailnet-host` blocks.

use serde_json::Value;

use crate::{
    steps,
    sys::{Ctx, Problem},
};

/// The fingerprint of Tailscale's package signing key.
pub const TAILSCALE_KEY: &str = "2596A99EAAB33821893C0A79458CA832957F5868";
const REPO: &str = "https://pkgs.tailscale.com/stable";
const OTHER: &str = "Install Tailscale (https://tailscale.com/download/linux) and run this again.";
/// Where a Tailscale key waits for `tailscale up`, root's only.
const KEY_FILE: &str = "/run/pyo-server/tailscale-key";
/// A keyring of its own for checking a downloaded key.
const GNUPG: &str = "/var/lib/pyo-server/gnupg";

/// A field of /etc/os-release, without its quotes.
pub fn os_field(ctx: &Ctx, name: &str) -> String {
    let text = ctx.read("/etc/os-release").unwrap_or_default();
    text.lines()
        .find_map(|l| l.strip_prefix(&format!("{name}=")))
        .map(|v| v.replace('"', ""))
        .unwrap_or_default()
}

/// The key with fingerprint `fpr` from `url` into `out` (only that key),
/// or an error. `armor`: as text, for rpm.
pub fn signing_key(
    ctx: &Ctx,
    url: &str,
    fpr: &str,
    out: &str,
    armor: bool,
) -> Result<(), Problem> {
    if !ctx.has("gpg") {
        if ctx.has("apt-get") {
            if ctx.run(&["apt-get", "update", "-qq"]).ok {
                ctx.run(&["apt-get", "install", "-y", "-qq", "gnupg"]);
            }
        } else if let Some(pm) = ["dnf", "yum"].into_iter().find(|pm| ctx.has(pm)) {
            ctx.run(&[pm, "install", "-y", "-q", "gnupg2"]);
        }
        if !ctx.has("gpg") {
            return Err(Problem::new(format!(
                "gpg is missing, so the signing key at {url} can't be checked. Install gnupg and run this again."
            )));
        }
    }
    let home = ctx.path(GNUPG);
    let _ = std::fs::remove_dir_all(&home);
    let made = std::fs::create_dir_all(&home).and_then(|()| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))
    });
    if let Err(e) = made {
        return Err(crate::sys::cannot_write(GNUPG, &e));
    }
    let result = check_key(ctx, url, fpr, out, armor);
    ctx.run_env(&["gpgconf", "--kill", "all"], &[("GNUPGHOME", GNUPG)]);
    let _ = std::fs::remove_dir_all(&home);
    result
}

fn check_key(ctx: &Ctx, url: &str, fpr: &str, out: &str, armor: bool) -> Result<(), Problem> {
    let key = format!("{GNUPG}/key");
    let mut get = crate::sys::Get::new(url);
    get.seconds = 60;
    if let Err(why) = ctx.get(&get, Some(&ctx.path(&key))) {
        return Err(Problem::with(
            format!(
                "Couldn't download the signing key {url}. Check this machine's internet connection and run the same command again."
            ),
            why,
        ));
    }
    let home = [("GNUPGHOME", GNUPG)];
    let imported = ctx.run_env(&["gpg", "--batch", "--quiet", "--import", key.as_str()], &home);
    let listed = imported.ok
        && ctx
            .run_env(&["gpg", "--batch", "--with-colons", "--fingerprint", fpr], &home)
            .text()
            .lines()
            .any(|l| l == format!("fpr:::::::::{fpr}:"));
    let mut export = vec!["gpg", "--batch"];
    if armor {
        export.push("--armor");
    }
    export.extend(["--export", fpr]);
    let exported = if listed {
        Some(ctx.run_env(&export, &home)).filter(|o| o.ok && !o.stdout.is_empty())
    } else {
        None
    };
    let Some(exported) = exported else {
        return Err(Problem::new(format!(
            "The signing key at {url} isn't the expected one ({fpr}), so it won't be used."
        )));
    };
    ctx.write(out, &exported.stdout, 0o644)
}

/// Tailscale, unless it's installed: from Tailscale's repository with apt
/// (Debian, Ubuntu and their derivatives) or dnf/yum (Fedora, RHEL and
/// RHEL-compatible systems).
pub fn install(ctx: &Ctx) -> Result<(), Problem> {
    if ctx.has("tailscale") {
        return Ok(());
    }
    let id = os_field(ctx, "ID");
    ctx.log.line("Installing Tailscale from its package repository");
    let installed = if ctx.has("apt-get") {
        let (path, code) = match id.as_str() {
            "ubuntu" | "debian" => (id.clone(), os_field(ctx, "VERSION_CODENAME")),
            _ => match os_field(ctx, "UBUNTU_CODENAME") {
                c if !c.is_empty() => ("ubuntu".into(), c),
                _ => ("debian".into(), os_field(ctx, "DEBIAN_CODENAME")),
            },
        };
        if code.is_empty() {
            return Err(Problem::new(format!(
                "Pyo can't tell which Debian or Ubuntu release this is. {OTHER}"
            )));
        }
        let keyring = "/usr/share/keyrings/tailscale-archive-keyring.gpg";
        signing_key(
            ctx,
            &format!("{REPO}/{path}/{code}.noarmor.gpg"),
            TAILSCALE_KEY,
            keyring,
            false,
        )?;
        ctx.write(
            "/etc/apt/sources.list.d/tailscale.list",
            format!("deb [signed-by={keyring}] {REPO}/{path} {code} main\n").as_bytes(),
            0o644,
        )?;
        let update = ctx.run(&["apt-get", "update", "-qq"]);
        if update.ok {
            ctx.run(&["apt-get", "install", "-y", "-qq", "tailscale"])
        } else {
            update
        }
    } else if let Some(pm) = ["dnf", "yum"].into_iter().find(|pm| ctx.has(pm)) {
        let path = match id.as_str() {
            "fedora" => "fedora".to_owned(),
            "rhel" | "centos" | "rocky" | "almalinux" | "ol" => {
                let version = os_field(ctx, "VERSION_ID");
                format!("rhel/{}", version.split('.').next().unwrap_or(""))
            }
            _ => {
                return Err(Problem::new(format!(
                    "Pyo installs Tailscale on Fedora and RHEL-compatible systems, not {id}. {OTHER}"
                )));
            }
        };
        let key = "/etc/pki/rpm-gpg/RPM-GPG-KEY-tailscale";
        signing_key(
            ctx,
            &format!("{REPO}/{path}/repo.gpg"),
            TAILSCALE_KEY,
            key,
            true,
        )?;
        ctx.write("/etc/yum.repos.d/tailscale.repo", yum_repo(&path).as_bytes(), 0o644)?;
        ctx.run(&[pm, "install", "-y", "-q", "tailscale"])
    } else {
        return Err(Problem::new(format!(
            "Pyo installs Tailscale with apt, dnf or yum, and this system has none. {OTHER}"
        )));
    };
    if !ctx.has("tailscale") {
        steps::show_tail(ctx, &installed);
        return Err(Problem::new(
            "Tailscale didn't install. Its package manager's last lines are above. Run the same command again.",
        ));
    }
    Ok(())
}

/// Tailscale's rpm repository.
pub fn yum_repo(path: &str) -> String {
    format!(
        "[tailscale-stable]\nname=Tailscale stable\nbaseurl={REPO}/{path}/$basearch\nenabled=1\ntype=rpm\nrepo_gpgcheck=1\ngpgcheck=1\ngpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-tailscale\n"
    )
}

/// This machine's tailnet IPv4, when it's on a tailnet.
pub fn ip(ctx: &Ctx) -> Option<String> {
    let out = ctx.run(&["tailscale", "ip", "-4"]);
    out.text()
        .lines()
        .next()
        .map(str::trim)
        .filter(|l| out.ok && !l.is_empty())
        .map(str::to_owned)
}

/// `tailscale up` with the key in a root-only file, never in its
/// arguments. The file goes after.
pub fn up(ctx: &Ctx, key: &str, hostname: &str) -> Result<(), Problem> {
    ctx.write(KEY_FILE, key.as_bytes(), 0o600)?;
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(dir) = ctx.path(KEY_FILE).parent() {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    let auth = format!("--auth-key=file:{KEY_FILE}");
    let mut argv = vec!["tailscale", "up", auth.as_str()];
    if !hostname.is_empty() {
        argv.extend(["--hostname", hostname]);
    }
    argv.extend(["--timeout", "120s"]);
    steps::quietly(ctx, "Joining your tailnet…", &argv);
    let _ = std::fs::remove_file(ctx.path(KEY_FILE));
    Ok(())
}

/// With Tailnet Lock on, a new machine waits until a signing device signs
/// its key: the command to run there, then the wait (up to an hour).
pub fn lock_wait(ctx: &Ctx) -> Result<(), Problem> {
    let status = |ctx: &Ctx| -> Option<Value> {
        let out = ctx.run(&["tailscale", "lock", "status", "--json"]);
        out.ok.then(|| serde_json::from_slice(&out.stdout).ok()).flatten()
    };
    let Some(js) = status(ctx) else { return Ok(()) };
    if js["Enabled"] != true || js["NodeKeySigned"] == true {
        return Ok(());
    }
    let key = js["NodeKey"].as_str().unwrap_or("");
    ctx.ui
        .line("Your tailnet has Tailnet Lock on. On a signing device, run:");
    ctx.ui.line(&format!("  tailscale lock sign {key}"));
    let mut signed = || status(ctx).is_some_and(|js| js["NodeKeySigned"] == true);
    if steps::wait_until(ctx, "Waiting for the signature…", 3600, false, &mut signed) {
        ctx.ui.line("Signed.");
        return Ok(());
    }
    Err(Problem::new(
        "This machine isn't signed yet. Sign it and run this again.",
    ))
}

/// A tailnet machine's address, from the MagicDNS name Pyo's commands give
/// (`<host>.<tailnet>.ts.net`): its IPv4 from Tailscale's own list, so it
/// needn't resolve through DNS here, else from DNS. What k3s and the
/// registry login keep is then the IP, which needs no DNS later either. An
/// IP, or a name neither knows, as it is.
pub fn host(ctx: &Ctx, h: &str) -> String {
    let name = h.trim_end_matches('.');
    if !name.ends_with(".ts.net") {
        return h.to_owned();
    }
    let first = |out: crate::sys::Out| {
        out.ok
            .then(|| out.text().split_whitespace().next().map(str::to_owned))
            .flatten()
    };
    if ctx.has("tailscale")
        && let Some(ip) = first(ctx.run(&["tailscale", "ip", "-4", &format!("{name}.")]))
    {
        return ip;
    }
    first(ctx.run(&["getent", "ahostsv4", name])).unwrap_or_else(|| h.to_owned())
}

/// `host:port` with the host as [`host`] has it.
pub fn hostport(ctx: &Ctx, hp: &str) -> String {
    match hp.rsplit_once(':') {
        Some((h, port)) => format!("{}:{port}", host(ctx, h)),
        None => host(ctx, hp),
    }
}

/// This machine on its tailnet: its host name and its full name there.
#[derive(Debug, Clone, PartialEq)]
pub struct Me {
    pub host: String,
    /// Like `sbx-1.tail1234.ts.net`, without the last dot.
    pub name: String,
    /// It carries `tag:pyo`.
    pub pyo: bool,
}

pub fn me(ctx: &Ctx) -> Option<Me> {
    let out = ctx.run(&["tailscale", "status", "--json", "--peers=false"]);
    let js: Value = serde_json::from_slice(&out.stdout).ok()?;
    let me = &js["Self"];
    Some(Me {
        host: me["HostName"].as_str().unwrap_or("").to_owned(),
        name: me["DNSName"]
            .as_str()
            .unwrap_or("")
            .trim_end_matches('.')
            .to_owned(),
        pyo: me["Tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().any(|t| t == "tag:pyo")),
    })
}
