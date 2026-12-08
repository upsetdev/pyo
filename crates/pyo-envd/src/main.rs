//! pyo-envd: the agent inside every Pyo sandbox.
//!
//! In a Firecracker VM the kernel starts it as PID 1 (`init=/sbin/pyo-envd`).
//! PID 1 sets up the machine (see [`init`]), starts the server as its child
//! and then only reaps orphans, restarting the server if it dies.
//!
//! On Firecracker the server listens on vsock port 52 and dials the host
//! once as the ready signal. On gVisor it never listens and only dials a
//! host Unix socket. See [`listen`]. `Hello` is the first frame on every
//! connection. Every connection speaks `pyo_proto::sandbox::wire`.
//!
//! Settings come from the environment, which the kernel (or runsc) fills:
//! - `PYO_ENVD_LISTEN`: `vsock:<port>`, default `vsock:52`
//! - `PYO_ENVD_READY`: `vsock:<cid>:<port>` (default `vsock:2:1024`),
//!   `unix:<path>` or `none`
//! - `PYO_ENVD_DIAL`: `unix:<path>` or `vsock:<cid>:<port>`. Dial mode, for
//!   gVisor. PID 1 then leaves the mounts to runsc.
//! - `PYO_ENVD_MACHINE=1`: machine mode on Firecracker. After its setup PID
//!   1 hands over to systemd, which runs the server as a service. See
//!   [`machine`]. `PYO_ENVD_HOSTNAME` names the machine then.
//!
//! A template's image may have an executable [`START`]. PID 1 runs it once,
//! after the server starts, in a session of its own: the template's own
//! background programs (Pyo's `desktop` starts its listener this way).
//! Templates don't run an image's CMD. On Firecracker the template is
//! snapshotted after boot, so what it started is already running in every
//! sandbox restored from it.

mod init;
mod listen;
mod machine;
mod net;
mod server;

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// What a template runs at boot, when its image has it.
pub const START: &str = "/etc/pyo/start";

fn main() {
    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        Some("--version") => println!("pyo-envd {VERSION}"),
        Some("serve") => listen::serve(listen::mode_from_env()),
        _ if std::process::id() == 1 => pid1(listen::mode_from_env()),
        _ => listen::serve(listen::mode_from_env()),
    }
}

/// PID 1: set up the machine, run the server, reap everything.
fn pid1(mode: listen::Mode) -> ! {
    if mode.sets_up_machine() {
        init::setup();
        if machine::wanted() {
            // Returns only when systemd can't take over.
            machine::hand_over();
        }
    }
    let mut server = spawn_server();
    run_start();
    loop {
        let mut status = 0;
        // SAFETY: plain waitpid on any child.
        let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
        if pid < 0 {
            std::thread::sleep(Duration::from_millis(200));
            if server.is_none() {
                server = spawn_server();
            }
            continue;
        }
        if Some(pid as u32) == server.as_ref().map(|c| c.id()) {
            eprintln!("pyo-envd: the server exited ({status}), starting it again");
            // The child was reaped above, so forget it without waiting.
            std::mem::forget(server.take());
            std::thread::sleep(Duration::from_millis(100));
            server = spawn_server();
        }
    }
}

/// Runs the template's [`START`], when there is one. PID 1 reaps it and
/// what it leaves behind.
fn run_start() {
    let Ok(meta) = std::fs::metadata(START) else {
        return;
    };
    use std::os::unix::fs::PermissionsExt;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        eprintln!("pyo-envd: {START} isn't an executable file, so it doesn't run");
        return;
    }
    let mut cmd = Command::new(START);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    if let Err(e) = cmd.spawn() {
        eprintln!("pyo-envd: can't run {START}: {e}");
    }
}

fn spawn_server() -> Option<std::process::Child> {
    match Command::new("/proc/self/exe").arg("serve").spawn() {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("pyo-envd: can't start the server: {e}");
            None
        }
    }
}
