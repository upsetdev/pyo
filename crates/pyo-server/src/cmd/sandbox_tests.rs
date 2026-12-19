//! What scripts/sandbox.test.sh checks of deploy/sandbox.sh, checked of
//! `pyo-server sandbox` on a fake machine. Each assertion names the bash
//! check it stands for. Where pyo-server does something else on purpose,
//! the comment says what and why (docs/pyo-server.md, "What building stage
//! 1 settled").

use std::{cell::RefCell, os::unix::fs::PermissionsExt, rc::Rc};

use clap::Parser;
use pyo_proto::setup::{self, Kind};
use sha2::{Digest, Sha256};

use super::*;
use crate::{
    cli::{Cli, Cmd, Vars, sandbox_ask},
    state,
    testkit::{Kit, out, said, v},
};

const CKEY: &str = "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk";
const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEALTH: &str = "https://sbx-1.tail1234.ts.net:7443/v1/health";
const RELEASE: &str = "https://github.com/upsetdev/pyo/releases/download/v0.53.0";

fn code() -> String {
    format!("{}7", "0".repeat(63))
}

fn sum_of(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// A .tar.gz of these files. A name ending in / is a directory.
fn tgz(files: &[(&str, &str)]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut b = tar::Builder::new(gz);
    for (name, body) in files {
        let mut h = tar::Header::new_gnu();
        if let Some(dir) = name.strip_suffix('/') {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_size(0);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, dir, &[][..]).unwrap();
        } else {
            h.set_size(body.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, name, body.as_bytes()).unwrap();
        }
    }
    b.into_inner().unwrap().finish().unwrap()
}

fn bundle_files() -> Vec<u8> {
    tgz(&FILES.map(|f| (f, f)))
}

fn gvisor_files() -> Vec<u8> {
    tgz(&[("runsc", "runsc"), ("gvisor-bin/", ""), ("gvisor-bin/gvisor_sentry", "sentry")])
}

/// A file outside the machine's root, as a person gives it.
fn file(k: &Kit, name: &str, bytes: &[u8]) -> String {
    let p = k.root().join(format!("given-{name}"));
    std::fs::write(&p, bytes).unwrap();
    p.to_string_lossy().into_owned()
}

fn release_json(sandbox: &str, gvisor: &str) -> String {
    format!(
        "{{\n  \"version\": \"0.53.0\",\n  \"sandbox\": {{\n    \"x86_64\": \"{sandbox}\",\n    \"aarch64\": \"{}\"\n  }},\n  \"sandboxGvisor\": {{\n    \"x86_64\": \"{gvisor}\",\n    \"aarch64\": \"{}\"\n  }}\n}}\n",
        "1".repeat(64),
        "4".repeat(64)
    )
}

/// The release on the web: its release.json, its bundle and its gVisor.
fn release_on_web(k: &Kit, sandbox: &[u8], gvisor: &[u8], listed: (&str, &str)) {
    k.web.page(&format!("{RELEASE}/release.json"), release_json(listed.0, listed.1));
    k.web.page(&format!("{RELEASE}/release.json.sigstore.json"), "{}");
    k.web.page(&format!("{RELEASE}/pyo-sandbox-linux-x86_64.tar.gz"), sandbox);
    k.web.page(&format!("{RELEASE}/pyo-sandbox-gvisor-linux-x86_64.tar.gz"), gvisor);
}

const TS_STATUS: &str = r#"{
  "Version": "1.90.0",
  "Self": {
    "HostName": "sbx-1",
    "DNSName": "sbx-1.tail1234.ts.net.",
    "Tags": ["tag:pyo"]
  },
  "CurrentTailnet": {"MagicDNSSuffix": "tail1234.ts.net"}
}"#;

const FIRECRACKER: &str = r#"{
  "runtime": "firecracker",
  "kvm": "native",
  "bootMs": 73,
  "arch": "x86_64",
  "cpus": 22,
  "checks": [{"name": "kvm", "ok": true, "detail": "runtime: none here"}]
}"#;

/// What the daemon's stand-in saw of its join.
#[derive(Default)]
struct Joined {
    args: String,
    mode: u32,
    file: String,
}

/// A machine that goes through a whole run: its tools, the daemon's
/// stand-in, a tailnet, and the daemon up once it starts.
fn machine(k: &Kit) -> Rc<RefCell<Joined>> {
    k.tools
        .give(&["curl", "systemctl", "mkfs.ext4", "debugfs", "tailscale"]);
    k.tools.says("id -u pyo-sandbox", true, "998\n");
    k.tools.says("id -g pyo-sandbox", true, "997\n");
    k.tools
        .says("/usr/local/bin/pyo-sandbox detect", true, FIRECRACKER);
    let joined = Rc::new(RefCell::new(Joined::default()));
    let (root, seen) = (k.root().to_owned(), joined.clone());
    k.tools.on("/usr/local/bin/pyo-sandbox join", move |argv| {
        let f = root.join("etc/pyo-sandbox/join.json");
        let mut s = seen.borrow_mut();
        s.args = argv[1..].join(" ");
        s.mode = std::fs::metadata(&f).map_or(0, |m| m.permissions().mode() & 0o777);
        s.file = std::fs::read_to_string(&f).unwrap_or_default();
        let relay = s.file.contains("\"relay\": true");
        std::fs::write(
            root.join("etc/pyo-sandbox/config.json"),
            format!(
                "{{\"serverId\": \"sbs_abc123\", \"outbound\": {{\"pyoUrl\": \"https://agent.pyo.example\"{}}}}}",
                if relay { ", \"relay\": true" } else { "" }
            ),
        )
        .unwrap();
        out(true, "Joined Pyo as sbs_abc123.\n")
    });
    k.tools.says("tailscale ip -4", true, "100.64.0.9\n");
    k.tools
        .says("tailscale status --json --peers=false", true, TS_STATUS);
    k.tools.says("tailscale lock status --json", false, "");
    k.tools
        .says("systemctl show -p MainPID --value pyo-sandbox", true, "4242\n");
    let root = k.root().to_owned();
    k.tools.on("systemctl restart pyo-sandbox", move |_| {
        std::fs::write(root.join("var/lib/pyo-sandbox/reported"), "4242\n").unwrap();
        out(true, "")
    });
    k.web.page(HEALTH, "ok");
    joined
}

fn ask(k: &Kit, relay: bool) -> Ask {
    let bundle = bundle_files();
    Ask {
        join: setup::Sandbox {
            pyo_url: "https://agent.pyo.example".into(),
            server_id: "sbs_abc123".into(),
            name: "sbx-1".into(),
            code: code(),
            command_keys: CKEY.into(),
            tailscale_key: (!relay).then(|| "tskey-auth-x".to_owned()),
            relay,
            edge_domain: None,
            expires_at: 0,
        },
        bundle: Some(file(k, "bundle.tar.gz", &bundle)),
        bundle_sha256: Some(sum_of(&bundle)),
        ..Ask::default()
    }
}

/// A whole run. Its error is said as main says it.
fn go(k: &Kit, a: Ask) -> Result<(), String> {
    run(&k.ctx(), a).map_err(|p| {
        k.ui.error(&p.plain);
        p.plain
    })
}

/// `pyo-server sandbox <words>`, as sandbox.sh's flags: what it's asked,
/// once checked.
fn flags(k: &Kit, words: &str) -> Result<Ask, String> {
    let mut argv = vec!["pyo-server", "sandbox"];
    argv.extend(words.split_whitespace());
    let cli = Cli::try_parse_from(argv).map_err(|e| e.to_string())?;
    let Cmd::Sandbox(a) = cli.cmd else {
        panic!("not sandbox")
    };
    let a = sandbox_ask(*a, &Vars::default(), &k.build, &|| None).map_err(|p| p.plain)?;
    check(&k.ctx(), a).map_err(|p| p.plain)
}

fn err(r: Result<Ask, String>) -> String {
    r.err().unwrap_or_else(|| "it parsed".into())
}

fn args() -> String {
    format!(
        "--pyo-url https://pyo.tail1234.ts.net --command-key {CKEY} --server sbs_abc123 --name sbx-1 --code {} --tailscale-key tskey-auth-x --version 0.53.0",
        code()
    )
}

fn cloud() -> String {
    format!(
        "--pyo-url https://agent.pyo.example --server sbs_abc123 --name sbx-1 --code {} --tailscale-key tskey-auth-x --command-key {CKEY},{CKEY} --version 0.53.0",
        code()
    )
}

fn json_ok(s: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(s).is_ok()
}

// ── Options ──

#[test]
fn options() {
    let k = Kit::new();
    let a = flags(&k, &args()).unwrap();
    assert_eq!((a.join.server_id.as_str(), a.join.name.as_str()), ("sbs_abc123", "sbx-1"), "the full command parses");
    let c = code();
    let e = err(flags(&k, &format!("--pyo-url https://p.example --command-key {CKEY} --server sbs_a --name n")));
    assert!(e.contains("Copy the full command from Pyo"), "a first join needs a code: {e}");
    let e = err(flags(&k, &format!("--pyo-url https://p.example --command-key {CKEY} --server sbs_a --name n --code abc;rm")));
    assert!(e.contains("join code is wrong"), "a code is hex only: {e}");
    let e = err(flags(&k, &format!("--pyo-url https://p.example --command-key {CKEY} --server sbs_a --name Bad_Name --code {c}")));
    assert!(e.contains("isn't a server name"), "names are DNS labels: {e}");
    // A command from before 0.52.0: the server needs its Update command.
    let e = err(flags(&k, &format!("--pyo pyo.tail1234.ts.net:5006 --server sbs_a --name n --code {c}")));
    assert!(e.ends_with("needs an update. Press Update on it in Pyo, then run the command it shows here."), "--pyo is refused with what to do: {e}");
    // A release or a bundle is needed: pyo-server's files are always its
    // own release's, so what's checked is that the command has all its
    // parts, and that a --version is this release.
    let e = err(flags(&k, &format!("--server sbs_a --code {c}")));
    assert!(e.contains("--pyo-url"), "a command without its parts is refused: {e}");
    let e = err(flags(&k, &format!("{} --version 0.4.0", cloud().replace(" --version 0.53.0", ""))));
    assert!(e.contains("the command is for Pyo 0.4.0"), "another release's command is refused: {e}");
    let e = Cli::try_parse_from(["pyo-server", "sandbox", "--not-an-option"]).unwrap_err();
    assert_eq!(e.exit_code(), 2, "an unknown option exits 2");
    let Cmd::Sandbox(a) = Cli::try_parse_from(["pyo-server", "sandbox", "--uninstall"]).unwrap().cmd else {
        panic!()
    };
    assert!(a.uninstall, "--uninstall needs nothing else");
    k.write(CONFIG, "{}");
    let a = flags(&k, "--version 0.53.0").unwrap();
    assert!(a.join.code.is_empty(), "a joined server updates without a code");
}

#[test]
fn uninstall_through_the_old_flag_needs_nothing_else() {
    let k = Kit::new();
    let cli = Cli::try_parse_from(["pyo-server", "sandbox", "--uninstall"]).unwrap();
    assert_eq!(crate::cli::run(cli, &k.ctx(), &Vars::default(), &|| None), 0);
    assert!(k.said().contains("no Pyo sandbox daemon"), "{}", k.said());
}

// ── Pyo's address and command key ──

#[test]
fn pyo_s_address_and_command_key() {
    let k = Kit::new();
    let a = flags(&k, &cloud()).unwrap();
    assert_eq!(
        (a.join.pyo_url.as_str(), a.join.server_id.as_str(), a.join.name.as_str(), a.join.command_keys.as_str()),
        ("https://agent.pyo.example", "sbs_abc123", "sbx-1", format!("{CKEY},{CKEY}").as_str()),
        "the hosted command parses"
    );
    let a = flags(&k, &format!("{} --edge-domain sbx.example.com", cloud())).unwrap();
    assert_eq!(a.edge_domain.as_deref(), Some("sbx.example.com"), "and takes an edge domain");
    assert!(err(flags(&k, &format!("{} --pyo x:1", cloud()))).contains("needs an update"), "--pyo isn't taken with --pyo-url either");
    let e = err(flags(&k, &format!("--pyo-url https://agent.pyo.example --server sbs_a --name n --code {}", code())));
    assert!(e.contains("it has --pyo-url, --command-key"), "--pyo-url needs the command key: {e}");
    let with = |url: &str, more: &str| flags(&k, &format!("{} --pyo-url {url} {more}", cloud().replace("--pyo-url https://agent.pyo.example ", "")));
    assert!(err(with("http://agent.pyo.example", "")).contains("isn't Pyo's HTTPS address"), "Pyo's address is HTTPS");
    assert!(with("http://127.0.0.1:8080", "--dev").is_ok(), "or HTTP with --dev");
    assert!(with("http://100.101.102.103:8000", "").is_ok(), "or HTTP to Pyo's tailnet IP (self-hosted)");
    assert!(err(with("http://100.200.1.2:8000", "")).contains("isn't Pyo's HTTPS address"), "but not to another 100.x address");
    assert!(err(with("http://100.64.0.1:8000/x", "")).contains("isn't Pyo's HTTPS address"), "nor with a path");
    let e = err(flags(&k, &cloud().replace(&format!("{CKEY},{CKEY}"), "abc;rm")));
    assert!(e.contains("command key is wrong"), "the command key is base64url: {e}");
    let e = err(flags(&k, &format!("--pyo-url https://agent.pyo.example --server sbs_a --name n --code {} --version 0.53.0", code())));
    assert!(e.contains("it has --pyo-url, --command-key"), "--pyo-url needs --command-key: {e}");
    assert_eq!(with("https://agent.pyo.example/", "").unwrap().join.pyo_url, "https://agent.pyo.example", "a trailing slash is dropped");
}

#[test]
fn a_token_and_the_old_flags_ask_the_same() {
    let k = Kit::new();
    let mut from_flags = flags(&k, &cloud().replace(&format!("{CKEY},{CKEY}"), CKEY)).unwrap();
    let t = setup::encode(Kind::Sandbox, &setup::Sandbox {
        pyo_url: "https://agent.pyo.example".into(),
        server_id: "sbs_abc123".into(),
        name: "sbx-1".into(),
        code: code(),
        command_keys: CKEY.into(),
        tailscale_key: Some("tskey-auth-x".into()),
        relay: false,
        edge_domain: None,
        expires_at: 0,
    });
    let from_token = flags(&k, &t).unwrap();
    from_flags.flags = false;
    assert_eq!(from_flags, from_token);
    // The same without Tailscale.
    let mut f = flags(&k, &format!("--pyo-url https://agent.pyo.example --server sbs_abc123 --name sbx-1 --code {} --no-tailscale --command-key {CKEY}", code())).unwrap();
    let t = setup::encode(Kind::Sandbox, &setup::Sandbox { tailscale_key: None, relay: true, ..from_token.join.clone() });
    f.flags = false;
    assert_eq!(f, flags(&k, &t).unwrap());
    // Not both.
    assert!(err(flags(&k, &format!("{t} --code {}", code()))).contains("not both"));
    // Its own refusals.
    assert!(err(flags(&k, &t[..t.len() - 3])).contains("cut off"));
    let join = setup::encode(Kind::Join, &serde_json::json!({}));
    assert_eq!(err(flags(&k, &join)), "This is a token for joining a cluster. Run it with pyo-server join.");
}

#[test]
fn the_token_comes_from_where_it_is_given() {
    let k = Kit::new();
    let t = setup::encode(Kind::Sandbox, &ask(&k, true).join);
    let parse = |words: &[&str], vars: &Vars, paste: &dyn Fn() -> Option<String>| {
        let mut argv = vec!["pyo-server", "sandbox"];
        argv.extend(words);
        let Cmd::Sandbox(a) = Cli::try_parse_from(argv).unwrap().cmd else { panic!() };
        sandbox_ask(*a, vars, &k.build, paste).map(|a| a.join.server_id).map_err(|p| p.plain)
    };
    let none = Vars::default();
    assert_eq!(parse(&[t.as_str()], &none, &|| None).unwrap(), "sbs_abc123");
    let pasted = t.clone();
    assert_eq!(parse(&["-"], &none, &move || Some(pasted.clone())).unwrap(), "sbs_abc123");
    assert!(parse(&["-"], &none, &|| None).unwrap_err().contains("No token was pasted"));
    let f = file(&k, "token", format!("{t}\n").as_bytes());
    assert_eq!(parse(&["--token-file", f.as_str()], &none, &|| None).unwrap(), "sbs_abc123");
    let env = Vars { token: Some(t.clone()), ..Vars::default() };
    assert_eq!(parse(&[], &env, &|| None).unwrap(), "sbs_abc123");
}

#[test]
fn an_expired_command_stops_before_anything_changes() {
    let k = Kit::new();
    machine(&k);
    let mut a = ask(&k, true);
    a.join.expires_at = 1_000_000_000_000;
    let e = go(&k, a).unwrap_err();
    assert!(e.starts_with("This command expired at ") && e.ends_with(" UTC. Copy a new one from Pyo."), "{e}");
    assert!(!k.at(BIN).exists());
}

// ── The release's files ──

#[test]
fn the_release_s_files() {
    let k = Kit::new();
    let ctx = k.ctx();
    assert_eq!(
        release::release_url(&ctx, &v("0.53.0"), "pyo-sandbox-linux-x86_64.tar.gz"),
        "https://github.com/upsetdev/pyo/releases/download/v0.53.0/pyo-sandbox-linux-x86_64.tar.gz",
        "the release URL"
    );
    let bundle = bundle_files();
    let local = file(&k, "b.tar.gz", &bundle);
    let fetch = |sum: Option<String>, dev: bool, src: &str| {
        k.out.clear();
        let _ = std::fs::remove_dir_all(ctx.path(WORK));
        let mut r = rig(&ctx, Ask { bundle: Some(src.to_owned()), bundle_sha256: sum, dev, ..Ask::default() }, false);
        let got = r.fetch_bundle().map_err(|p| {
            k.ui.error(&p.plain);
            p.plain
        });
        (got, ctx.path(WORK).join("bundle/vmlinux").exists())
    };
    let (got, used) = fetch(Some(sum_of(&bundle)), false, &local);
    assert!(got.is_ok() && used, "a local bundle with its checksum is used");
    let (got, used) = fetch(Some("0".repeat(64)), false, &local);
    assert!(got.unwrap_err().contains("don't match their checksum"), "a local bundle that doesn't match is refused");
    assert!(!used, "and goes no further");
    let (got, used) = fetch(None, true, &local);
    assert!(got.is_ok() && used, "--dev uses a local bundle unchecked");
    assert!(k.said().contains("aren't checked (--dev)"), "and says so");
    // --bundle alone: sandbox.sh refused it, as its release could be
    // unknown. pyo-server's is always its own, so the file is checked
    // against that release's signed sums.
    release_on_web(&k, &bundle, b"", (&sum_of(&bundle), &"3".repeat(64)));
    let (got, used) = fetch(None, false, &local);
    assert!(got.is_ok() && used && k.web.log().contains("/v0.53.0/release.json"), "--bundle alone is checked against the release");
    let a = flags(&k, &format!("--server sbs_a --name n --code {} --pyo-url https://p.example --command-key {CKEY} --bundle {local} --dev", code()));
    assert!(a.is_ok(), "--bundle with --dev parses");
    let e = err(flags(&k, &format!("--server sbs_a --name n --code {} --pyo-url https://p.example --command-key {CKEY} --bundle {local} --bundle-sha256 nothex", code())));
    assert!(e.contains("64 hex digits"), "--bundle-sha256 is a sha256");
    let short = file(&k, "short.tar.gz", &tgz(&[("pyo-sandbox", "x"), ("pyo-envd", "x"), ("firecracker", "x"), ("vmlinux", "x")]));
    let (got, _) = fetch(None, true, &short);
    assert!(got.unwrap_err().contains("have no jailer"), "a bundle without the jailer is refused");
}

#[test]
fn downloads_show_progress_and_say_what_to_do() {
    let k = Kit::new();
    let ctx = k.ctx();
    let mut r = rig(&ctx, Ask::default(), false);
    let e = r.fetch_bundle().unwrap_err();
    k.ui.error(&e.plain);
    assert!(k.said().contains("→ Downloading the release's checksums…\n"), "the release's checksums come first");
    assert!(e.plain.starts_with("Couldn't download release.json of Pyo 0.53.0") && e.plain.ends_with("run the same command again."), "a failed download says to run it again: {}", e.plain);
    k.out.clear();
    let mut r = rig(&ctx, Ask { bundle_sha256: Some("0".repeat(64)), ..Ask::default() }, false);
    let e = r.fetch_bundle().unwrap_err();
    assert!(k.said().contains("→ Downloading the sandbox files…\n"), "the download shows progress");
    assert!(e.plain.starts_with("Couldn't download the sandbox files from https://github.com/") && e.plain.ends_with("run the same command again."), "and its failure says to run it again: {}", e.plain);
    assert!(!e.plain.contains("curl"), "without curl's own words");
}

#[test]
fn the_release_s_signature_and_sums() {
    let k = Kit::new();
    let ctx = k.ctx();
    let bundle = bundle_files();
    let fetch = || {
        k.out.clear();
        let _ = std::fs::remove_dir_all(ctx.path(WORK));
        let mut r = rig(&ctx, Ask::default(), false);
        let got = r.fetch_bundle().map_err(|p| p.plain);
        (got, ctx.path(WORK).join("bundle/vmlinux").exists())
    };
    release_on_web(&k, &bundle, b"", (&sum_of(&bundle), &"3".repeat(64)));
    let (got, used) = fetch();
    assert!(k.said().contains("→ Checking the release's signature…\n"), "the release's signature is checked");
    // With pyo-sigstore for exactly this release's tag, not cosign for
    // any v* tag: a signed release.json of another release doesn't pass.
    assert_eq!(k.seal.asked.borrow().as_slice(), ["release 0.53.0"], "checked for this release");
    assert!(got.is_ok() && used, "a release's files that match are used");
    release_on_web(&k, &bundle, b"", (&"2".repeat(64), &"3".repeat(64)));
    let _ = std::fs::remove_dir_all(ctx.path(WORK));
    let (got, _) = fetch();
    let e = got.unwrap_err();
    assert!(e.ends_with("don't match their checksum. Run the same command again."), "a bad checksum says to run it again");
    assert!(!e.contains("FAILED") && !e.contains("WARNING"), "and shows no sha256sum output");
    release_on_web(&k, &bundle, b"", (&sum_of(&bundle), &"3".repeat(64)));
    *k.seal.refuse.borrow_mut() = true;
    let _ = std::fs::remove_dir_all(ctx.path(WORK));
    let (got, used) = fetch();
    assert!(got.unwrap_err().contains("signature doesn't check out"), "a bad signature stops it");
    assert!(!used, "before the files are used");
    *k.seal.refuse.borrow_mut() = false;
    release_on_web(&k, &bundle, b"", ("", ""));
    let (got, _) = fetch();
    assert!(got.unwrap_err().contains("doesn't list the sandbox files' checksum"), "a release without the checksums is refused");
}

// ── gVisor's files ──

#[test]
fn gvisor_s_files() {
    let k = Kit::new();
    let ctx = k.ctx();
    let gvisor = gvisor_files();
    release_on_web(&k, b"", &gvisor, (&"3".repeat(64), &sum_of(&gvisor)));
    let mut r = rig(&ctx, Ask::default(), false);
    r.add_gvisor().unwrap();
    assert!(k.web.log().ends_with("/v0.53.0/pyo-sandbox-gvisor-linux-x86_64.tar.gz"), "gVisor comes from the release");
    assert!(k.at(&format!("{LIB}/gvisor-bin/gvisor_sentry")).exists(), "and is installed next to its gvisor-bin");
    assert_eq!(k.read(&format!("{LIB}/runsc")), "runsc", "with runsc");
    let files = r.files.as_ref().unwrap();
    assert_eq!(files.sum("sandboxGvisor", "x86_64"), Some(sum_of(&gvisor)), "release_sum reads sandboxGvisor");
    assert_eq!(files.sum("sandbox", "x86_64"), Some("3".repeat(64)), "and still sandbox by default");
    release_on_web(&k, b"", &gvisor, (&"3".repeat(64), &"5".repeat(64)));
    std::fs::remove_file(k.at(&format!("{LIB}/runsc"))).unwrap();
    let mut r = rig(&ctx, Ask::default(), false);
    assert!(r.add_gvisor().unwrap_err().plain.contains("gVisor's files don't match their checksum"), "gVisor that doesn't match is refused");
    assert!(!k.at(&format!("{LIB}/runsc")).exists(), "and goes no further");
    // Unchecked gVisor: sandbox.sh needed --dev or a release. pyo-server
    // always has its release, so only --dev leaves it unchecked.
    k.out.clear();
    let mut r = rig(&ctx, Ask { gvisor_bundle: Some(file(&k, "g.tar.gz", &gvisor)), dev: true, ..Ask::default() }, false);
    r.add_gvisor().unwrap();
    assert!(k.said().contains("gVisor's files aren't checked (--dev)."), "unchecked gVisor needs --dev");
}

// ── A development build's files ──

fn dev_on_web(k: &Kit, for_commit: &str, bundle: &[u8], gvisor: &[u8], manifest: bool) {
    let (rj, rs) = ("1".repeat(64), "2".repeat(64));
    let base = "https://ghcr.io/v2/upsetdev/pyo-dev/release";
    k.web.page("https://ghcr.io/token?scope=repository:upsetdev/pyo-dev/release:pull", r#"{"token":"anon"}"#);
    let m = format!(
        r#"{{"schemaVersion":2,"layers":[{{"digest":"sha256:{rj}","size":10,"annotations":{{"org.opencontainers.image.title":"release.json"}}}},{{"digest":"sha256:{rs}","size":2,"annotations":{{"org.opencontainers.image.title":"release.json.sigstore.json"}}}}]}}"#
    );
    if manifest {
        k.web.page(&format!("{base}/manifests/{COMMIT}"), m);
    } else {
        k.web.pages.borrow_mut().remove(&format!("{base}/manifests/{COMMIT}"));
    }
    k.web.page(
        &format!("{base}/blobs/sha256:{rj}"),
        format!(
            "{{\"commit\": \"{for_commit}\", \"version\": \"0.53.0\", \"sandbox\": {{\"x86_64\": \"{}\"}}, \"sandboxGvisor\": {{\"x86_64\": \"{}\"}}}}",
            sum_of(bundle),
            sum_of(gvisor)
        ),
    );
    k.web.page(&format!("{base}/blobs/sha256:{rs}"), "{}");
    k.web.page(&format!("{base}/blobs/sha256:{}", sum_of(bundle)), bundle);
    k.web.page(&format!("{base}/blobs/sha256:{}", sum_of(gvisor)), gvisor);
}

#[test]
fn a_development_build_s_files() {
    let mut k = Kit::new();
    k.build = Build::Dev { version: v("0.53.0"), commit: COMMIT.into() };
    let a = flags(&k, &format!("--pyo-url https://p.example --command-key {CKEY} --server sbs_a --name n --code {} --dev-commit {COMMIT}", code()));
    assert!(a.is_ok(), "a development build's command parses: {a:?}");
    let e = err(flags(&k, &format!("--pyo-url https://p.example --command-key {CKEY} --server sbs_a --name n --code {} --dev-commit abc123", code())));
    assert!(e.contains("40 hex digits"), "--dev-commit takes a full hash");
    let e = err(flags(&k, &format!("--pyo-url https://p.example --command-key {CKEY} --server sbs_a --name n --code {} --dev-commit {COMMIT} --version 0.53.0", code())));
    assert!(e.contains("not both"), "not with --version");

    let (bundle, gvisor) = (bundle_files(), gvisor_files());
    dev_on_web(&k, COMMIT, &bundle, &gvisor, true);
    let ctx = k.ctx();
    let mut r = rig(&ctx, Ask::default(), false);
    r.fetch_bundle().unwrap();
    r.fetch_gvisor().unwrap();
    assert!(ctx.path(WORK).join("bundle/vmlinux").exists(), "a development build's files are used");
    assert!(ctx.path(WORK).join("gvisor/runsc").exists(), "with its gVisor");
    let urls = k.web.log();
    assert!(urls.contains(&format!("https://ghcr.io/v2/upsetdev/pyo-dev/release/manifests/{COMMIT}")), "from its commit's artifact on ghcr.io");
    assert!(urls.contains(&format!("https://ghcr.io/v2/upsetdev/pyo-dev/release/blobs/sha256:{}", sum_of(&bundle))), "by the sums it lists");
    assert!(!urls.contains("releases/download") && !urls.contains("pyo.dev/"), "never from a release");
    assert_eq!(k.seal.asked.borrow().as_slice(), ["dev"], "signed by the dev workflow on dev, exactly");
    assert!(k.web.headers.borrow().iter().any(|h| h == "anon application/vnd.oci.image.manifest.v1+json -"), "with ghcr.io's anonymous token");
    drop(r);

    dev_on_web(&k, &"b".repeat(40), &bundle, &gvisor, true);
    let _ = std::fs::remove_dir_all(ctx.path(WORK));
    let mut r = rig(&ctx, Ask::default(), false);
    assert!(r.fetch_bundle().unwrap_err().plain.contains("for another commit than aaaaaaaaaaaa"), "another commit's files are refused");
    assert!(!ctx.path(WORK).join("bundle").exists(), "before they're used");
    dev_on_web(&k, COMMIT, &bundle, &gvisor, false);
    let mut r = rig(&ctx, Ask::default(), false);
    assert!(r.fetch_bundle().unwrap_err().plain.contains("ghcr.io has no sandbox files for the development build aaaaaaaaaaaa"), "a commit CI didn't publish says so");
    dev_on_web(&k, COMMIT, &bundle, &gvisor, true);
    *k.seal.refuse.borrow_mut() = true;
    let mut r = rig(&ctx, Ask::default(), false);
    let e = r.fetch_bundle().unwrap_err().plain;
    assert!(e.contains("isn't the one Pyo's dev images workflow signed"), "a release's or a branch's signature isn't the dev one");
    assert!(!ctx.path(WORK).join("bundle").exists(), "and stops it");
}

// ── Detection ──

fn rig<'c, 'a>(ctx: &'c Ctx<'a>, ask: Ask, relay: bool) -> Run<'c, 'a> {
    let work = ctx.path(WORK);
    std::fs::create_dir_all(&work).unwrap();
    Run {
        ctx,
        ask,
        relay,
        files: None,
        work,
        uid: 998,
        gid: 997,
        ts_ip: String::new(),
        ts_host: String::new(),
        ts_name: String::new(),
        capability: Vec::new(),
    }
}

#[test]
fn detection() {
    let k = Kit::new();
    let ctx = k.ctx();
    k.tools.says("/usr/local/bin/pyo-sandbox detect", true, FIRECRACKER);
    let mut r = rig(&ctx, Ask { dev: true, gvisor_bundle: Some(file(&k, "g.tar.gz", &gvisor_files())), ..Ask::default() }, false);
    r.detect().unwrap();
    let s = k.said();
    assert!(s.contains("● Firecracker on KVM. A test VM booted in 73 ms.\n"), "Firecracker on KVM is reported: {s}");
    assert!(s.contains("→ Checking what this server can run…\n"), "the detection shows progress");
    assert!(!s.contains("\"runtime\"") && !s.contains('{'), "and no raw JSON");
    assert!(detect_config(998, 997).contains("\"jailUid\": 998, \"jailGid\": 997"), "the detection gets this server's jail user");
    k.tools.says("/usr/local/bin/pyo-sandbox detect", true, r#"{"runtime": "none", "kvm": "none", "arch": "x86_64", "reason": "No usable KVM and gVisor is not installed."}"#);
    // gVisor came, and still nothing runs.
    let e = r.detect().unwrap_err().plain;
    assert_eq!(e, "This server can't run sandboxes. No usable KVM and gVisor is not installed.", "a server that can run nothing stops before its code is used");
    assert!(!k.tools.ran("/usr/local/bin/pyo-sandbox join"), "and goes no further");
    std::fs::remove_file(k.at(&format!("{LIB}/runsc"))).unwrap();
    k.tools.says("/usr/local/bin/pyo-sandbox detect", true, r#"{"runtime": "gvisor", "kvm": "none", "arch": "x86_64"}"#);
    k.out.clear();
    r.detect().unwrap();
    assert!(k.said().contains("gVisor, because this server has no usable KVM"), "gVisor is reported");
    assert!(k.said().contains("gVisor's files aren't checked (--dev)."), "a server without KVM gets gVisor first");
    assert!(detect_config(0, 0).contains("\"runsc\": \"/usr/local/lib/pyo-sandbox/runsc\""), "the detection gets runsc's path");
    k.out.clear();
    r.detect().unwrap();
    assert!(!k.said().contains("gVisor's files"), "gVisor once is enough");
    k.tools.on("/usr/local/bin/pyo-sandbox detect", |_| said(false, "", "kvm: permission denied\n"));
    k.out.clear();
    let e = r.detect().unwrap_err();
    k.ui.error(&e.plain);
    assert!(k.said().contains("kvm: permission denied"), "a failed detection shows why");
    assert_eq!(e.plain, "Couldn't check what this server can run. Run the same command again.", "and says to run it again");
    assert!(!k.said().contains("●"), "and stops");
}

// ── Joining the tailnet ──

#[test]
fn joining_the_tailnet() {
    let k = Kit::new();
    let ctx = k.ctx();
    k.tools.give(&["tailscale"]);
    let up = Rc::new(RefCell::new(false));
    let (u, root) = (up.clone(), k.root().to_owned());
    let key_seen = Rc::new(RefCell::new(String::new()));
    let seen = key_seen.clone();
    k.tools.on("tailscale ip -4", {
        let u = up.clone();
        move |_| out(*u.borrow(), if *u.borrow() { "100.64.0.9\n" } else { "" })
    });
    k.tools.on("tailscale up", move |_| {
        *seen.borrow_mut() = std::fs::read_to_string(root.join("run/pyo-server/tailscale-key")).unwrap_or_default();
        *u.borrow_mut() = true;
        said(true, "", "Some peers are advertising routes\n")
    });
    k.tools.says("tailscale status --json --peers=false", true, TS_STATUS);
    let a = Ask { join: setup::Sandbox { name: "sbx-1".into(), tailscale_key: Some("tskey-auth-x".into()), ..Default::default() }, ..Ask::default() };
    let mut r = rig(&ctx, a.clone(), false);
    r.join_tailnet().unwrap();
    assert!(k.said().contains("→ Joining your tailnet…\n"), "joining the tailnet shows progress");
    assert!(!k.said().contains("advertising"), "and hides Tailscale's own output");
    assert_eq!(r.ts_ip, "100.64.0.9", "and gets this server's address");
    // The key reaches tailscale in a root-only file, never in its
    // arguments, and the file goes after.
    assert!(k.tools.log().contains("tailscale up --auth-key=file:/run/pyo-server/tailscale-key --hostname sbx-1 --timeout 120s"), "Hosted: it joins the tailnet with the key and its name: {}", k.tools.log());
    assert_eq!(key_seen.borrow().as_str(), "tskey-auth-x");
    assert!(!k.tools.log().contains("tskey-auth-x") && !k.at("/run/pyo-server/tailscale-key").exists());
    assert_eq!((r.ts_host.as_str(), r.ts_name.as_str()), ("sbx-1", "sbx-1.tail1234.ts.net"), "Hosted: and gets its names there");

    *up.borrow_mut() = false;
    k.tools.on("tailscale up", |_| out(false, ""));
    let mut r = rig(&ctx, a.clone(), false);
    let e = r.join_tailnet().unwrap_err().plain;
    assert!(e.ends_with("didn't join your tailnet. Copy a fresh command from Pyo and run it again."), "a failed join says to run a fresh command");
    let mut r = rig(&ctx, Ask::default(), false);
    assert!(r.join_tailnet().unwrap_err().plain.contains("Not on your tailnet yet"), "no key, no join");

    *up.borrow_mut() = true;
    k.tools.says("tailscale status --json --peers=false", true, r#"{"Self": {"HostName": "laptop", "DNSName": "laptop.tail9999.ts.net."}}"#);
    let mut r = rig(&ctx, a, false);
    let e = r.join_tailnet().unwrap_err().plain;
    assert!(e.contains("on a tailnet already, but not as one of Pyo's servers"), "Hosted: a machine on a tailnet as someone else's isn't moved");
    assert!(!k.tools.ran("sh -c"), "Hosted: and goes no further");
}

#[test]
fn tailscale_is_installed_with_its_pinned_key() {
    let k = Kit::new();
    let ctx = k.ctx();
    k.write("/etc/os-release", "ID=ubuntu\nVERSION_CODENAME=noble\n");
    k.tools.give(&["apt-get", "gpg"]);
    let have = k.tools.have.clone();
    k.tools.on("apt-get install -y -qq tailscale", move |_| {
        have.borrow_mut().insert("tailscale".into());
        out(true, "")
    });
    k.tools.says("gpg --batch --with-colons --fingerprint", true, &format!("pub:-:\nfpr:::::::::{}:\n", tailscale::TAILSCALE_KEY));
    k.tools.says("gpg --batch --export", true, "KEY");
    k.web.page("https://pkgs.tailscale.com/stable/ubuntu/noble.noarmor.gpg", "downloaded");
    tailscale::install(&ctx).unwrap();
    assert_eq!(k.read("/usr/share/keyrings/tailscale-archive-keyring.gpg"), "KEY");
    assert_eq!(
        k.read("/etc/apt/sources.list.d/tailscale.list"),
        "deb [signed-by=/usr/share/keyrings/tailscale-archive-keyring.gpg] https://pkgs.tailscale.com/stable/ubuntu noble main\n"
    );
    assert!(k.tools.envs.borrow().iter().all(|e| e == "GNUPGHOME=/var/lib/pyo-server/gnupg"));
    assert!(!k.at("/var/lib/pyo-server/gnupg").exists(), "its keyring goes after");
    // Another key at the address: not used.
    k.tools.take("tailscale");
    let _ = std::fs::remove_file(k.at("/usr/share/keyrings/tailscale-archive-keyring.gpg"));
    k.tools.says("gpg --batch --with-colons --fingerprint", true, "fpr:::::::::0000:\n");
    let e = tailscale::install(&ctx).unwrap_err().plain;
    assert!(e.contains("isn't the expected one (2596A99EAAB33821893C0A79458CA832957F5868)"), "{e}");
    assert!(!k.at("/usr/share/keyrings/tailscale-archive-keyring.gpg").exists());
    // rpm: armored, and its repository.
    assert!(tailscale::yum_repo("rhel/9").contains("baseurl=https://pkgs.tailscale.com/stable/rhel/9/$basearch\n"));
    k.write("/etc/os-release", "ID=arch\n");
    k.tools.take("apt-get");
    k.tools.give(&["dnf"]);
    assert!(tailscale::install(&ctx).unwrap_err().plain.contains("not arch"));
}

#[test]
fn tailnet_lock_waits_for_the_signature() {
    let k = Kit::new();
    let ctx = k.ctx();
    let signed = Rc::new(RefCell::new(false));
    let s = signed.clone();
    k.tools.on("tailscale lock status --json", move |_| {
        out(true, &format!(r#"{{"Enabled": true, "NodeKeySigned": {}, "NodeKey": "nodekey:abc"}}"#, *s.borrow()))
    });
    let s = signed.clone();
    k.tools.on("systemctl", move |_| out(true, ""));
    let clock = &k.clock;
    *signed.borrow_mut() = false;
    // Never signed: an hour, then what to do.
    let e = tailscale::lock_wait(&ctx).unwrap_err().plain;
    assert_eq!(e, "This machine isn't signed yet. Sign it and run this again.");
    assert!(k.said().contains("  tailscale lock sign nodekey:abc\n"));
    assert!(*clock.0.borrow() >= 1_795_000_000 + 3600);
    *s.borrow_mut() = true;
    assert!(tailscale::lock_wait(&ctx).is_ok());
}

#[test]
fn the_tailnet_certificate_and_its_timer() {
    let k = Kit::new();
    let ctx = k.ctx();
    let mut r = rig(&ctx, Ask::default(), false);
    r.ts_name = "sbx-1.tail1234.ts.net".into();
    r.tailnet_cert().unwrap();
    assert!(k.tools.log().contains("sh -c umask 077 && exec \"$@\" sh tailscale cert --cert-file /etc/pyo-sandbox/tailnet/cert.pem --key-file /etc/pyo-sandbox/tailnet/key.pem sbx-1.tail1234.ts.net"), "Hosted: the certificate for its tailnet name");
    assert!(k.said().contains("→ Getting an HTTPS certificate for sbx-1.tail1234.ts.net…\n"), "Hosted: shows progress");
    assert!(k.said().contains("✓ Got an HTTPS certificate for sbx-1.tail1234.ts.net\n"), "Hosted: then that it got it");
    let mode = std::fs::metadata(k.at(TAILNET_DIR)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "Hosted: its folder is root's only");
    k.tools.on("sh -c", |_| said(false, "", "500 Internal Server Error: your Tailscale account does not support getting TLS certs\n"));
    let e = r.tailnet_cert().unwrap_err().plain;
    assert!(e.ends_with("Turn on HTTPS certificates in your tailnet's DNS settings, then run the same command again."), "Hosted: no certificate says what to do");
    r.write_cert_units().unwrap();
    assert!(k.read(CERT_TIMER).contains("\nOnUnitActiveSec=12h\n"), "Hosted: a timer renews the certificate");
    assert!(k.read(CERT_SERVICE).contains("\nExecStart=/usr/bin/env tailscale cert --cert-file /etc/pyo-sandbox/tailnet/cert.pem --key-file /etc/pyo-sandbox/tailnet/key.pem sbx-1.tail1234.ts.net\n"), "Hosted: with tailscale cert for its name");
    assert!(k.read(CERT_SERVICE).contains("\nUMask=0077\n"), "Hosted: its key stays root's");
    assert!(k.tools.ran("systemctl enable --now pyo-sandbox-cert.timer"));
}

#[test]
fn a_failed_certificate_stops_the_run() {
    let k = Kit::new();
    machine(&k);
    k.tools.on("sh -c", |_| out(false, ""));
    assert!(go(&k, ask(&k, false)).unwrap_err().contains("HTTPS certificates"));
    assert!(!k.tools.ran("useradd") && !k.at(BIN).exists(), "Hosted: and stops");
}

// ── Joining Pyo ──

#[test]
fn joining_pyo() {
    let k = Kit::new();
    let joined = machine(&k);
    go(&k, ask(&k, false)).unwrap();
    let j = joined.borrow();
    assert_eq!(j.args, "join --config /etc/pyo-sandbox/config.json --join /etc/pyo-sandbox/join.json", "Hosted: the daemon joins with the join file");
    assert!(!k.tools.log().contains(&code()), "Hosted: the code isn't in its arguments");
    assert_eq!(j.mode, 0o600, "Hosted: the join file is root's only");
    assert!(!k.at(JOIN).exists(), "Hosted: and is gone after");
    assert!(json_ok(&j.file), "Hosted: it's valid JSON: {}", j.file);
    assert!(j.file.contains(&format!("\"pyoUrl\": \"https://agent.pyo.example\", \"serverId\": \"sbs_abc123\", \"code\": \"{}\", \"commandKeys\": \"{CKEY}\"", code())), "Hosted: with Pyo, the server, code and command key");
    assert!(j.file.contains("\"address\": \"100.64.0.9\", \"hostname\": \"sbx-1\", \"tailnetName\": \"sbx-1.tail1234.ts.net\", \"relay\": false, \"jailUid\": 998, \"jailGid\": 997, \"capability\": {"), "Hosted: and its tailnet address and names");
    assert!(k.said().contains("→ Joining Pyo as sbx-1…\n"), "Hosted: joining shows progress");
    assert!(k.said().contains("✓ Joined Pyo as sbx-1\n"), "Hosted: then that it joined");
    assert!(k.tools.envs.borrow().iter().any(|e| e == "RUST_LOG=off"));
}

#[test]
fn a_joined_server_is_outbound_from_then_on() {
    let k = Kit::new();
    machine(&k);
    k.write(CONFIG, r#"{"serverId": "sbs_abc123", "outbound": {"pyoUrl": "https://agent.pyo.example"}}"#);
    let a = Ask { bundle: ask(&k, false).bundle, bundle_sha256: ask(&k, false).bundle_sha256, ..Ask::default() };
    go(&k, a).unwrap();
    assert!(k.said().contains("→ Joined before: updating the daemon\n"), "Hosted: it's in outbound mode from then on");
    assert!(!k.tools.ran("/usr/local/bin/pyo-sandbox join"));
}

#[test]
fn a_refused_join() {
    let k = Kit::new();
    machine(&k);
    k.tools.on("/usr/local/bin/pyo-sandbox join", |_| {
        said(false, "", "2026-11-24T10:00:00Z  WARN pyo_sandbox: not listed yet, asking again\nError: This join code expired. Make a new one in Pyo.\n")
    });
    let e = go(&k, ask(&k, false));
    assert!(k.said().contains("✗ Joining Pyo as sbx-1\nError: This join code expired. Make a new one in Pyo.\n"), "Hosted: a refusal shows the daemon's last line: {}", k.said());
    assert!(!k.said().contains("WARN") && !k.said().contains("pyo_sandbox"), "Hosted: and none of its log");
    assert!(e.is_err() && !k.at(UNIT).exists(), "Hosted: and stops");
    assert!(!k.at(JOIN).exists(), "Hosted: the join file is gone after a refusal too");
}

#[test]
fn a_server_from_the_door_isn_t_outbound() {
    let k = Kit::new();
    machine(&k);
    k.write(CONFIG, r#"{"serverId": "sbs_old", "listen": "100.64.0.9:7070", "keys": []}"#);
    let e = go(&k, Ask::default()).unwrap_err();
    assert!(e.ends_with("needs an update. Press Update on it in Pyo, then run the command it shows here."), "Hosted: a server from the door isn't outbound");
    // A server from the door: Update first.
    assert!(k.tools.log().is_empty() && k.web.log().is_empty(), "and changes nothing");
    k.write(CONFIG, r#"{"serverId": "sbs_new", "outbound": {"pyoUrl": "https://pyo.tail1234.ts.net"}}"#);
    let a = ask(&k, false);
    let a = Ask { bundle: a.bundle, bundle_sha256: a.bundle_sha256, ..Ask::default() };
    assert!(go(&k, a).is_ok(), "an outbound server updates");
}

#[test]
fn the_same_command_again_after_the_join_goes_on() {
    let k = Kit::new();
    machine(&k);
    go(&k, ask(&k, true)).unwrap();
    assert_eq!(k.tools.calls.borrow().iter().filter(|c| c.contains(" join ")).count(), 1);
    // The code is used now: a second run doesn't use it again.
    k.tools.on("/usr/local/bin/pyo-sandbox join", |_| said(false, "", "Error: This join code was used already.\n"));
    k.out.clear();
    go(&k, ask(&k, true)).unwrap();
    assert!(k.said().contains("Joined Pyo as sbx-1 before: going on"), "{}", k.said());
    assert!(k.said().contains("✓ sbx-1 is a sandbox server now."));
    // A new code for the same server joins again.
    let mut fresh = ask(&k, true);
    fresh.join.code = "f".repeat(64);
    assert!(go(&k, fresh).unwrap_err().contains("used already"));
}

#[test]
fn a_run_twice_changes_nothing_the_second_time() {
    let k = Kit::new();
    machine(&k);
    go(&k, ask(&k, false)).unwrap();
    let files = |k: &Kit| {
        [UNIT, CERT_SERVICE, CERT_TIMER, LOCAL, BIN, CONFIG]
            .map(|p| k.read(p))
            .join("\n--\n")
    };
    let first = files(&k);
    let a = ask(&k, false);
    go(&k, Ask { bundle: a.bundle, bundle_sha256: a.bundle_sha256, ..Ask::default() }).unwrap();
    assert_eq!(first, files(&k));
}

#[test]
fn each_failed_step_run_again_ends_like_one_clean_run() {
    let clean = Kit::new();
    machine(&clean);
    go(&clean, ask(&clean, false)).unwrap();
    let state = |k: &Kit| [UNIT, CERT_SERVICE, CERT_TIMER, LOCAL, BIN, CONFIG].map(|p| k.read(p)).join("\n--\n");
    for step in [
        "tailscale ip -4",
        "sh -c",
        "id -g pyo-sandbox",
        "/usr/local/bin/pyo-sandbox detect",
        "/usr/local/bin/pyo-sandbox join",
        "systemctl restart pyo-sandbox",
    ] {
        let k = Kit::new();
        machine(&k);
        k.tools.on(step, |_| out(false, ""));
        assert!(go(&k, ask(&k, false)).is_err(), "{step} fails the run");
        // The step works again, and so does the same command.
        k.tools.on(step, |_| out(true, ""));
        machine(&k);
        go(&k, ask(&k, false)).unwrap_or_else(|e| panic!("after {step}: {e}"));
        assert_eq!(state(&k), state(&clean), "after {step}");
    }
}

// ── Starting the daemon ──

#[test]
fn starting_the_daemon() {
    let k = Kit::new();
    let ctx = k.ctx();
    k.tools.says("journalctl -u pyo-sandbox", true, "pyo-sandbox: bad config\n");
    k.web.page(HEALTH, "ok");
    let mut r = rig(&ctx, Ask::default(), false);
    r.ts_ip = "100.64.0.9".into();
    r.ts_name = "sbx-1.tail1234.ts.net".into();
    r.start_daemon().unwrap();
    assert_eq!(k.said(), "", "a daemon that's up at once: nothing but done");
    assert_eq!(k.web.log(), HEALTH, "its health over HTTPS on its tailnet name");
    // curl's --resolve: the name needn't resolve through DNS here.
    assert_eq!(k.web.headers.borrow().as_slice(), ["- - sbx-1.tail1234.ts.net:7443:100.64.0.9"]);
    assert!(!k.said().contains("bad config"), "and no log");
    k.web.fails(HEALTH);
    let e = r.start_daemon().unwrap_err();
    k.ui.error(&e.plain);
    let s = k.said();
    assert!(s.contains("→ Starting the sandbox daemon…\n"), "a daemon that won't start shows progress");
    assert!(s.contains("✗ Starting the sandbox daemon\n"), "and that it failed");
    assert!(s.contains("pyo-sandbox: bad config"), "and its log");
    assert!(e.plain.ends_with("didn't start. Its last log lines are above. Run the same command again."), "and says to run it again");
    assert!(!s.contains("✓"), "and doesn't go on");
}

// ── The daemon's unit ──

#[test]
fn the_daemon_s_unit() {
    let u = unit(false);
    assert!(u.contains("\nKillMode=process\n"), "sandboxes outlive daemon restarts");
    assert!(u.contains("\nExecStart=/usr/local/bin/pyo-sandbox serve --config /etc/pyo-sandbox/config.json\n"), "the unit runs the daemon with its config");
    assert!(u.contains("\nRestart=always\n"), "it restarts");
    assert!(u.contains("\nAfter=network-online.target tailscaled.service\n"));
}

// ── This server's settings: the network and the edge ──

#[test]
fn this_server_s_settings() {
    let k = Kit::new();
    let a = flags(&k, &format!("{} --edge-domain SBX.Example.com.", args())).unwrap();
    assert_eq!(a.edge_domain.as_deref(), Some("sbx.example.com"), "an edge domain is taken in lowercase");
    let mut words = args();
    words.push_str(" --edge-domain sbx_example");
    assert!(err(flags(&k, &words)).contains("isn't a domain"), "an edge domain is a domain");
    assert!(err(flags(&k, &format!("{} --edge-cert /etc/x.pem", args()))).contains("go with --edge-domain"), "a certificate goes with a domain");
    assert!(err(flags(&k, &format!("{} --edge-domain sbx.example.com --edge-key key.pem", args()))).contains("isn't a full path"), "certificate paths are full paths");

    let ctx = k.ctx();
    let r = rig(&ctx, Ask::default(), false);
    r.write_local_config().unwrap();
    let local = k.read(LOCAL);
    assert!(local.contains(r#""network": {"pool": "198.18.0.0/16", "dns": ["1.1.1.1", "8.8.8.8"]"#), "the first run writes the network settings");
    assert!(!local.contains("\"edge\""), "and no edge without a domain");
    assert!(json_ok(&local), "the settings are valid JSON");
    k.out.clear();
    let r = rig(&ctx, Ask { edge_domain: Some("sbx.example.com".into()), ..Ask::default() }, false);
    r.write_local_config().unwrap();
    let local = k.read(LOCAL);
    assert!(local.contains(r#""edge": {"domain": "sbx.example.com", "https": "0.0.0.0:443", "http": "0.0.0.0:80", "cert": "/etc/pyo-sandbox/edge/cert.pem", "key": "/etc/pyo-sandbox/edge/key.pem"}"#), "the edge listens on 443 and 80: {local}");
    assert!(k.said().contains("http://<port>-<sandbox>.sbx.example.com until"), "it serves HTTP until there's a certificate");
    assert!(k.said().contains("put a certificate for *.sbx.example.com at /etc/pyo-sandbox/edge/cert.pem"), "it says where the certificate goes");
    assert!(json_ok(&local), "the edge settings are valid JSON");
    k.write("/etc/pyo-sandbox/edge/cert.pem", "cert");
    k.write("/etc/pyo-sandbox/edge/key.pem", "key");
    k.out.clear();
    r.write_local_config().unwrap();
    assert!(k.read(LOCAL).contains(r#""https": "0.0.0.0:443", "http": "0.0.0.0:80""#), "with the certificate, HTTPS on 443");
    assert!(k.said().contains("served at https://<port>-<sandbox>.sbx.example.com"), "and it says so");
    assert!(json_ok(&k.read(LOCAL)), "still valid JSON");
    k.write(LOCAL, r#"{"edge": {"domain": "edited.example.com"}}"#);
    rig(&ctx, Ask::default(), false).write_local_config().unwrap();
    assert!(k.read(LOCAL).contains("edited.example.com"), "a run without a domain keeps the settings");
    // The file Pyo writes, byte for byte.
    assert_eq!(
        local_config(None),
        "{\n  \"network\": {\"pool\": \"198.18.0.0/16\", \"dns\": [\"1.1.1.1\", \"8.8.8.8\"], \"blocked\": []}\n}\n"
    );
}

#[test]
fn an_edge_domain_in_the_token_is_taken() {
    let k = Kit::new();
    let mut a = ask(&k, true);
    a.join.edge_domain = Some("sbx.example.com".into());
    assert_eq!(check(&k.ctx(), a).unwrap().edge_domain.as_deref(), Some("sbx.example.com"));
}

// ── The firewall ──

fn ufw(k: &Kit, active: bool) {
    k.tools.give(&["ufw"]);
    k.tools.says("ufw status", true, if active { "Status: active\n" } else { "Status: inactive\n" });
    k.tools.clear();
}

#[test]
fn the_firewall() {
    let k = Kit::new();
    let ctx = k.ctx();
    ufw(&k, true);
    k.write(LOCAL, r#"{"edge": {"domain": "sbx.example.com"}}"#);
    rig(&ctx, Ask::default(), false).firewall().unwrap();
    let log = k.tools.log();
    assert!(log.contains("ufw allow in on tailscale0 to any port 7443 proto tcp comment Pyo sandbox daemon over Tailscale"), "ufw: the daemon over HTTPS on the tailnet");
    assert!(log.contains("ufw delete allow in on tailscale0 to any port 7070 proto tcp"), "ufw: the old plain HTTP port closes");
    assert!(!log.contains("ufw allow in on tailscale0 to any port 7070"), "ufw: and isn't opened");
    assert!(log.contains("ufw allow 80/tcp comment Pyo sandbox edge"), "ufw: the edge's ports");
    assert!(log.contains("ufw allow 443/tcp"), "ufw: and 443");
    k.write(LOCAL, r#"{"network": {}}"#);
    k.tools.clear();
    rig(&ctx, Ask::default(), false).firewall().unwrap();
    assert!(!k.tools.log().contains("80/tcp"), "ufw: no edge, no 80");
    k.write(LOCAL, r#"{"edge": {"domain": "sbx.example.com"}}"#);
    ufw(&k, false);
    rig(&ctx, Ask::default(), false).firewall().unwrap();
    assert!(k.said().contains("open TCP 80 and 443"), "without ufw, it says which ports to open");
    assert!(!k.tools.log().contains("allow"), "and changes no firewall");
}

// ── Without Tailscale ──

fn relay_words() -> String {
    format!(
        "--pyo-url https://agent.pyo.example --server sbs_abc123 --name sbx-1 --code {} --no-tailscale --command-key {CKEY} --version 0.53.0",
        code()
    )
}

#[test]
fn without_tailscale() {
    let k = Kit::new();
    let a = flags(&k, &relay_words()).unwrap();
    assert!(a.join.relay && a.join.server_id == "sbs_abc123", "the command without Tailscale parses");
    let e = err(flags(&k, &format!("{} --tailscale-key tskey-auth-x", relay_words())));
    assert_eq!(e, "--tailscale-key and --no-tailscale don't go together. Copy the full command from Pyo.", "and --tailscale-key with it is refused");

    let joined = machine(&k);
    go(&k, ask(&k, true)).unwrap();
    let j = joined.borrow().file.clone();
    assert!(json_ok(&j), "the join file is valid JSON");
    assert!(j.contains(r#""address": "", "hostname": "", "tailnetName": "", "relay": true"#), "it sends no tailnet address or names");
    let u = k.read(UNIT);
    assert!(!u.contains("tailscaled"), "the unit doesn't wait for Tailscale");
    assert!(u.contains("\nAfter=network-online.target\n"), "but for the network");

    // An update keeps the way the server joined.
    k.tools.clear();
    let a = ask(&k, true);
    go(&k, Ask { bundle: a.bundle, bundle_sha256: a.bundle_sha256, ..Ask::default() }).unwrap();
    assert!(!k.tools.ran("tailscale"), "an update keeps the way the server joined");
    // A command with a code and a key moves it onto the tailnet.
    k.tools.clear();
    let mut onto = ask(&k, false);
    onto.join.code = "e".repeat(64);
    go(&k, onto).unwrap();
    assert!(k.tools.ran("tailscale ip -4") && k.read(UNIT).contains("tailscaled.service"), "a command with a code and a key moves it onto the tailnet");
    assert!(joined.borrow().file.contains("\"relay\": false"), "a tailnet join says it isn't one");
}

#[test]
fn off_the_tailnet_the_certificate_goes() {
    let k = Kit::new();
    let ctx = k.ctx();
    k.write(CERT_SERVICE, "x");
    k.write(CERT_TIMER, "x");
    k.write(&format!("{TAILNET_DIR}/cert.pem"), "x");
    let r = rig(&ctx, Ask::default(), true);
    r.remove_cert_units();
    assert!(k.tools.ran("systemctl disable --now pyo-sandbox-cert.timer"), "off the tailnet: the certificate timer stops");
    assert!(!k.at(CERT_SERVICE).exists() && !k.at(CERT_TIMER).exists() && !k.at(TAILNET_DIR).exists(), "and its units and certificate go");
    k.tools.clear();
    r.remove_cert_units();
    assert!(k.tools.log().is_empty(), "and a second run does nothing");
    ufw(&k, true);
    k.write(LOCAL, r#"{"network": {}}"#);
    r.firewall().unwrap();
    assert!(!k.tools.log().contains("ufw allow in on tailscale0"), "ufw: without Tailscale the daemon's port isn't opened");
    assert!(k.tools.log().contains("ufw delete allow in on tailscale0 to any port 7443 proto tcp"), "ufw: and closes if it was");
}

#[test]
fn without_tailscale_the_daemon_is_up_once_pyo_took_its_report() {
    let k = Kit::new();
    let ctx = k.ctx();
    k.tools.says("systemctl show -p MainPID --value pyo-sandbox", true, "4242\n");
    k.tools.says("journalctl -u pyo-sandbox", true, "pyo-sandbox: can't reach Pyo\n");
    let r = rig(&ctx, Ask::default(), true);
    k.write(REPORTED, "4242\n");
    assert!(r.daemon_up(), "up once Pyo took a report from the daemon running now");
    assert!(k.web.log().is_empty(), "with nothing asked over the tailnet");
    k.write(REPORTED, "4141\n");
    assert!(!r.daemon_up(), "not on a report from the daemon before");
    let e = r.start_daemon().unwrap_err().plain;
    assert!(e.ends_with("can't reach Pyo. Its last log lines are above. Check this server's internet connection and run the same command again."), "a daemon that can't reach Pyo says so");
    assert!(!k.at(REPORTED).exists(), "and its last report note is cleared before it starts");
}

#[test]
fn the_whole_run_with_and_without_tailscale() {
    let k = Kit::new();
    machine(&k);
    go(&k, ask(&k, true)).unwrap();
    let log = k.tools.log();
    assert!(!log.contains("tailscale") && !k.at(CERT_TIMER).exists(), "without Tailscale: no tailnet and no certificate");
    assert!(!k.at(TAILNET_DIR).exists(), "without Tailscale: the certificate timer goes");
    assert!(log.contains("/usr/local/bin/pyo-sandbox join") && log.contains("systemctl restart pyo-sandbox"), "without Tailscale: it joins and starts");
    assert!(k.said().contains("\nThe terminal and files open in Pyo.\n"), "without Tailscale: and says where the terminal is");
    assert!(!k.said().contains("tailnet"), "without Tailscale: and nothing about a tailnet");

    let k = Kit::new();
    machine(&k);
    go(&k, ask(&k, false)).unwrap();
    let log = k.tools.log();
    let order = ["tailscale ip -4", "sh -c umask", "systemctl enable --now pyo-sandbox-cert.timer"]
        .map(|s| log.find(s).unwrap_or(usize::MAX));
    assert!(order[0] < order[1] && order[1] < order[2] && order[2] != usize::MAX, "with Tailscale: the tailnet, its certificate and its timer");
    assert!(!k.said().contains("open in Pyo"), "with Tailscale: no line about Pyo");
    assert!(k.said().ends_with("✓ sbx-1 is a sandbox server now. It shows up in Pyo in a few seconds.\n"), "{}", k.said());
}

// ── Root ──

#[test]
fn without_root_it_says_to_use_sudo() {
    let mut k = Kit::new();
    k.root_user = false;
    machine(&k);
    let t = setup::encode(Kind::Sandbox, &ask(&k, true).join);
    let cli = Cli::try_parse_from(["pyo-server", "sandbox", t.as_str()]).unwrap();
    assert_eq!(crate::cli::run(cli, &k.ctx(), &Vars::default(), &|| None), 1);
    assert!(k.said().contains("Error: Run this as root (sudo).\n"), "sudo is asked");
    assert!(k.tools.log().is_empty());
}

// ── Machine checks ──

#[test]
fn a_machine_with_k3s_or_without_a_tool_is_refused() {
    let k = Kit::new();
    machine(&k);
    k.tools.take("debugfs");
    assert_eq!(go(&k, ask(&k, true)).unwrap_err(), "debugfs is missing. Install it and run this again.");
    k.tools.give(&["debugfs", "k3s"]);
    assert!(go(&k, ask(&k, true)).unwrap_err().starts_with("This machine runs k3s"));
    assert!(!k.at(BIN).exists());
}

// ── The log and the state ──

#[test]
fn no_secret_reaches_the_log_or_a_tool_s_arguments() {
    let k = Kit::new();
    machine(&k);
    let t = setup::encode(Kind::Sandbox, &ask(&k, false).join);
    let a = ask(&k, false);
    let cli = Cli::try_parse_from(["pyo-server", "sandbox", t.as_str(), "--bundle", a.bundle.as_deref().unwrap(), "--bundle-sha256", a.bundle_sha256.as_deref().unwrap()]).unwrap();
    assert_eq!(crate::cli::run(cli, &k.ctx(), &Vars::default(), &|| None), 0, "{}", k.said());
    let everything = format!("{}\n{}\n{}\n{}", k.log.text(), k.tools.log(), k.said(), k.read(state::PATH));
    for secret in [code().as_str(), "tskey-auth-x", t.as_str()] {
        assert!(!everything.contains(secret), "{secret} leaked");
    }
    assert!(k.log.text().contains("$ /usr/local/bin/pyo-sandbox join"), "the log has each tool's run");
    let st: serde_json::Value = serde_json::from_str(&k.read(state::PATH)).unwrap();
    assert_eq!(st["kind"], "sandbox");
    assert_eq!(st["server"], "sbs_abc123");
    assert_eq!(st["lastRun"]["ok"], true);
    assert_eq!(st["joined"], setup::mark(&code()));
}

#[test]
fn a_failed_run_is_kept_and_the_next_one_says_where_it_goes_on() {
    let k = Kit::new();
    machine(&k);
    k.tools.on("/usr/local/bin/pyo-sandbox detect", |_| out(false, ""));
    let t = setup::encode(Kind::Sandbox, &ask(&k, true).join);
    let a = ask(&k, true);
    let argv = |t: &str| ["pyo-server".to_owned(), "sandbox".into(), t.into(), "--bundle".into(), a.bundle.clone().unwrap(), "--bundle-sha256".into(), a.bundle_sha256.clone().unwrap()];
    let cli = Cli::try_parse_from(argv(&t)).unwrap();
    assert_eq!(crate::cli::run(cli, &k.ctx(), &Vars::default(), &|| None), 1);
    assert!(k.said().contains("The full log is /var/log/pyo-server.log.\n"));
    k.tools.on("/usr/local/bin/pyo-sandbox detect", |_| out(true, FIRECRACKER));
    k.out.clear();
    let cli = Cli::try_parse_from(argv(&t)).unwrap();
    assert_eq!(crate::cli::run(cli, &k.ctx(), &Vars::default(), &|| None), 0);
    assert!(k.said().starts_with("Going on after \"Checking what this server can run\".\n"), "{}", k.said());
}

// ── Uninstall ──

#[test]
fn uninstall_leaves_nothing_of_the_daemon() {
    let k = Kit::new();
    machine(&k);
    go(&k, ask(&k, false)).unwrap();
    k.write(&format!("{LIB}/runsc"), "#!/bin/sh\n");
    std::fs::set_permissions(k.at(&format!("{LIB}/runsc")), std::fs::Permissions::from_mode(0o755)).unwrap();
    // A firecracker of its own, one of someone else's, and a mount.
    for (pid, comm, cwd) in [("41", "firecracker", "/var/lib/pyo-sandbox/sandboxes/a"), ("42", "firecracker", "/srv/other"), ("43", "bash", "/var/lib/pyo-sandbox/x")] {
        k.write(&format!("/proc/{pid}/comm"), format!("{comm}\n"));
        std::os::unix::fs::symlink(cwd, k.at(&format!("/proc/{pid}/cwd"))).unwrap();
    }
    k.write("/proc/self/mountinfo", "36 35 98:0 / /var/lib/pyo-sandbox/a rw - ext4 /dev/x rw\n37 35 98:0 / /var/lib/pyo-sandbox/a/b rw - ext4 /dev/y rw\n38 35 98:0 / /srv rw - ext4 /dev/z rw\n");
    k.tools.says("ip netns list", true, "pyosbx3 (id: 0)\nother\npyosbxa\n");
    k.tools.give(&["iptables"]);
    k.tools.says("iptables -w -S FORWARD", true, "-P FORWARD DROP\n-A FORWARD -i pyosbx3 -m comment --comment pyo-sandbox -j ACCEPT\n-A FORWARD -i eth0 -j ACCEPT\n");
    k.tools.says(&format!("{LIB}/runsc --root={DATA}/runsc list --quiet"), true, "sbx_a\n");
    ufw(&k, true);
    k.tools.says("ufw status", true, "Status: active\n80/tcp ALLOW Anywhere # Pyo sandbox edge\n");
    k.tools.clear();
    k.out.clear();
    // Without an edge domain there's no certificate timer, and systemctl
    // refuses it: the daemon still stops.
    k.tools.says("systemctl disable --now pyo-sandbox-cert.timer", false, "");
    // --dry-run says it and changes nothing.
    crate::cmd::uninstall::run(&k.ctx(), true).unwrap();
    assert_eq!(k.tools.log(), "", "a dry run runs nothing");
    assert!(k.at(UNIT).exists() && k.at(DATA).exists(), "a dry run removes nothing");
    assert!(k.said().contains("Dry run: nothing is changed") && k.said().contains("1 running on Firecracker"));
    k.out.clear();
    crate::cmd::uninstall::run(&k.ctx(), false).unwrap();
    let log = k.tools.log();
    for want in [
        "systemctl disable --now pyo-sandbox\n",
        "systemctl disable --now pyo-sandbox-cert.timer",
        "kill -9 41",
        "/usr/local/lib/pyo-sandbox/runsc --root=/var/lib/pyo-sandbox/runsc delete --force sbx_a",
        "umount /var/lib/pyo-sandbox/a/b\numount /var/lib/pyo-sandbox/a",
        "ip netns del pyosbx3",
        "nft delete table inet pyo_sandbox",
        "iptables -w -D FORWARD -i pyosbx3 -m comment --comment pyo-sandbox -j ACCEPT",
        "ufw delete allow in on tailscale0 to any port 7070 proto tcp",
        "ufw delete allow in on tailscale0 to any port 7443 proto tcp",
        "ufw delete allow 80/tcp",
        "ufw delete allow 443/tcp",
    ] {
        assert!(log.contains(want), "{want}\n{log}");
    }
    assert!(!log.contains("kill -9 42") && !log.contains("kill -9 43") && !log.contains("umount /srv") && !log.contains("pyosbxa"));
    for gone in [UNIT, BIN, CERT_SERVICE, CERT_TIMER, LIB, ETC, DATA, state::DIR] {
        assert!(!k.at(gone).exists(), "{gone} is left");
    }
    assert!(!log.contains("userdel"), "the user stays, as with sandbox.sh");
    assert!(k.said().contains("✓ Removed the Pyo sandbox daemon\n"));
    assert!(k.said().contains("still on your tailnet"));
}

#[test]
fn iptables_rules_are_found_by_their_comment() {
    let rules = crate::cmd::uninstall::own_rules("-A FORWARD -o pyosbx1 -m comment --comment pyo-sandbox -j ACCEPT\n-A FORWARD -m comment --comment pyo-sandbox-other -j DROP\n");
    assert_eq!(rules, vec![["-D", "FORWARD", "-o", "pyosbx1", "-m", "comment", "--comment", "pyo-sandbox", "-j", "ACCEPT"].map(String::from).to_vec()]);
}

// ── Values ──

#[test]
fn values_are_checked_as_sandbox_sh_checks_them() {
    for ok in ["https://pyo.example", "https://pyo.example:8443/x/y", "https://a-b.c"] {
        assert!(url_ok(ok, "https://"), "{ok}");
    }
    for bad in ["https://", "https://pyo.example/a b", "https://u@pyo.example", "https://pyo.example:123456", "http://pyo.example"] {
        assert!(!url_ok(bad, "https://"), "{bad}");
    }
    assert!(tailnet_url("http://100.64.0.1:8000") && tailnet_url("http://100.127.255.255"));
    assert!(!tailnet_url("http://100.63.0.1:8000") && !tailnet_url("http://100.128.0.1") && !tailnet_url("http://100.64.0.1:8000/x"));
    assert!(domain_ok("sbx.example.com") && domain_ok("a.b-c.d1"));
    for bad in ["com", "-a.com", "a-.com", "a..com", "a.1com", "a_b.com", "A.com"] {
        assert!(!domain_ok(bad), "{bad}");
    }
    assert!(label_ok("sbx-1") && !label_ok("sbx-") && !label_ok("") && !label_ok(&"a".repeat(64)));
    assert!(keys_ok(CKEY) && keys_ok(&[CKEY; 8].join(",")) && !keys_ok(&[CKEY; 9].join(",")) && !keys_ok("short"));
}
