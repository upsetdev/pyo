//! The command line: what each command takes, and what it runs.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use pyo_proto::setup::{self, Kind};
use pyo_verify::version::Version;

use crate::{
    cmd::{
        boot, cluster_uninstall, connect, install, join, pyo_uninstall, sandbox, status, tailnet, token,
        uninstall, update,
    },
    release::{self, Build},
    state::State,
    sys::{self, Ctx, LOG, Problem},
};

#[derive(Parser, Debug)]
#[command(
    name = "pyo-server",
    about = "Sets this machine up as one of Pyo's servers. Pyo shows the command to run.",
    disable_help_subcommand = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Make this machine a sandbox server, or update its daemon
    Sandbox(Box<SandboxArgs>),
    /// Join this machine to a cluster, or bring a joined server up to date
    Join(Box<JoinArgs>),
    /// Make this machine a cluster's first server, or refresh it
    Connect(Box<ConnectArgs>),
    /// Put this cluster's server on a tailnet, and k3s with it
    Tailnet(Box<TailnetArgs>),
    /// Install Pyo on this machine, or update it
    Install {
        /// This release instead of the latest
        #[arg(long, value_name = "X", env = "PYO_VERSION")]
        version: Option<String>,
        /// Don't ask before an update with notices
        #[arg(long, short = 'y')]
        yes: bool,
        /// install.sh --uninstall and its flags: pyo-server uninstall.
        #[arg(long, hide = true)]
        uninstall: bool,
        #[arg(long, hide = true)]
        purge: bool,
        #[arg(long, hide = true)]
        keep_k3s: bool,
        #[arg(long, hide = true)]
        remove_k3s: bool,
        #[arg(long, hide = true)]
        dry_run: bool,
    },
    /// Bring pyo-server to the release Pyo runs, then refresh this machine
    Update {
        /// This release instead of the one Pyo runs
        #[arg(long, value_name = "X")]
        version: Option<String>,
    },
    /// What this machine is, what runs, and how the last run went
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Take Pyo off this machine, or off this cluster. k3s and Tailscale stay
    Uninstall(UninstallArgs),
    /// Read a token
    Token {
        #[command(subcommand)]
        cmd: TokenCmd,
    },
    /// Print this pyo-server's version
    #[command(long_flag = "version", short_flag = 'V')]
    Version,
    /// A server Pyo made at Hetzner, on its first boot (boot.sh runs it)
    #[command(hide = true)]
    Boot {
        pyo: String,
        server: String,
        cluster: String,
        role: String,
        name: String,
        #[arg(long, hide = true, env = "PYO_VERSION")]
        version: Option<String>,
        #[arg(long, hide = true)]
        dev_commit: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum TokenCmd {
    /// Print what a token carries, its secrets hidden
    Show { token: String },
}

#[derive(Args, Debug, Default)]
pub struct SandboxArgs {
    /// The token in Pyo's command, or - to paste it
    pub token: Option<String>,
    /// Read the token from this file
    #[arg(long, value_name = "FILE")]
    pub token_file: Option<PathBuf>,
    /// Serve sandbox ports at <port>-<sandbox>.DOMAIN on ports 80 and 443
    #[arg(long, value_name = "DOMAIN", env = "PYO_SANDBOX_EDGE_DOMAIN")]
    pub edge_domain: Option<String>,
    /// The certificate for *.DOMAIN (PEM, full chain)
    #[arg(long, value_name = "FILE")]
    pub edge_cert: Option<String>,
    /// Its private key
    #[arg(long, value_name = "FILE")]
    pub edge_key: Option<String>,
    /// The sandbox files from a file or URL instead of the release
    #[arg(long, value_name = "FILE|URL", env = "PYO_SANDBOX_BUNDLE")]
    pub bundle: Option<String>,
    /// The SHA-256 to check --bundle against
    #[arg(long, value_name = "SUM", env = "PYO_SANDBOX_BUNDLE_SHA256")]
    pub bundle_sha256: Option<String>,
    /// gVisor's files from a file or URL instead of the release
    #[arg(long, value_name = "FILE|URL", env = "PYO_SANDBOX_GVISOR_BUNDLE")]
    pub gvisor_bundle: Option<String>,
    /// Use the files unchecked, for files you built yourself
    #[arg(long)]
    pub dev: bool,
    // sandbox.sh's flags, for the script that will run pyo-server in its
    // place. They fill what a token fills.
    #[arg(long, hide = true)]
    pub pyo_url: Option<String>,
    #[arg(long, hide = true)]
    pub command_key: Option<String>,
    #[arg(long, hide = true)]
    pub server: Option<String>,
    #[arg(long, hide = true)]
    pub name: Option<String>,
    #[arg(long, hide = true)]
    pub code: Option<String>,
    #[arg(long, hide = true)]
    pub tailscale_key: Option<String>,
    #[arg(long, hide = true)]
    pub no_tailscale: bool,
    #[arg(long, hide = true, env = "PYO_VERSION")]
    pub version: Option<String>,
    #[arg(long, hide = true)]
    pub dev_commit: Option<String>,
    #[arg(long, hide = true)]
    pub pyo: Option<Option<String>>,
    #[arg(long, hide = true)]
    pub uninstall: bool,
}

#[derive(Args, Debug, Default)]
pub struct JoinArgs {
    /// The token in Pyo's command, or - to paste it
    pub token: Option<String>,
    /// Read the token from this file
    #[arg(long, value_name = "FILE")]
    pub token_file: Option<PathBuf>,
    // join.sh's flags, for the script that will run pyo-server in its
    // place. They fill what a token fills.
    #[arg(long, hide = true)]
    pub server: Option<String>,
    #[arg(long = "token", id = "k3s_token", hide = true)]
    pub k3s_token: Option<String>,
    #[arg(long, hide = true)]
    pub name: Option<String>,
    #[arg(long = "k3s", hide = true)]
    pub k3s_version: Option<String>,
    #[arg(long, hide = true)]
    pub tailscale_key: Option<String>,
    #[arg(long, hide = true)]
    pub builder: bool,
    #[arg(long, hide = true)]
    pub registry: Option<String>,
    #[arg(long, hide = true)]
    pub registry_token: Option<String>,
    #[arg(long, hide = true, env = "PYO_VERSION")]
    pub version: Option<String>,
    #[arg(long, hide = true)]
    pub dev_commit: Option<String>,
}

#[derive(Args, Debug, Default)]
pub struct ConnectArgs {
    /// The token in Pyo's command, or - to paste it
    pub token: Option<String>,
    /// Read the token from this file
    #[arg(long, value_name = "FILE")]
    pub token_file: Option<PathBuf>,
    /// Set up automatic updates on this server
    #[arg(long, conflicts_with = "no_auto_update")]
    pub auto_update: bool,
    /// Turn automatic updates off on this server
    #[arg(long)]
    pub no_auto_update: bool,
    // connect.sh's flags, for the script that will run pyo-server in its
    // place. They fill what a token fills.
    #[arg(long, hide = true)]
    pub api: Option<String>,
    #[arg(long = "token", id = "connect_token", hide = true)]
    pub connect_token: Option<String>,
    #[arg(long, hide = true)]
    pub install_url: Option<String>,
    #[arg(long, hide = true)]
    pub tailscale_key: Option<String>,
    #[arg(long, hide = true)]
    pub registry: Option<String>,
    #[arg(long, hide = true)]
    pub registry_token: Option<String>,
    #[arg(long, hide = true)]
    pub local_registry: bool,
    #[arg(long, hide = true, env = "PYO_VERSION")]
    pub version: Option<String>,
    #[arg(long, hide = true)]
    pub dev_commit: Option<String>,
    /// connect.sh --uninstall and its flags: pyo-server uninstall.
    #[arg(long, hide = true)]
    pub uninstall: bool,
    #[arg(long, hide = true)]
    pub keep_data: bool,
    #[arg(long, short = 'y', hide = true)]
    pub yes: bool,
    #[arg(long, hide = true)]
    pub dry_run: bool,
    #[arg(long, hide = true)]
    pub with_pyo: bool,
}

#[derive(Args, Debug, Default, Clone)]
pub struct UninstallArgs {
    /// Keep project data: their namespaces, and the volumes of what goes
    #[arg(long)]
    pub keep_data: bool,
    /// Don't ask
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Only say what would go
    #[arg(long)]
    pub dry_run: bool,
    /// Pyo itself goes too (install.sh --uninstall)
    #[arg(long, hide = true)]
    pub with_pyo: bool,
    /// On the machine Pyo runs on: delete the volumes' data too
    #[arg(long)]
    pub purge: bool,
    /// On the machine Pyo runs on: keep k3s
    #[arg(long, conflicts_with = "remove_k3s")]
    pub keep_k3s: bool,
    /// On the machine Pyo runs on: remove a k3s Pyo installed even when other things run in it
    #[arg(long)]
    pub remove_k3s: bool,
}

#[derive(Args, Debug, Default)]
pub struct TailnetArgs {
    /// The token in Pyo's command, or - to paste it
    pub token: Option<String>,
    /// Read the token from this file
    #[arg(long, value_name = "FILE")]
    pub token_file: Option<PathBuf>,
    // connect.sh --tailnet-only's flags, for the script that will run
    // pyo-server in its place.
    #[arg(long, hide = true)]
    pub tailscale_key: Option<String>,
    #[arg(long, hide = true)]
    pub tailnet: Option<String>,
    #[arg(long, hide = true, env = "PYO_VERSION")]
    pub version: Option<String>,
    #[arg(long, hide = true)]
    pub dev_commit: Option<String>,
}

/// What the environment says.
#[derive(Debug, Default, Clone)]
pub struct Vars {
    /// `PYO_SERVER_TOKEN`: where the bootstrap puts the token.
    pub token: Option<String>,
    /// `TS_AUTHKEY`, as sandbox.sh took it.
    pub ts_authkey: Option<String>,
    /// `PYO_SANDBOX_DEV`.
    pub sandbox_dev: bool,
    /// `KUBECONFIG` is set: an uninstall uses kubectl and that cluster.
    pub kubeconfig: bool,
}

impl Vars {
    pub fn from_env() -> Vars {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        Vars {
            token: var("PYO_SERVER_TOKEN"),
            ts_authkey: var("TS_AUTHKEY"),
            sandbox_dev: var("PYO_SANDBOX_DEV").is_some(),
            kubeconfig: var("KUBECONFIG").is_some(),
        }
    }
}

fn some(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// The token: the argument, `-` to paste it, `--token-file`, or
/// `PYO_SERVER_TOKEN`.
fn token_text(
    token: Option<&str>,
    token_file: Option<&std::path::Path>,
    vars: &Vars,
    paste: &dyn Fn() -> Option<String>,
) -> Result<Option<String>, Problem> {
    match token {
        Some("-") => paste()
            .map(Some)
            .ok_or_else(|| Problem::new("No token was pasted. Run the command again and paste it.")),
        Some(t) => Ok(Some(t.to_owned())),
        None => match token_file {
            Some(f) => std::fs::read_to_string(f)
                .map(|t| Some(t.trim().to_owned()))
                .map_err(|e| {
                    Problem::with(
                        format!("Couldn't read {}. Check the file and run the command again.", f.display()),
                        e.to_string(),
                    )
                }),
            None => Ok(vars.token.clone()),
        },
    }
}

/// `--version X` names this binary's own release.
fn same_release(v: &str, build: &Build) -> Result<(), Problem> {
    let v = v.trim_start_matches('v');
    let Some(asked) = Version::parse(v) else {
        return Err(Problem::new(format!("\"{v}\" isn't a release version, like 0.4.0.")));
    };
    if *build != Build::Release(asked) {
        return Err(Problem::new(format!(
            "This is pyo-server {}, and the command is for Pyo {asked}. Copy the command from Pyo again.",
            build.version()
        )));
    }
    Ok(())
}

/// `--version X` or `--dev-commit C`, which the bootstrap passes on,
/// name this binary's own build.
fn same_build(version: Option<String>, commit: Option<String>, build: &Build) -> Result<(), Problem> {
    let (version, commit) = (some(version), some(commit));
    if version.is_some() && commit.is_some() {
        return Err(Problem::new(
            "Give --version or --dev-commit, not both. Copy the full command from Pyo.",
        ));
    }
    if let Some(v) = version {
        same_release(&v, build)?;
    }
    if let Some(c) = commit {
        if release::dev_commit(Some(&c)).is_none() {
            return Err(Problem::new(
                "--dev-commit takes a full commit hash: 40 hex digits. Copy the full command from Pyo.",
            ));
        }
        if !matches!(build, Build::Dev { commit, .. } if *commit == c) {
            return Err(Problem::new(format!(
                "This pyo-server isn't the development build {}. Copy the command from Pyo again.",
                &c[..12]
            )));
        }
    }
    Ok(())
}

/// What `pyo-server join` is asked, from a token or join.sh's flags.
pub fn join_ask(
    a: JoinArgs,
    vars: &Vars,
    build: &Build,
    paste: &dyn Fn() -> Option<String>,
) -> Result<join::Ask, Problem> {
    same_build(a.version.clone(), a.dev_commit.clone(), build)?;
    let flags = a.server.is_some()
        || a.k3s_token.is_some()
        || a.name.is_some()
        || a.k3s_version.is_some()
        || a.tailscale_key.is_some()
        || a.builder
        || a.registry.is_some()
        || a.registry_token.is_some();
    let text = token_text(a.token.as_deref(), a.token_file.as_deref(), vars, paste)?;
    let join = match text {
        Some(_) if flags => {
            return Err(Problem::new(
                "Give the token or join.sh's flags, not both. Copy the command from Pyo again.",
            ));
        }
        Some(t) => setup::decode::<setup::Join>(Kind::Join, &t)
            .map_err(|r| token::refused(r, Kind::Join))?,
        None if flags => setup::Join {
            server: some(a.server).unwrap_or_default(),
            k3s_token: some(a.k3s_token).unwrap_or_default(),
            name: some(a.name).unwrap_or_default(),
            k3s_version: some(a.k3s_version).unwrap_or_default(),
            builder: a.builder,
            tailscale_key: some(a.tailscale_key).or_else(|| vars.ts_authkey.clone()),
            registry: match (some(a.registry), some(a.registry_token)) {
                (Some(host), Some(token)) => Some(setup::Registry { host, token }),
                _ => None,
            },
            expires_at: 0,
        },
        None => setup::Join::default(),
    };
    Ok(join::Ask { join })
}

/// What `pyo-server connect` is asked, from a token or connect.sh's flags.
pub fn connect_ask(
    a: ConnectArgs,
    vars: &Vars,
    build: &Build,
    paste: &dyn Fn() -> Option<String>,
) -> Result<connect::Ask, Problem> {
    same_build(a.version.clone(), a.dev_commit.clone(), build)?;
    let auto_update = match (a.auto_update, a.no_auto_update) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    };
    let flags = a.api.is_some()
        || a.connect_token.is_some()
        || a.install_url.is_some()
        || a.tailscale_key.is_some()
        || a.registry.is_some()
        || a.registry_token.is_some()
        || a.local_registry;
    let text = token_text(a.token.as_deref(), a.token_file.as_deref(), vars, paste)?;
    let connect = match text {
        Some(_) if flags => {
            return Err(Problem::new(
                "Give the token or connect.sh's flags, not both. Copy the command from Pyo again.",
            ));
        }
        Some(t) => setup::decode::<setup::Connect>(Kind::Connect, &t)
            .map_err(|r| token::refused(r, Kind::Connect))?,
        None if flags => {
            let registry = match (some(a.registry), some(a.registry_token)) {
                (Some(host), Some(token)) => Some(setup::Registry { host, token }),
                (Some(_), None) => {
                    return Err(Problem::new(
                        "--registry needs --registry-token: copy the full command from Pyo.",
                    ));
                }
                _ => None,
            };
            setup::Connect {
                api: some(a.api).unwrap_or_default(),
                connect_token: some(a.connect_token).unwrap_or_default(),
                install_url: some(a.install_url),
                tailscale_key: some(a.tailscale_key).or_else(|| vars.ts_authkey.clone()),
                registry,
                local_registry: a.local_registry,
                expires_at: 0,
            }
        }
        None => setup::Connect {
            tailscale_key: vars.ts_authkey.clone(),
            ..setup::Connect::default()
        },
    };
    Ok(connect::Ask { connect, auto_update })
}

/// What `pyo-server sandbox` is asked, from a token or sandbox.sh's flags.
pub fn sandbox_ask(
    a: SandboxArgs,
    vars: &Vars,
    build: &Build,
    paste: &dyn Fn() -> Option<String>,
) -> Result<sandbox::Ask, Problem> {
    if a.pyo.is_some() {
        return Err(sandbox::needs_update());
    }
    same_build(a.version.clone(), a.dev_commit.clone(), build)?;
    let flags = a.pyo_url.is_some()
        || a.command_key.is_some()
        || a.server.is_some()
        || a.name.is_some()
        || a.code.is_some()
        || a.tailscale_key.is_some()
        || a.no_tailscale;
    let text = token_text(a.token.as_deref(), a.token_file.as_deref(), vars, paste)?;
    let join = match text {
        Some(_) if flags => {
            return Err(Problem::new(
                "Give the token or sandbox.sh's flags, not both. Copy the command from Pyo again.",
            ));
        }
        Some(t) => setup::decode::<setup::Sandbox>(Kind::Sandbox, &t)
            .map_err(|r| token::refused(r, Kind::Sandbox))?,
        None if flags => setup::Sandbox {
            pyo_url: some(a.pyo_url).unwrap_or_default(),
            server_id: some(a.server).unwrap_or_default(),
            name: some(a.name).unwrap_or_default(),
            code: some(a.code).unwrap_or_default(),
            command_keys: some(a.command_key).unwrap_or_default(),
            tailscale_key: match some(a.tailscale_key) {
                Some(k) => Some(k),
                None if !a.no_tailscale => vars.ts_authkey.clone(),
                None => None,
            },
            relay: a.no_tailscale,
            edge_domain: None,
            expires_at: 0,
        },
        None => setup::Sandbox::default(),
    };
    Ok(sandbox::Ask {
        join,
        edge_domain: some(a.edge_domain),
        edge_cert: some(a.edge_cert),
        edge_key: some(a.edge_key),
        bundle: some(a.bundle),
        bundle_sha256: some(a.bundle_sha256),
        gvisor_bundle: some(a.gvisor_bundle),
        dev: a.dev || vars.sandbox_dev,
        flags,
    })
}

/// What `pyo-server tailnet` is asked, from a token or connect.sh
/// --tailnet-only's flags.
pub fn tailnet_ask(
    a: TailnetArgs,
    vars: &Vars,
    build: &Build,
    paste: &dyn Fn() -> Option<String>,
) -> Result<setup::Tailnet, Problem> {
    same_build(a.version.clone(), a.dev_commit.clone(), build)?;
    let flags = a.tailscale_key.is_some() || a.tailnet.is_some();
    match token_text(a.token.as_deref(), a.token_file.as_deref(), vars, paste)? {
        Some(_) if flags => Err(Problem::new(
            "Give the token or connect.sh's flags, not both. Copy the command from Pyo again.",
        )),
        Some(t) => setup::decode::<setup::Tailnet>(Kind::Tailnet, &t)
            .map_err(|r| token::refused(r, Kind::Tailnet)),
        None => Ok(setup::Tailnet {
            tailscale_key: some(a.tailscale_key).or_else(|| vars.ts_authkey.clone()).unwrap_or_default(),
            tailnet: some(a.tailnet),
            expires_at: 0,
        }),
    }
}

/// A command that changes the machine: as root, under the lock, written
/// in the log and the state file.
fn changing(ctx: &Ctx, command: &str, f: impl FnOnce(&Ctx) -> Result<(), Problem>) -> u8 {
    changing_code(ctx, command, true, |ctx| f(ctx).map(|()| 0))
}

/// The same, with the command's own exit code, and without the lock when
/// `lock` is false.
fn changing_code(
    ctx: &Ctx,
    command: &str,
    lock: bool,
    f: impl FnOnce(&Ctx) -> Result<u8, Problem>,
) -> u8 {
    if !ctx.root_user {
        ctx.ui.error("Run this as root (sudo).");
        return 1;
    }
    let _lock = if lock { sys::lock(ctx) } else { None };
    let at = ctx.clock.now();
    let release = ctx.build.describe().replace('\n', " ");
    ctx.log.line(&format!(
        "== {} pyo-server {release} {command}",
        pyo_verify::status::rfc3339(at)
    ));
    let before = State::load(ctx);
    if let (Some(step), Some(last)) = (before.failed_at(), before.0["lastRun"]["command"].as_str())
        && last == command
    {
        ctx.ui.line(&format!("Going on after \"{step}\"."));
    }
    let result = f(ctx);
    let step = ctx.ui.last_step();
    match result {
        Ok(code) => {
            ctx.log.line("Done.");
            if command != "uninstall" {
                let mut st = State::load(ctx);
                st.last_run(command, at, &step, code == 0);
                st.save(ctx);
            }
            code
        }
        Err(p) => {
            ctx.ui.error(&p.plain);
            ctx.log.line(&format!("Error: {}", p.plain));
            if let Some(detail) = &p.detail {
                ctx.log.line(detail);
            }
            ctx.ui.err_line(&format!("The full log is {LOG}."));
            let mut st = State::load(ctx);
            st.last_run(command, at, &step, false);
            st.save(ctx);
            1
        }
    }
}

/// Runs a command. Its exit code: 0 done, 1 failed.
pub fn run(cli: Cli, ctx: &Ctx, vars: &Vars, paste: &dyn Fn() -> Option<String>) -> u8 {
    match cli.cmd {
        Cmd::Version => {
            ctx.ui.line(&ctx.build.describe());
            0
        }
        Cmd::Token {
            cmd: TokenCmd::Show { token: t },
        } => match token::show(ctx, &t) {
            Ok(()) => 0,
            Err(p) => {
                ctx.ui.error(&p.plain);
                1
            }
        },
        Cmd::Status { json } => {
            status::run(ctx, json);
            0
        }
        Cmd::Uninstall(a) => remove(ctx, vars, a),
        Cmd::Connect(a) if a.uninstall => remove(
            ctx,
            vars,
            UninstallArgs {
                keep_data: a.keep_data,
                yes: a.yes,
                dry_run: a.dry_run,
                with_pyo: a.with_pyo,
                ..UninstallArgs::default()
            },
        ),
        Cmd::Sandbox(a) if a.uninstall => changing(ctx, "uninstall", |ctx| uninstall::run(ctx, false)),
        Cmd::Sandbox(a) => match sandbox_ask(*a, vars, &ctx.build, paste) {
            Ok(ask) => changing(ctx, "sandbox", |ctx| sandbox::run(ctx, ask)),
            Err(p) => {
                ctx.ui.error(&p.plain);
                1
            }
        },
        Cmd::Join(a) => match join_ask(*a, vars, &ctx.build, paste) {
            Ok(ask) => changing(ctx, "join", |ctx| join::run(ctx, ask)),
            Err(p) => {
                ctx.ui.error(&p.plain);
                1
            }
        },
        Cmd::Connect(a) => match connect_ask(*a, vars, &ctx.build, paste) {
            Ok(ask) => changing(ctx, "connect", |ctx| connect::run(ctx, ask)),
            Err(p) => {
                ctx.ui.error(&p.plain);
                1
            }
        },
        Cmd::Install { uninstall: true, yes, purge, keep_k3s, remove_k3s, dry_run, .. } => remove(
            ctx,
            vars,
            UninstallArgs { yes, purge, keep_k3s, remove_k3s, dry_run, ..UninstallArgs::default() },
        ),
        Cmd::Install { version, yes, .. } => {
            let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
            let ask = install::Ask {
                version: version.map(|v| v.trim_start_matches('v').to_owned()).filter(|v| !v.is_empty()),
                yes: yes || var("PYO_YES").is_some_and(|v| v != "0"),
                source: var("PYO_UPDATE_SOURCE").filter(|s| s.trim_end_matches('/') != "https://api.github.com/repos/upsetdev/pyo"),
                telemetry_off: var("PYO_TELEMETRY").is_some_and(|t| matches!(t.to_ascii_lowercase().as_str(), "off" | "false" | "0" | "no")),
            };
            changing(ctx, "install", |ctx| install::run(ctx, ask, &ask_tty))
        }
        Cmd::Boot { pyo, server, cluster, role, name, version, dev_commit } => {
            if let Err(p) = same_build(version, dev_commit, &ctx.build) {
                ctx.ui.error(&p.plain);
                return 1;
            }
            changing(ctx, "boot", |ctx| boot::run(ctx, boot::Ask { pyo, server, cluster, role, name }))
        }
        Cmd::Tailnet(a) => match tailnet_ask(*a, vars, &ctx.build, paste) {
            // Exits 3 when k3s was put back, as connect.sh did.
            Ok(t) => changing_code(ctx, "tailnet", false, |ctx| {
                Ok(match tailnet::run(ctx, t)? {
                    tailnet::Moved::Done => 0,
                    tailnet::Moved::PutBack => 3,
                })
            }),
            Err(p) => {
                ctx.ui.error(&p.plain);
                1
            }
        },
        Cmd::Update { version } => changing(ctx, "update", |ctx| {
            match update::run(ctx, version.as_deref())? {
                // This machine's own refresh.
                update::Next::Refresh if connect::connected(ctx) => {
                    connect::run(ctx, connect::Ask::default())
                }
                update::Next::Refresh if join::joined(ctx) => join::run(ctx, join::Ask::default()),
                update::Next::Refresh => sandbox::run(ctx, sandbox::Ask::default()),
                update::Next::HandedOver => Ok(()),
            }
        }),
    }
}

/// `pyo-server uninstall`: what this machine is decides what goes.
fn remove(ctx: &Ctx, vars: &Vars, a: UninstallArgs) -> u8 {
    if sandbox::here(ctx) {
        if a.dry_run {
            return match uninstall::run(ctx, true) {
                Ok(()) => 0,
                Err(p) => {
                    ctx.ui.error(&p.plain);
                    1
                }
            };
        }
        return changing(ctx, "uninstall", |ctx| uninstall::run(ctx, false));
    }
    // The machine Pyo runs on.
    let pyo_here = ctx.path("/usr/local/lib/pyo").is_dir()
        || ctx.path(install::BOOTSTRAP_KEY).exists()
        || ctx.path(install::K3S_MARKER).exists()
        || install::installed(ctx);
    if pyo_here && !vars.kubeconfig {
        let ask = pyo_uninstall::Ask {
            purge: a.purge,
            keep_k3s: a.keep_k3s,
            remove_k3s: a.remove_k3s,
            dry_run: a.dry_run,
            yes: a.yes,
        };
        return changing(ctx, "uninstall", |ctx| {
            pyo_uninstall::run(ctx, ask, &|| ask_tty("Type yes to uninstall Pyo: "))
        });
    }
    if join::joined(ctx) && !vars.kubeconfig {
        ctx.ui.line("This server joined a cluster. Remove it in Pyo first, then run /usr/local/bin/k3s-agent-uninstall.sh here.");
        return 0;
    }
    if !vars.kubeconfig && !ctx.has("k3s") {
        ctx.ui.line("This machine isn't one of Pyo's servers. Nothing was changed.");
        return 0;
    }
    let k = match cluster_uninstall::which(ctx, vars.kubeconfig) {
        Ok(k) => k,
        Err(p) => {
            ctx.ui.error(&p.plain);
            return 1;
        }
    };
    let ask = cluster_uninstall::Ask {
        keep_data: a.keep_data,
        yes: a.yes,
        dry_run: a.dry_run,
        with_pyo: a.with_pyo,
    };
    match k {
        // On the server: as root, under the lock.
        crate::host::kube::Kube::K3s => {
            changing(ctx, "uninstall", |ctx| cluster_uninstall::run(ctx, k, ask, &confirm_tty))
        }
        // From elsewhere, with the person's own kubectl.
        crate::host::kube::Kube::Kubectl => match cluster_uninstall::run(ctx, k, ask, &confirm_tty) {
            Ok(()) => 0,
            Err(p) => {
                ctx.ui.error(&p.plain);
                1
            }
        },
    }
}

/// `prompt` on the terminal, and the line typed. None without one.
pub fn ask_tty(prompt: &str) -> Option<String> {
    use std::io::{BufRead, Write};
    let tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").ok()?;
    let mut w = &tty;
    let _ = write!(w, "{prompt}");
    let _ = w.flush();
    let mut line = String::new();
    std::io::BufReader::new(&tty).read_line(&mut line).ok()?;
    Some(line.trim().to_owned())
}

/// "Type yes to remove it: " on the terminal. None without one.
pub fn confirm_tty() -> Option<String> {
    use std::io::{BufRead, Write};
    let tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").ok()?;
    let mut w = &tty;
    let _ = write!(w, "Type yes to remove it: ");
    let _ = w.flush();
    let mut line = String::new();
    std::io::BufReader::new(&tty).read_line(&mut line).ok()?;
    Some(line.trim().to_owned())
}

/// One line from the terminal, not shown as it's typed.
pub fn paste_token() -> Option<String> {
    use std::{
        io::{BufRead, Write},
        os::fd::AsRawFd,
    };
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    let fd = tty.as_raw_fd();
    // SAFETY: a termios filled by tcgetattr on an open terminal, and set
    // back the same way.
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    let quiet = unsafe { libc::tcgetattr(fd, &mut old) } == 0;
    if quiet {
        let mut hidden = old;
        hidden.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &hidden) };
    }
    let mut w = &tty;
    let _ = write!(w, "Paste the command's token: ");
    let _ = w.flush();
    let mut line = String::new();
    let read = std::io::BufReader::new(&tty).read_line(&mut line);
    if quiet {
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &old) };
    }
    let _ = writeln!(w);
    read.ok()?;
    Some(line.trim().to_owned()).filter(|l| !l.is_empty())
}
