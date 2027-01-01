//! Everything pyo-server touches outside itself, behind small traits: the
//! files (under a root directory), the tools it runs, downloads, the clock,
//! the signature check and the hand-over to a new binary. The real ones
//! are below. Tests bring their own (testkit.rs), so they need no root,
//! network or systemd.
//!
//! `Problem`, `write_atomic`, `read_limited` and the hand-over are the
//! verifier's (pyo-verify), used as they are.

use std::{
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};

pub use pyo_verify::sys::{Exec, Handover, Problem, read_limited, write_atomic};

use crate::{
    release::{Build, Signed},
    ui::Ui,
};

/// Where a run is written down, for whoever looks into a failure later.
pub const LOG: &str = "/var/log/pyo-server.log";
/// Shared with connect.sh, the host timers and the verifier (its run.rs
/// `LOCK`): two setups never change a machine at once.
pub const LOCK: &str = "/run/pyo-connect.lock";
/// The largest answer kept in memory. Larger downloads go to a file.
const MAX_ANSWER: usize = 4 * 1024 * 1024;

/// What a tool answered.
pub struct Out {
    pub ok: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Out {
    /// What it printed, without the space around it.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_owned()
    }

    /// Everything it said, its errors last.
    pub fn all(&self) -> String {
        let mut all = String::from_utf8_lossy(&self.stdout).into_owned();
        all.push_str(&String::from_utf8_lossy(&self.stderr));
        all
    }
}

/// Runs a tool with these arguments, never through a shell, with nothing
/// on its standard input.
pub trait Runner {
    fn run(&self, argv: &[&str], env: &[(&str, &str)]) -> io::Result<Out>;
    /// Whether the machine has the tool (`command -v`).
    fn has(&self, tool: &str) -> bool;
}

/// One download.
pub struct Get<'a> {
    pub url: &'a str,
    /// A token for the `Authorization` header. It reaches curl on its
    /// standard input, never in its arguments.
    pub bearer: Option<&'a str>,
    pub accept: Option<&'a str>,
    /// Plain HTTP is fine too (a mirror). Otherwise HTTPS only, redirects
    /// included.
    pub http: bool,
    /// curl's `--resolve`: `<name>:<port>:<address>`.
    pub resolve: Option<&'a str>,
    /// curl's `--connect-to`: `<host>:<port>:<host>:<port>`.
    pub connect_to: Option<&'a str>,
    /// The longest it may take. 0: no limit.
    pub seconds: u32,
    pub retries: u32,
}

impl<'a> Get<'a> {
    pub fn new(url: &'a str) -> Get<'a> {
        Get {
            url,
            bearer: None,
            accept: None,
            http: false,
            resolve: None,
            connect_to: None,
            seconds: 0,
            retries: 3,
        }
    }
}

/// A GET that follows redirects, as the setup scripts' `curl -fsSL`. Into
/// `to` when given (nothing comes back then), else into memory.
pub trait Transport {
    fn get(&self, get: &Get, to: Option<&Path>) -> Result<Vec<u8>, String>;
}

pub trait Clock {
    /// Seconds since 1970.
    fn now(&self) -> i64;
    fn sleep(&self, time: Duration);
}

/// The log: each step, and all of every tool's output. Never a secret.
pub struct Log(Mutex<Sink>);

enum Sink {
    None,
    File(std::fs::File),
    #[cfg(test)]
    Memory(String),
}

impl Log {
    /// Appends to `path`, readable by root only. A log that can't be
    /// opened stops nothing.
    pub fn open(path: &Path) -> Log {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path);
        Log(Mutex::new(match file {
            Ok(f) => {
                let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
                Sink::File(f)
            }
            Err(_) => Sink::None,
        }))
    }

    pub fn none() -> Log {
        Log(Mutex::new(Sink::None))
    }

    #[cfg(test)]
    pub fn memory() -> Log {
        Log(Mutex::new(Sink::Memory(String::new())))
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        match &*self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            Sink::Memory(text) => text.clone(),
            _ => String::new(),
        }
    }

    pub fn line(&self, text: &str) {
        match &mut *self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            Sink::None => {}
            Sink::File(f) => {
                let _ = writeln!(f, "{text}");
            }
            #[cfg(test)]
            Sink::Memory(all) => {
                all.push_str(text);
                all.push('\n');
            }
        }
    }
}

pub struct Ctx<'a> {
    /// `/` on a server. Tests use a temporary directory.
    pub root: PathBuf,
    pub runner: &'a dyn Runner,
    pub http: &'a dyn Transport,
    pub clock: &'a dyn Clock,
    pub signed: &'a dyn Signed,
    pub handover: &'a dyn Handover,
    pub ui: &'a Ui,
    pub log: &'a Log,
    /// `x86_64` or `aarch64`.
    pub arch: &'a str,
    /// What this binary was built as: a release, or a development build.
    pub build: Build,
    /// Where this binary is. Its replacement is written next to it.
    pub exe: PathBuf,
    /// Where releases keep their files: GitHub's, or a mirror laid out
    /// the same way (`PYO_RELEASES`).
    pub releases: String,
    /// Whether this runs as root.
    pub root_user: bool,
}

impl Ctx<'_> {
    /// An absolute path, under the root.
    pub fn path(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }

    /// The same, as a tool's argument.
    pub fn at(&self, absolute: &str) -> String {
        self.path(absolute).to_string_lossy().into_owned()
    }

    pub fn has(&self, tool: &str) -> bool {
        self.runner.has(tool)
    }

    /// Runs a tool. The log gets what ran and all it said.
    pub fn run(&self, argv: &[&str]) -> Out {
        self.run_env(argv, &[])
    }

    pub fn run_env(&self, argv: &[&str], env: &[(&str, &str)]) -> Out {
        self.log.line(&format!("$ {}", argv.join(" ")));
        let out = self.runner.run(argv, env).unwrap_or_else(|e| Out {
            ok: false,
            stdout: Vec::new(),
            stderr: format!("{} did not start: {e}\n", argv.first().unwrap_or(&"")).into_bytes(),
        });
        let said = out.all();
        if !said.trim().is_empty() {
            self.log.line(said.trim_end());
        }
        if !out.ok {
            self.log.line("(failed)");
        }
        out
    }

    /// Runs a tool whose output holds a secret (a Secret read back): the
    /// log gets what ran, never what it said.
    pub fn run_secret(&self, argv: &[&str]) -> Out {
        self.log.line(&format!("$ {}", argv.join(" ")));
        let out = self.runner.run(argv, &[]).unwrap_or_else(|e| Out {
            ok: false,
            stdout: Vec::new(),
            stderr: format!("{} did not start: {e}\n", argv.first().unwrap_or(&"")).into_bytes(),
        });
        self.log.line(if out.ok { "(its output holds a secret: not kept)" } else { "(failed)" });
        out
    }

    /// A download. The log gets its address, without its query (which
    /// may hold a token), and why it failed.
    pub fn get(&self, get: &Get, to: Option<&Path>) -> Result<Vec<u8>, String> {
        let shown = get.url.split('?').next().unwrap_or("");
        self.log.line(&format!("GET {shown}"));
        self.http.get(get, to).inspect_err(|why| {
            self.log.line(&format!("(failed) {}", why.trim()));
        })
    }

    /// Whether a file is there, with something in it (`[ -s ]`).
    pub fn filled(&self, absolute: &str) -> bool {
        std::fs::metadata(self.path(absolute)).is_ok_and(|m| m.is_file() && m.len() > 0)
    }

    /// A small text file, when it is there and reads.
    pub fn read(&self, absolute: &str) -> Option<String> {
        read_limited(&self.path(absolute), MAX_ANSWER)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
    }

    /// Writes a file whole: the old one or the new one, never half.
    pub fn write(&self, absolute: &str, bytes: &[u8], mode: u32) -> Result<(), Problem> {
        write_atomic(&self.path(absolute), bytes, mode).map_err(|e| cannot_write(absolute, &e))
    }
}

/// A file that couldn't be written or put in place.
pub fn cannot_write(what: &str, e: &io::Error) -> Problem {
    Problem::with(
        format!(
            "Couldn't write {what}. Check that this machine's disk has space, then run the same command again."
        ),
        e.to_string(),
    )
}

/// Whether a file is a program (`[ -x ]`).
pub fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub struct RealRunner;

impl Runner for RealRunner {
    fn run(&self, argv: &[&str], env: &[(&str, &str)]) -> io::Result<Out> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::other("no program"))?;
        let out = Command::new(program)
            .args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .output()?;
        Ok(Out {
            ok: out.status.success(),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    fn has(&self, tool: &str) -> bool {
        std::env::var_os("PATH")
            .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| executable(&dir.join(tool))))
    }
}

/// Downloads through the machine's curl, like the setup scripts: its
/// certificate store and proxy settings keep working.
pub struct Curl;

/// A value for curl's config, in quotes. None for one that can't be
/// written there.
fn quoted(value: &str) -> Option<String> {
    if value.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// curl's config for one download: what must not show in its arguments.
fn curl_config(get: &Get, to: Option<&Path>) -> Option<String> {
    let mut config = format!("url = {}\n", quoted(get.url)?);
    if let Some(token) = get.bearer {
        config.push_str(&format!(
            "header = {}\n",
            quoted(&format!("Authorization: Bearer {token}"))?
        ));
    }
    if let Some(accept) = get.accept {
        config.push_str(&format!(
            "header = {}\n",
            quoted(&format!("Accept: {accept}"))?
        ));
    }
    let output = match to {
        Some(path) => quoted(&path.to_string_lossy())?,
        None => "\"-\"".to_owned(),
    };
    config.push_str(&format!("output = {output}\n"));
    Some(config)
}

impl Transport for Curl {
    fn get(&self, get: &Get, to: Option<&Path>) -> Result<Vec<u8>, String> {
        let config = curl_config(get, to).ok_or("the address can't be asked")?;
        let retries = get.retries.to_string();
        let seconds = get.seconds.to_string();
        let agent = format!("pyo-server/{}", env!("CARGO_PKG_VERSION"));
        // -q first: no curlrc. The address and its headers come on
        // standard input.
        let mut args = vec!["-q", "--fail", "--silent", "--show-error", "--location"];
        if get.http {
            args.extend(["--proto", "=https,http"]);
        } else {
            args.extend(["--proto", "=https", "--proto-redir", "=https"]);
        }
        args.extend(["--retry", retries.as_str(), "--user-agent", agent.as_str()]);
        if get.seconds > 0 {
            args.extend(["--max-time", seconds.as_str()]);
        }
        if let Some(resolve) = get.resolve {
            args.extend(["--resolve", resolve]);
        }
        if let Some(to) = get.connect_to {
            args.extend(["--connect-to", to]);
        }
        args.extend(["--config", "-"]);
        let mut child = Command::new("curl")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("curl did not start: {e}"))?;
        if let Some(mut pipe) = child.stdin.take() {
            // A curl that stops reading early has failed, which its exit
            // status says.
            let _ = pipe.write_all(config.as_bytes());
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!(
                "curl: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        if out.stdout.len() > MAX_ANSWER {
            return Err("the answer is larger than expected".into());
        }
        Ok(out.stdout)
    }
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64)
    }

    fn sleep(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// Holds [`LOCK`] until dropped. A second setup waits for the first, and
/// says so.
pub fn lock(ctx: &Ctx) -> Option<std::fs::File> {
    let path = ctx.path(LOCK);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .ok()?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            ctx.ui
                .line("Waiting for another Pyo setup on this server to finish.");
            file.lock().ok()?;
        }
        Err(std::fs::TryLockError::Error(_)) => return None,
    }
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_run_without_a_shell_and_with_their_environment() {
        let out = RealRunner
            .run(&["printf", "%s", "$(id); `id` && x"], &[])
            .unwrap();
        assert!(out.ok);
        assert_eq!(out.stdout, b"$(id); `id` && x");
        let out = RealRunner
            .run(&["sh", "-c", "echo \"$PYO_TEST_VALUE\"; echo oops >&2; exit 3"], &[("PYO_TEST_VALUE", "set")])
            .unwrap();
        assert!(!out.ok);
        assert_eq!(out.text(), "set");
        assert_eq!(out.all(), "set\noops\n");
        assert!(RealRunner.run(&["/nonexistent/program"], &[]).is_err());
        assert!(RealRunner.has("sh"));
        assert!(!RealRunner.has("pyo-no-such-tool"));
    }

    #[test]
    fn a_download_s_secrets_go_on_curl_s_standard_input() {
        let mut get = Get::new("https://ghcr.io/v2/upsetdev/pyo-dev/release/manifests/abc");
        get.bearer = Some("anon-token");
        get.accept = Some("application/vnd.oci.image.manifest.v1+json");
        let config = curl_config(&get, Some(Path::new("/var/lib/pyo-server/work/m.json"))).unwrap();
        assert_eq!(
            config,
            "url = \"https://ghcr.io/v2/upsetdev/pyo-dev/release/manifests/abc\"\n\
             header = \"Authorization: Bearer anon-token\"\n\
             header = \"Accept: application/vnd.oci.image.manifest.v1+json\"\n\
             output = \"/var/lib/pyo-server/work/m.json\"\n"
        );
        assert!(curl_config(&Get::new("https://pyo.example/a\"b\\c"), None).unwrap().starts_with("url = \"https://pyo.example/a\\\"b\\\\c\"\noutput = \"-\"\n"));
        // Nothing that would start a new line of the config.
        assert!(curl_config(&Get::new("https://pyo.example/\noutput = /etc/passwd"), None).is_none());
    }
}
