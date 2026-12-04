//! k3s on a cluster's server: downloaded and checked before anything is
//! installed, put in place, and set up for the tailnet and for the
//! machine's memory. The scripts' `pyo:k3s`, `pyo:k3s-tailnet` and
//! `pyo:small-machine` blocks.

use std::path::Path;

use crate::{
    cmd::sandbox::sha256_file,
    sys::{Ctx, Get, Problem, cannot_write},
};

/// deploy/k3s.env: the k3s that Pyo installs, and the sums that check it.
const PIN: &str = include_str!("../../../../deploy/k3s.env");

/// The pinned k3s: its version, its installer's SHA-256 and its binaries'.
#[derive(Debug, Clone, Copy)]
pub struct Pin {
    pub version: &'static str,
    pub installer: &'static str,
    pub amd64: &'static str,
    pub arm64: &'static str,
}

#[cfg(test)]
thread_local! {
    /// A pin a test sets: no test file matches the real sums.
    pub static TEST_PIN: std::cell::Cell<Option<Pin>> = const { std::cell::Cell::new(None) };
}

pub fn pin() -> Pin {
    #[cfg(test)]
    if let Some(p) = TEST_PIN.with(std::cell::Cell::get) {
        return p;
    }
    let field = |key: &str| {
        PIN.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .unwrap_or("")
    };
    Pin {
        version: field("PYO_K3S_VERSION"),
        installer: field("PYO_K3S_INSTALLER_SHA256"),
        amd64: field("PYO_K3S_SHA256_AMD64"),
        arm64: field("PYO_K3S_SHA256_ARM64"),
    }
}

/// `v<a>.<b>.<c>+k3s<n>`.
pub fn version_ok(v: &str) -> bool {
    let Some(rest) = v.strip_prefix('v') else { return false };
    let Some((semver, build)) = rest.split_once("+k3s") else { return false };
    let parts: Vec<&str> = semver.split('.').collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    parts.len() == 3 && parts.iter().all(|p| digits(p)) && digits(build)
}

fn sum_ok(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A download with the scripts' four tries.
fn download(ctx: &Ctx, url: &str, to: &Path) -> Result<(), Problem> {
    let mut get = Get::new(url);
    get.seconds = 600;
    get.retries = 3;
    ctx.get(&get, Some(to)).map(|_| ()).map_err(|why| {
        Problem::with(
            format!("Couldn't download {url}. Check this machine's internet connection and run the same command again."),
            why,
        )
    })
}

/// k3s `version` into `dir` (`install.sh` and `k3s`), checked: the
/// installer at the pinned version's tag against its pinned SHA-256, and
/// the binary against the pinned SHA-256 for this processor, or, for
/// another version (a cluster that runs one), against that GitHub
/// release's checksum list.
pub fn fetch(ctx: &Ctx, dir: &Path, version: &str) -> Result<(), Problem> {
    fetch_with(ctx, dir, version, &pin())
}

/// The same against `pin`: a release's own (release.json's `k3s`).
pub fn fetch_pinned(ctx: &Ctx, dir: &Path, version: &str, pin: &Pin) -> Result<(), Problem> {
    fetch_with(ctx, dir, version, pin)
}

fn fetch_with(ctx: &Ctx, dir: &Path, version: &str, pin: &Pin) -> Result<(), Problem> {
    let (arch, bin, pinned) = match ctx.arch {
        "x86_64" => ("amd64", "k3s", pin.amd64),
        "aarch64" => ("arm64", "k3s-arm64", pin.arm64),
        other => return Err(Problem::new(format!("There's no k3s for {other}."))),
    };
    if !version_ok(pin.version) || !sum_ok(pin.installer) {
        return Err(Problem::new("This pyo-server doesn't say which k3s to install."));
    }
    if !version_ok(version) {
        return Err(Problem::new(format!(
            "\"{version}\" isn't a k3s version, like {}.",
            pin.version
        )));
    }
    std::fs::create_dir_all(dir).map_err(|e| cannot_write(&dir.to_string_lossy(), &e))?;
    let rel = format!(
        "https://github.com/k3s-io/k3s/releases/download/{}",
        version.replace('+', "%2B")
    );
    let installer = dir.join("install.sh");
    download(
        ctx,
        &format!(
            "https://raw.githubusercontent.com/k3s-io/k3s/{}/install.sh",
            pin.version.replace('+', "%2B")
        ),
        &installer,
    )?;
    if sha256_file(&installer).ok().as_deref() != Some(pin.installer) {
        return Err(Problem::new(
            "The downloaded k3s installer doesn't match the expected checksum, so it won't run.",
        ));
    }
    let want = if version == pin.version {
        pinned.to_owned()
    } else {
        let list = dir.join("sha256sum.txt");
        download(ctx, &format!("{rel}/sha256sum-{arch}.txt"), &list)?;
        std::fs::read_to_string(&list)
            .unwrap_or_default()
            .lines()
            .find_map(|l| {
                let mut f = l.split_whitespace();
                let (sum, name) = (f.next()?, f.next()?);
                (name == bin).then(|| sum.to_owned())
            })
            .unwrap_or_default()
    };
    if !sum_ok(&want) {
        return Err(Problem::new(format!(
            "There's no checksum for k3s {version} ({bin})."
        )));
    }
    let binary = dir.join("k3s");
    download(ctx, &format!("{rel}/{bin}"), &binary)?;
    if sha256_file(&binary).ok().as_deref() != Some(want.as_str()) {
        return Err(Problem::new(
            "The downloaded k3s binary doesn't match the expected checksum, so it won't be installed.",
        ));
    }
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| cannot_write("k3s", &e))
}

/// The downloaded k3s into /usr/local/bin, then k3s's installer with
/// `args` (and `env`: `K3S_URL`, `K3S_TOKEN`, `INSTALL_K3S_EXEC`).
pub fn install(
    ctx: &Ctx,
    msg: &str,
    dir: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Result<(), Problem> {
    let (binary, installer) = (dir.join("k3s"), dir.join("install.sh"));
    if !crate::sys::executable(&binary) || !installer.is_file() {
        return Err(Problem::new("k3s wasn't downloaded. Run the same command again."));
    }
    let staged = ctx.path("/usr/local/bin/.k3s.new");
    let _ = std::fs::remove_file(&staged);
    std::fs::copy(&binary, &staged)
        .and_then(|_| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
        })
        .and_then(|()| std::fs::rename(&staged, ctx.path("/usr/local/bin/k3s")))
        .map_err(|e| cannot_write("/usr/local/bin/k3s", &e))?;
    let script = installer.to_string_lossy().into_owned();
    let mut argv = vec!["sh", script.as_str()];
    argv.extend_from_slice(args);
    let mut all = vec![
        ("INSTALL_K3S_SKIP_DOWNLOAD", "binary"),
        ("INSTALL_K3S_BIN_DIR", "/usr/local/bin"),
    ];
    all.extend_from_slice(env);
    ctx.ui.start(msg);
    let out = ctx.run_env(&argv, &all);
    if out.ok {
        ctx.ui.ok();
        return Ok(());
    }
    ctx.ui.fail();
    crate::steps::show_tail(ctx, &out);
    Err(Problem::new("k3s didn't install. Run the same command again."))
}

/// k3s over the tailnet: the node's address and flannel's interface are
/// Tailscale's, in their own drop-in. With names, the Kubernetes API's
/// certificate names them too. True when it wrote something new.
pub const TAILNET_CONFIG: &str = "/etc/rancher/k3s/config.yaml.d/40-pyo-tailnet.yaml";

pub fn tailnet_config(ctx: &Ctx, ip: &str, names: &[&str]) -> Result<bool, Problem> {
    // tailscaled's drop-in, written each time: no k3s restart for it.
    use pyo_proto::system::{TAILSCALED_DROP_IN, TAILSCALED_DROP_IN_TEXT};
    if ctx.read(TAILSCALED_DROP_IN).as_deref() != Some(TAILSCALED_DROP_IN_TEXT) {
        ctx.write(TAILSCALED_DROP_IN, TAILSCALED_DROP_IN_TEXT.as_bytes(), 0o644)?;
        ctx.run(&["systemctl", "daemon-reload"]);
    }
    let mut new = format!("node-ip: \"{ip}\"\nflannel-iface: tailscale0\n");
    if !names.is_empty() {
        new.push_str("tls-san+:\n");
        for n in names {
            new.push_str(&format!("  - \"{n}\"\n"));
        }
    }
    if ctx.read(TAILNET_CONFIG).as_deref() == Some(new.as_str()) {
        return Ok(false);
    }
    ctx.write(TAILNET_CONFIG, new.as_bytes(), 0o644)?;
    Ok(true)
}

/// k3s's own unit, where its installer writes it.
pub const SERVER_UNIT: &str = "/etc/systemd/system/k3s.service";

/// Flags that pin k3s to an address or an interface. In its unit they win
/// over [`TAILNET_CONFIG`]: a k3s installed by hand may have them.
const ADDRESS_FLAGS: [&str; 3] = ["--node-ip", "--advertise-address", "--flannel-iface"];

/// k3s's unit without [`ADDRESS_FLAGS`] (each with its value) in its
/// ExecStart, one argument a line as k3s's installer writes it. None when
/// it has none of them.
pub fn without_address_flags(unit: &str) -> Option<String> {
    let continues = |l: &str| l.trim_end().ends_with('\\');
    // Some(true): the flag, its value on the next line; Some(false): flag=value.
    let flag = |l: &str| {
        let t = l.trim().trim_end_matches('\\').trim().trim_matches(['\'', '"']);
        ADDRESS_FLAGS.iter().find_map(|f| {
            if t == *f {
                Some(true)
            } else {
                t.strip_prefix(f).filter(|r| r.starts_with('=')).map(|_| false)
            }
        })
    };
    let mut out: Vec<String> = vec![];
    let mut lines = unit.lines();
    let (mut exec, mut changed) = (false, false);
    while let Some(l) = lines.next() {
        if exec && let Some(with_value) = flag(l) {
            changed = true;
            let mut more = continues(l);
            if with_value && more {
                more = lines.next().is_some_and(continues);
            }
            // What went was the last argument: the one before ends it.
            if !more {
                if let Some(prev) = out.last_mut() {
                    *prev = prev.trim_end().trim_end_matches('\\').trim_end().to_owned();
                }
                exec = false;
            }
            continue;
        }
        exec = if exec { continues(l) } else { l.trim_start().starts_with("ExecStart=") && continues(l) };
        out.push(l.to_owned());
    }
    changed.then(|| {
        let mut s = out.join("\n");
        if unit.ends_with('\n') {
            s.push('\n');
        }
        s
    })
}

/// The memory helper k3s's unit runs at every boot: k3s's GOMEMLIMIT,
/// kubelet's reservations and disk settings, compressed swap. The same
/// file the scripts write (a test keeps them equal).
pub const MEMORY_HELPER: &str = include_str!("../../assets/pyo-memory.sh");
pub const HELPER: &str = "/usr/local/lib/pyo-memory.sh";
pub const MEMORY_CONFIG: &str = "/etc/rancher/k3s/config.yaml.d/50-pyo-memory.yaml";

/// k3s's memory settings, set up before k3s is installed (or on one that
/// is, with a restart after). `unit`: `k3s`, or `k3s-agent` on a joined
/// server. True when what k3s runs with changed.
pub fn small_machine(ctx: &Ctx, unit: &str) -> Result<bool, Problem> {
    let before = format!(
        "{}{}",
        ctx.read(MEMORY_CONFIG).unwrap_or_default(),
        ctx.read("/run/pyo-k3s.env").unwrap_or_default()
    );
    ctx.write(HELPER, MEMORY_HELPER.as_bytes(), 0o755)?;
    let helper = ctx.at(HELPER);
    let config = ctx.at(MEMORY_CONFIG);
    let dropin = format!(
        "# Managed by Pyo: GOMEMLIMIT on a small machine and what kubelet sets aside, worked out at each start.\n[Service]\nExecStartPre=-/bin/sh -c '{HELPER} k3s-env > /run/pyo-k3s.env'\nExecStartPre=-{HELPER} k3s-config {MEMORY_CONFIG}\nEnvironmentFile=-/run/pyo-k3s.env\n"
    );
    ctx.write(
        &format!("/etc/systemd/system/{unit}.service.d/pyo-memory.conf"),
        dropin.as_bytes(),
        0o644,
    )?;
    let zram = format!(
        "[Unit]\nDescription=Pyo: compressed swap in memory (zram) on a small machine\nBefore={unit}.service\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart={HELPER} zram-start\nExecStop={HELPER} zram-stop\n[Install]\nWantedBy=multi-user.target\n"
    );
    ctx.write("/etc/systemd/system/pyo-zram.service", zram.as_bytes(), 0o644)?;
    ctx.run(&["systemctl", "daemon-reload"]);
    if !ctx
        .run(&["systemctl", "enable", "--now", "pyo-zram.service"])
        .ok
    {
        ctx.ui
            .err_line("Couldn't set up compressed swap. Going on without it.");
    }
    let env = ctx.run(&[helper.as_str(), "k3s-env"]).text();
    ctx.run(&[helper.as_str(), "k3s-config", config.as_str()]);
    let after = format!(
        "{}{}",
        ctx.read(MEMORY_CONFIG).unwrap_or_default(),
        if env.is_empty() { String::new() } else { format!("{env}\n") }
    );
    Ok(before != after)
}

/// The same on a k3s that's installed (`unit` runs): k3s restarts when
/// what it runs with changed. Containers keep running meanwhile.
pub fn memory_refresh(ctx: &Ctx, unit: &str) -> Result<bool, Problem> {
    if !ctx.run(&["systemctl", "cat", &format!("{unit}.service")]).ok {
        return Ok(false);
    }
    if !small_machine(ctx, unit)? {
        return Ok(false);
    }
    ctx.ui.line("k3s restarts briefly. Services keep running.");
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{Kit, out};

    #[test]
    fn the_pin_is_deploy_k3s_env() {
        let p = pin();
        assert!(version_ok(p.version), "{}", p.version);
        assert!(sum_ok(p.installer) && sum_ok(p.amd64) && sum_ok(p.arm64));
        for v in ["v1.37.2+k3s1", "v1.30.10+k3s12"] {
            assert!(version_ok(v), "{v}");
        }
        for v in ["1.37.2+k3s1", "v1.37+k3s1", "v1.37.2", "v1.37.2+k3s", "v1.37.2+k3sx", "v1.37.2-rc1+k3s1"] {
            assert!(!version_ok(v), "{v}");
        }
    }

    #[test]
    fn the_memory_helper_is_the_scripts_own() {
        // While the scripts write it too, both copies are the same file.
        for script in [
            include_str!("../../../pyo-api/assets/join.sh"),
            include_str!("../../../pyo-api/assets/connect.sh"),
            include_str!("../../../../deploy/install.sh"),
        ] {
            let start = "  cat > /usr/local/lib/pyo-memory.sh <<'MEMORY'\n";
            let body = &script[script.find(start).expect("the heredoc") + start.len()..];
            let body = &body[..body.find("\nMEMORY\n").expect("its end") + 1];
            assert_eq!(body, MEMORY_HELPER);
        }
    }

    fn sha(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(bytes))
    }

    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    #[test]
    fn k3s_is_checked_before_it_is_kept() {
        let k = Kit::new();
        let ctx = k.ctx();
        let dir = k.at("/work/k3s");
        let installer_url = "https://raw.githubusercontent.com/k3s-io/k3s/v1.37.2%2Bk3s1/install.sh";
        let rel = "https://github.com/k3s-io/k3s/releases/download/v1.37.2%2Bk3s1";
        k.web.page(installer_url, "#!/bin/sh\n");
        k.web.page(&format!("{rel}/k3s"), "k3s binary");
        let p = Pin {
            version: "v1.37.2+k3s1",
            installer: leak(sha(b"#!/bin/sh\n")),
            amd64: leak(sha(b"k3s binary")),
            arm64: leak("0".repeat(64)),
        };
        // The pinned version: the installer and the binary by their pins.
        fetch_with(&ctx, &dir, p.version, &p).unwrap();
        assert_eq!(std::fs::read(dir.join("k3s")).unwrap(), b"k3s binary");
        assert!(crate::sys::executable(&dir.join("k3s")));
        // A binary that isn't the pinned one isn't kept.
        let wrong = Pin { amd64: leak("1".repeat(64)), ..p };
        let e = fetch_with(&ctx, &dir, wrong.version, &wrong).unwrap_err().plain;
        assert!(e.contains("binary doesn't match"), "{e}");
        // Another version: the binary by that release's list.
        let other = "https://github.com/k3s-io/k3s/releases/download/v1.30.4%2Bk3s1";
        k.web.page(&format!("{other}/k3s"), "older k3s");
        k.web.page(
            &format!("{other}/sha256sum-amd64.txt"),
            format!("{}  k3s\n{}  k3s-airgap-images-amd64.tar\n", sha(b"older k3s"), "0".repeat(64)),
        );
        fetch_with(&ctx, &dir, "v1.30.4+k3s1", &p).unwrap();
        assert_eq!(std::fs::read(dir.join("k3s")).unwrap(), b"older k3s");
        // A list without it.
        k.web.page(&format!("{other}/sha256sum-amd64.txt"), "");
        let e = fetch_with(&ctx, &dir, "v1.30.4+k3s1", &p).unwrap_err().plain;
        assert_eq!(e, "There's no checksum for k3s v1.30.4+k3s1 (k3s).");
        // Only the pinned installer runs: a changed one stops any version,
        // before a binary is fetched.
        k.web.page(installer_url, "#!/bin/sh\necho changed\n");
        k.web.asked.borrow_mut().clear();
        let e = fetch_with(&ctx, &dir, "v1.30.4+k3s1", &p).unwrap_err().plain;
        assert!(e.contains("installer doesn't match"), "{e}");
        assert!(!k.web.asked.borrow().iter().any(|u| u.ends_with("/k3s")));
        // A version that isn't one.
        let e = fetch(&ctx, &dir, "1.30").unwrap_err().plain;
        assert!(e.contains("isn't a k3s version"), "{e}");
        // The real pin reads.
        assert!(version_ok(pin().version));
    }

    #[test]
    fn the_tailnet_drop_in_is_written_once() {
        let k = Kit::new();
        let ctx = k.ctx();
        assert!(tailnet_config(&ctx, "100.64.0.2", &[]).unwrap());
        assert_eq!(k.read(TAILNET_CONFIG), "node-ip: \"100.64.0.2\"\nflannel-iface: tailscale0\n");
        // k3s restarts after tailscaled starts (flannel's routes come back).
        let drop_in = k.read(pyo_proto::system::TAILSCALED_DROP_IN);
        assert!(drop_in.contains("RuntimeDirectoryPreserve=yes\n"), "{drop_in}");
        assert!(drop_in.contains("systemctl try-restart --no-block k3s.service k3s-agent.service"), "{drop_in}");
        assert!(!tailnet_config(&ctx, "100.64.0.2", &[]).unwrap(), "the same again changes nothing");
        assert!(tailnet_config(&ctx, "100.64.0.2", &["cp.tail1234.ts.net"]).unwrap());
        assert!(k.read(TAILNET_CONFIG).ends_with("tls-san+:\n  - \"cp.tail1234.ts.net\"\n"));
    }

    #[test]
    fn small_machine_settings_and_whether_they_changed() {
        let k = Kit::new();
        let ctx = k.ctx();
        let helper = ctx.at(HELPER);
        let config = k.at(MEMORY_CONFIG);
        let write_config = move |text: &'static str| {
            let config = config.clone();
            move |_: &[&str]| {
                std::fs::create_dir_all(config.parent().unwrap()).unwrap();
                std::fs::write(&config, text).unwrap();
                out(true, "")
            }
        };
        k.tools.on(&format!("{helper} k3s-env"), |_| out(true, "GOMEMLIMIT=819MiB\n"));
        k.tools.on(&format!("{helper} k3s-config"), write_config("kubelet-arg+:\n"));
        assert!(small_machine(&ctx, "k3s-agent").unwrap(), "new settings");
        assert_eq!(k.read(HELPER), MEMORY_HELPER);
        let dropin = k.read("/etc/systemd/system/k3s-agent.service.d/pyo-memory.conf");
        assert!(dropin.contains("k3s-config /etc/rancher/k3s/config.yaml.d/50-pyo-memory.yaml"), "{dropin}");
        assert!(k.read("/etc/systemd/system/pyo-zram.service").contains("Before=k3s-agent.service"));
        assert!(k.tools.ran("systemctl enable --now pyo-zram.service"));
        // k3s now runs with what was worked out: the same again is no change.
        k.write("/run/pyo-k3s.env", "GOMEMLIMIT=819MiB\n");
        assert!(!small_machine(&ctx, "k3s-agent").unwrap(), "nothing changed");
        // A machine given more memory: no GOMEMLIMIT any more.
        k.tools.on(&format!("{helper} k3s-env"), |_| out(true, ""));
        assert!(small_machine(&ctx, "k3s-agent").unwrap());
        // Compressed swap that won't start stops nothing.
        k.tools.says("systemctl enable --now pyo-zram.service", false, "");
        small_machine(&ctx, "k3s-agent").unwrap();
        assert!(k.said().contains("Couldn't set up compressed swap. Going on without it."));
    }

    const UNIT_HEAD: &str = "[Service]\nType=notify\nExecStartPre=-/sbin/modprobe overlay\nExecStart=/usr/local/bin/k3s \\\n    server \\\n";

    #[test]
    fn address_flags_leave_k3s_s_unit() {
        // As k3s's installer writes it: one argument a line, a blank after.
        let unit = format!(
            "{UNIT_HEAD}\t'--write-kubeconfig-mode' \\\n\t'600' \\\n\t'--node-ip' \\\n\t'10.0.0.10' \\\n\n"
        );
        assert_eq!(
            without_address_flags(&unit).unwrap(),
            format!("{UNIT_HEAD}\t'--write-kubeconfig-mode' \\\n\t'600' \\\n\n")
        );
        // Last, without a backslash: the argument before ends the command.
        let unit = format!("{UNIT_HEAD}\t'--disable=traefik' \\\n\t'--advertise-address=10.0.0.10'\nRestart=always\n");
        assert_eq!(
            without_address_flags(&unit).unwrap(),
            format!("{UNIT_HEAD}\t'--disable=traefik'\nRestart=always\n")
        );
        // In the middle, both spellings, and the interface.
        let unit = format!(
            "{UNIT_HEAD}\t'--node-ip=10.0.0.10' \\\n\t'--flannel-iface' \\\n\t'eth1' \\\n\t'--disable' \\\n\t'traefik' \\\n\n"
        );
        assert_eq!(
            without_address_flags(&unit).unwrap(),
            format!("{UNIT_HEAD}\t'--disable' \\\n\t'traefik' \\\n\n")
        );
        // None of them, or only outside ExecStart: left alone.
        assert_eq!(without_address_flags(&format!("{UNIT_HEAD}\t'--disable' \\\n\t'traefik' \\\n\n")), None);
        assert_eq!(without_address_flags("[Unit]\nDescription=--node-ip\n"), None);
    }
}
