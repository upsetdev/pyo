//! Machine mode: after the usual setup, PID 1 hands over to systemd.
//!
//! The daemon asks for it with `PYO_ENVD_MACHINE=1` on the kernel command
//! line. PID 1 mounts the writable root as always ([`crate::init`]), then
//! writes a unit that runs the server (`pyo-envd serve`) into it, turns
//! off what would fight envd over the network or the console, and execs
//! systemd. systemd keeps PID 1 and starts the server like any service, so
//! the terminal, exec, files and ports work as before, and the sandbox can
//! run what needs systemd: Docker, k3s, Tailscale.
//!
//! Everything it writes goes to the sandbox's own writable layer. The
//! template stays as it is.

use std::ffi::CString;
use std::path::Path;

/// systemd, where Ubuntu and Debian have it.
pub const SYSTEMD: &str = "/lib/systemd/systemd";
const UNIT: &str = "/etc/systemd/system/pyo-envd.service";
const WANTS: &str = "/etc/systemd/system/sysinit.target.wants/pyo-envd.service";
/// envd sets the address, the route and resolv.conf, and the daemon
/// talks to it over vsock, not a console. These would undo or wait on that.
const MASKED: &[&str] = &[
    "systemd-networkd.service",
    "systemd-networkd.socket",
    "systemd-networkd-wait-online.service",
    "systemd-resolved.service",
    "serial-getty@ttyS0.service",
    "getty@tty1.service",
];
/// Under `/var/lib`: where container runtimes keep their layers. On the
/// scratch disk in machine mode (see `init::container_storage`).
pub const CONTAINER_DIRS: &[&str] = &["rancher", "docker", "containerd", "kubelet"];
/// What the server's unit gets from PID 1: the settings the server reads,
/// and the environment commands run with ([`crate::init`] sets it), which
/// systemd would leave out.
const PASSED: &[&str] = &[
    "PYO_ENVD_LISTEN",
    "PYO_ENVD_READY",
    "PATH",
    "HOME",
    "LANG",
    "TERM",
];
/// Debian and Ubuntu images ship this file to keep packages from starting
/// their services while an image is built.
const POLICY_RC_D: &str = "usr/sbin/policy-rc.d";

/// Whether the kernel command line asked for machine mode.
pub fn wanted() -> bool {
    std::env::var("PYO_ENVD_MACHINE").is_ok_and(|v| v == "1")
}

/// The server's unit. It starts early and outside the default ordering, so
/// the daemon hears from it as soon as it would without systemd. Stopping
/// or restarting it leaves the commands it started running.
pub fn unit(env: &[(String, String)]) -> String {
    let mut u = String::from(
        "[Unit]\n\
         Description=Pyo sandbox agent\n\
         DefaultDependencies=no\n\
         After=local-fs.target\n\
         \n\
         [Service]\n\
         ExecStart=/sbin/pyo-envd serve\n\
         Restart=always\n\
         RestartSec=100ms\n\
         KillMode=process\n",
    );
    for (k, v) in env {
        u.push_str(&format!("Environment={k}={v}\n"));
    }
    u.push_str("\n[Install]\nWantedBy=sysinit.target\n");
    u
}

/// Hands PID 1 to systemd. Returns only when it can't, after saying why:
/// then PID 1 goes on as in a sandbox without machine mode.
pub fn hand_over() {
    if !Path::new(SYSTEMD).is_file() {
        eprintln!("pyo-envd: machine mode needs systemd at {SYSTEMD}, which this template doesn't have");
        return;
    }
    if let Err(e) = prepare() {
        eprintln!("pyo-envd: can't prepare machine mode: {e}");
        return;
    }
    let path = CString::new(SYSTEMD).expect("no NUL");
    let argv = [path.as_ptr(), std::ptr::null()];
    // SAFETY: a NUL-terminated argv of valid C strings.
    unsafe { libc::execv(path.as_ptr(), argv.as_ptr()) };
    eprintln!(
        "pyo-envd: can't start systemd: {}",
        std::io::Error::last_os_error()
    );
}

fn prepare() -> std::io::Result<()> {
    let env: Vec<(String, String)> = PASSED
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    write(UNIT, &unit(&env))?;
    symlink(UNIT, WANTS)?;
    for m in MASKED {
        symlink("/dev/null", &format!("/etc/systemd/system/{m}"))?;
    }
    // Each sandbox gets its own machine id: systemd makes one when the
    // file is empty. A template's would be the same in all of them.
    write("/etc/machine-id", "")?;
    // Its hostname, which systemd reads from here (k3s names its node by it).
    let hostname = std::env::var("PYO_ENVD_HOSTNAME")
        .ok()
        .filter(|h| valid_hostname(h));
    if let Some(h) = &hostname {
        write("/etc/hostname", &format!("{h}\n"))?;
    }
    // These three make the machine easier to use. One that fails is logged
    // and passed over, so it can't keep systemd from starting.
    let root = Path::new("/");
    for (what, done) in [
        ("link the D-Bus machine id", link_dbus_machine_id(root)),
        ("write /etc/hosts", write_hosts(root, hostname.as_deref())),
        ("let packages start their services", allow_service_starts(root)),
    ] {
        if let Err(e) = done {
            eprintln!("pyo-envd: machine mode can't {what}: {e}");
        }
    }
    Ok(())
}

/// D-Bus keeps a machine id of its own. An image that installed dbus in
/// a Docker build has it as a file, the same in every sandbox. It becomes
/// a link to `/etc/machine-id`, as on an installed Debian. A link or no
/// file at all is left alone.
fn link_dbus_machine_id(root: &Path) -> std::io::Result<()> {
    let path = root.join("var/lib/dbus/machine-id");
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => {
            std::fs::remove_file(&path)?;
            std::os::unix::fs::symlink("/etc/machine-id", &path)
        }
        _ => Ok(()),
    }
}

/// `/etc/hosts` as Debian writes it: localhost, and the machine's own name
/// on 127.0.1.1, so the name resolves without asking a resolver.
fn hosts(hostname: Option<&str>) -> String {
    let mut h = String::from("127.0.0.1 localhost\n");
    if let Some(name) = hostname {
        h.push_str(&format!("127.0.1.1 {name}\n"));
    }
    h.push_str("::1 localhost\n");
    h
}

/// Writes `/etc/hosts` when the image has none or an empty one, as an
/// image built with Docker does. Without it `sudo` warns that it can't
/// resolve the host. A template's own file is kept.
fn write_hosts(root: &Path, hostname: Option<&str>) -> std::io::Result<()> {
    let path = root.join("etc/hosts");
    match std::fs::read(&path) {
        Ok(b) if !b.trim_ascii().is_empty() => return Ok(()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::write(&path, hosts(hostname))
}

/// Lets packages start their services when they're installed, as on any
/// machine with systemd. With the image's [`POLICY_RC_D`] in place,
/// `apt install` enables a service (Tailscale, Docker) and leaves it
/// stopped.
fn allow_service_starts(root: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(root.join(POLICY_RC_D)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A hostname systemd takes as it is: 1 to 63 lowercase letters, digits
/// and dashes, not starting or ending with a dash.
pub fn valid_hostname(h: &str) -> bool {
    (1..=63).contains(&h.len())
        && !h.starts_with('-')
        && !h.ends_with('-')
        && h.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn write(path: &str, body: &str) -> std::io::Result<()> {
    if let Some(dir) = Path::new(path).parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, body)
}

fn symlink(target: &str, link: &str) -> std::io::Result<()> {
    if let Some(dir) = Path::new(link).parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(link);
    std::os::unix::fs::symlink(target, link)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty directory that stands in for the sandbox's root.
    fn temp_root(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pyo-envd-machine-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_unit_runs_the_server_early_and_passes_its_settings() {
        let u = unit(&[
            ("PYO_ENVD_LISTEN".into(), "vsock:52".into()),
            ("PYO_ENVD_READY".into(), "vsock:2:1024".into()),
            ("HOME".into(), "/root".into()),
        ]);
        assert!(u.contains("ExecStart=/sbin/pyo-envd serve\n"));
        assert!(u.contains("DefaultDependencies=no\n"));
        assert!(u.contains("KillMode=process\n"));
        assert!(u.contains("Environment=PYO_ENVD_LISTEN=vsock:52\n"));
        assert!(u.contains("Environment=PYO_ENVD_READY=vsock:2:1024\n"));
        assert!(u.contains("Environment=HOME=/root\n"));
        assert!(u.ends_with("WantedBy=sysinit.target\n"));
    }

    #[test]
    fn packages_may_start_their_services() {
        let root = temp_root("policy");
        // An image without the file: nothing to do.
        allow_service_starts(&root).unwrap();
        let file = root.join("usr/sbin/policy-rc.d");
        std::fs::create_dir_all(root.join("usr/sbin")).unwrap();
        std::fs::write(&file, "#!/bin/sh\nexit 101\n").unwrap();
        std::fs::write(root.join("usr/sbin/other"), "").unwrap();
        allow_service_starts(&root).unwrap();
        assert!(!file.exists());
        assert!(root.join("usr/sbin/other").exists(), "only that file goes");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_machine_resolves_its_own_name() {
        let root = temp_root("hosts");
        std::fs::create_dir_all(root.join("etc")).unwrap();
        let file = root.join("etc/hosts");
        let name = "sbx-a7k5otqkd5c6";
        let want = "127.0.0.1 localhost\n127.0.1.1 sbx-a7k5otqkd5c6\n::1 localhost\n";
        // Missing: written.
        write_hosts(&root, Some(name)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
        // Empty, as Docker leaves it in an image: written.
        std::fs::write(&file, "\n").unwrap();
        write_hosts(&root, Some(name)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
        // A template's own: kept.
        std::fs::write(&file, "127.0.0.1 localhost mine\n").unwrap();
        write_hosts(&root, Some(name)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "127.0.0.1 localhost mine\n"
        );
        // Without a name, localhost only.
        assert_eq!(hosts(None), "127.0.0.1 localhost\n::1 localhost\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dbus_takes_the_machines_own_id() {
        let root = temp_root("dbus");
        let file = root.join("var/lib/dbus/machine-id");
        // Missing: left alone.
        link_dbus_machine_id(&root).unwrap();
        assert!(std::fs::symlink_metadata(&file).is_err());
        // An id from the image's build: replaced by a link.
        std::fs::create_dir_all(root.join("var/lib/dbus")).unwrap();
        std::fs::write(&file, "0123456789abcdef0123456789abcdef\n").unwrap();
        link_dbus_machine_id(&root).unwrap();
        assert_eq!(
            std::fs::read_link(&file).unwrap(),
            std::path::PathBuf::from("/etc/machine-id")
        );
        // Already a link: left as it is.
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink("../../../etc/machine-id", &file).unwrap();
        link_dbus_machine_id(&root).unwrap();
        assert_eq!(
            std::fs::read_link(&file).unwrap(),
            std::path::PathBuf::from("../../../etc/machine-id")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hostnames() {
        assert!(valid_hostname("sbx-a7k5otqkd5c6"));
        assert!(!valid_hostname(""));
        assert!(!valid_hostname("-a"));
        assert!(!valid_hostname("a-"));
        assert!(!valid_hostname("Sbx"));
        assert!(!valid_hostname("a.b"));
        assert!(!valid_hostname(&"a".repeat(64)));
    }
}
