//! The `pyo-server` binary: the real machine around lib.rs.

use std::process::ExitCode;

use clap::Parser;
use pyo_server::{
    cli::{self, Cli, Vars},
    release::{Build, GITHUB_RELEASES, Sigstore},
    sys::{Ctx, Curl, Exec, LOG, Log, RealRunner, SystemClock},
    ui::Ui,
};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let changes = matches!(
        cli.cmd,
        cli::Cmd::Sandbox(_)
            | cli::Cmd::Join(_)
            | cli::Cmd::Connect(_)
            | cli::Cmd::Tailnet(_)
            | cli::Cmd::Boot { .. }
            | cli::Cmd::Install { .. }
            | cli::Cmd::Update { .. }
            | cli::Cmd::Uninstall(_)
    );
    // SAFETY: geteuid has no preconditions.
    let root_user = unsafe { libc::geteuid() } == 0;
    let ui = Ui::real(std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()));
    let log = if changes && root_user {
        Log::open(std::path::Path::new(LOG))
    } else {
        Log::none()
    };
    let releases = std::env::var("PYO_RELEASES")
        .ok()
        .map(|r| r.trim().trim_end_matches('/').to_owned())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| GITHUB_RELEASES.to_owned());
    let exe = std::env::current_exe().unwrap_or_else(|_| "/usr/local/bin/pyo-server".into());
    let ctx = Ctx {
        root: "/".into(),
        runner: &RealRunner,
        http: &Curl,
        clock: &SystemClock,
        signed: &Sigstore,
        handover: &Exec,
        ui: &ui,
        log: &log,
        arch: std::env::consts::ARCH,
        build: Build::own(),
        exe,
        releases,
        root_user,
    };
    ExitCode::from(cli::run(cli, &ctx, &Vars::from_env(), &cli::paste_token))
}
