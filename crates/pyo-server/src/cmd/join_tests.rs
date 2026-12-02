use std::cell::Cell;
use std::rc::Rc;

use clap::Parser;
use pyo_proto::setup::{self, Kind, Registry};

use super::*;
use crate::{
    cli::{Cli, Cmd, Vars, join_ask},
    host::k3s::{Pin, TEST_PIN},
    testkit::{Kit, out},
};

const K3S_TOKEN: &str = "abcdef.0123456789abcdef";
const TS_KEY: &str = "tskey-auth-kSECRET";
const REG_TOKEN: &str = "regTOKENsecret0123456789";
const INSTALLER: &[u8] = b"#!/bin/sh\n# k3s's installer\n";
const BINARY: &[u8] = b"k3s, the binary";

fn sha(b: &[u8]) -> &'static str {
    use sha2::{Digest, Sha256};
    Box::leak(hex::encode(Sha256::digest(b)).into_boxed_str())
}

fn token_join() -> setup::Join {
    setup::Join {
        server: "pyo-cp.tail1234.ts.net".into(),
        k3s_token: K3S_TOKEN.into(),
        name: "server-2".into(),
        k3s_version: "v1.37.2+k3s1".into(),
        builder: false,
        tailscale_key: Some(TS_KEY.into()),
        registry: Some(Registry {
            host: "pyo-cp.tail1234.ts.net:5443".into(),
            token: REG_TOKEN.into(),
        }),
        expires_at: 0,
    }
}

/// A machine that can join: on the tailnet already, k3s downloadable and
/// matching the (test) pin.
fn machine(k: &Kit) {
    TEST_PIN.with(|p| {
        p.set(Some(Pin {
            version: "v1.37.2+k3s1",
            installer: sha(INSTALLER),
            amd64: sha(BINARY),
            arm64: sha(b"-"),
        }))
    });
    k.tools.give(&["curl", "systemctl", "tailscale"]);
    k.tools.says("tailscale ip -4", true, "100.64.0.5\n");
    k.tools.says("tailscale ip -4 pyo-cp.tail1234.ts.net.", true, "100.64.0.1\n");
    k.web.page(
        "https://raw.githubusercontent.com/k3s-io/k3s/v1.37.2%2Bk3s1/install.sh",
        INSTALLER,
    );
    k.web.page(
        "https://github.com/k3s-io/k3s/releases/download/v1.37.2%2Bk3s1/k3s",
        BINARY,
    );
}

fn go(k: &Kit, join: setup::Join) -> Result<(), String> {
    run(&k.ctx(), Ask { join }).map_err(|p| p.plain)
}

fn installer_call(k: &Kit) -> Option<String> {
    k.tools
        .calls
        .borrow()
        .iter()
        .find(|c| c.starts_with("sh ") && c.ends_with("/install.sh agent"))
        .cloned()
}

#[test]
fn joining_with_a_token() {
    let k = Kit::new();
    machine(&k);
    go(&k, token_join()).unwrap();
    // k3s from the download, then its installer as an agent of the cluster,
    // which it reaches by its tailnet IP.
    assert_eq!(std::fs::read(k.at("/usr/local/bin/k3s")).unwrap(), BINARY);
    assert!(installer_call(&k).is_some(), "{}", k.tools.log());
    let envs = k.tools.envs.borrow().join(" ");
    assert!(envs.contains("K3S_URL=https://100.64.0.1:6443"), "{envs}");
    assert!(envs.contains(&format!("K3S_TOKEN={K3S_TOKEN}")) && envs.contains("INSTALL_K3S_SKIP_DOWNLOAD=binary"));
    assert_eq!(
        k.read(CONFIG),
        "node-name: \"server-2\"\nnode-label:\n  - \"pyo/via=tailscale\"\n"
    );
    assert_eq!(k.read(k3s::TAILNET_CONFIG), "node-ip: \"100.64.0.5\"\nflannel-iface: tailscale0\n");
    // Pyo's registry door by its IP, with the cluster's login.
    let reg = k.read(registries::FILE);
    assert!(reg.contains("\"http://100.64.0.1:5443\"") && reg.contains(&format!("password: \"{REG_TOKEN}\"")), "{reg}");
    assert!(k.read("/etc/systemd/system/k3s-agent.service.d/pyo-memory.conf").contains("k3s-config"));
    assert!(!k.tools.ran("tailscale up"), "on the tailnet already: the key isn't used");
    assert!(k.said().contains("Joined as server-2. It shows up in Pyo in a few seconds."));
    let st = crate::state::State::load(&k.ctx());
    assert_eq!((st.str("kind"), st.str("name"), st.str("release")), (Some("server"), Some("server-2"), Some("0.53.0")));
    // The work directory goes.
    assert!(!k.at(WORK).exists());
}

#[test]
fn joining_the_tailnet_keeps_the_key_out_of_the_arguments_and_the_log() {
    let k = Kit::new();
    machine(&k);
    let on = Rc::new(Cell::new(false));
    let seen = on.clone();
    k.tools.on("tailscale ip -4", move |_| if seen.get() { out(true, "100.64.0.5\n") } else { out(false, "") });
    let set = on.clone();
    k.tools.on("tailscale up", move |_| {
        set.set(true);
        out(true, "")
    });
    k.tools.says("tailscale ip -4 pyo-cp.tail1234.ts.net.", true, "100.64.0.1\n");
    go(&k, token_join()).unwrap();
    assert!(k.tools.ran("tailscale up --auth-key=file:"), "{}", k.tools.log());
    assert!(k.tools.ran("tailscale up --auth-key=file:/run/pyo-server/tailscale-key --hostname server-2"));
    for secret in [K3S_TOKEN, TS_KEY, REG_TOKEN] {
        assert!(!k.tools.log().contains(secret), "{secret} in a tool's arguments");
        assert!(!k.log.text().contains(secret), "{secret} in the log");
        assert!(!k.said().contains(secret), "{secret} on the terminal");
    }
}

#[test]
fn a_build_only_server_and_a_gpu() {
    assert_eq!(
        config("b-1", &["pyo/gpu=nvidia".into(), "pyo/gpu-model=NVIDIA-L4".into()], true),
        "node-name: \"b-1\"\nnode-label:\n  - \"pyo/via=tailscale\"\n  - \"pyo/gpu=nvidia\"\n  - \"pyo/gpu-model=NVIDIA-L4\"\n  - \"pyo/builder=true\"\nnode-taint:\n  - \"pyo/builder=true:NoSchedule\"\n"
    );
    let k = Kit::new();
    machine(&k);
    go(&k, setup::Join { builder: true, ..token_join() }).unwrap();
    assert!(k.read(CONFIG).contains("node-taint"));
    assert!(k.said().contains("Joined as server-2, for builds only."));
}

#[test]
fn what_stops_it_before_anything_changes() {
    let k = Kit::new();
    machine(&k);
    let cases: Vec<(setup::Join, &str)> = vec![
        (setup::Join { k3s_token: String::new(), ..token_join() }, "missing parts"),
        (setup::Join { k3s_version: "1.37".into(), ..token_join() }, "isn't a k3s version"),
        (setup::Join { expires_at: 1_000, ..token_join() }, "This command expired at 00:00 UTC"),
    ];
    for (j, why) in cases {
        let e = go(&k, j).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
    k.write(crate::cmd::sandbox::CONFIG, "{}");
    assert!(go(&k, token_join()).unwrap_err().contains("This machine is a sandbox server"));
    std::fs::remove_file(k.at(crate::cmd::sandbox::CONFIG)).unwrap();
    k.tools.take("curl");
    assert!(go(&k, token_join()).unwrap_err().contains("curl is missing"));
    assert!(installer_call(&k).is_none() && !k.at(CONFIG).exists() && !k.at("/usr/local/bin/k3s").exists());
}

#[test]
fn an_arm_machine_is_refused() {
    let mut k = Kit::new();
    k.arch = "aarch64";
    machine(&k);
    assert!(go(&k, token_join()).unwrap_err().contains("built for x86-64"));
}

#[test]
fn a_k3s_that_doesn_t_check_out_isn_t_installed() {
    let k = Kit::new();
    machine(&k);
    k.web.page("https://github.com/k3s-io/k3s/releases/download/v1.37.2%2Bk3s1/k3s", "something else");
    let e = go(&k, token_join()).unwrap_err();
    assert!(e.contains("binary doesn't match"), "{e}");
    assert!(installer_call(&k).is_none() && !k.at("/usr/local/bin/k3s").exists() && !k.at(CONFIG).exists());
    assert!(k.said().contains("✗ Downloading k3s"), "{}", k.said());
}

#[test]
fn an_unreadable_registries_file_stops_the_join() {
    let k = Kit::new();
    machine(&k);
    k.write(registries::FILE, "this: isn't k3s's layout\n");
    let e = go(&k, token_join()).unwrap_err();
    assert!(e.contains("can't read /etc/rancher/k3s/registries.yaml"), "{e}");
    assert!(installer_call(&k).is_none());
    assert!(!k.said().contains(REG_TOKEN));
}

#[test]
fn the_same_command_again_ends_the_same() {
    let k = Kit::new();
    machine(&k);
    go(&k, token_join()).unwrap();
    let files = |k: &Kit| [CONFIG, k3s::TAILNET_CONFIG, registries::FILE, k3s::HELPER].map(|p| k.read(p)).join("\n--\n");
    let first = files(&k);
    go(&k, token_join()).unwrap();
    assert_eq!(files(&k), first);
}

#[test]
fn join_sh_s_flags_and_the_token_ask_the_same() {
    let k = Kit::new();
    let ask = |argv: &[&str], vars: &Vars| {
        let Cmd::Join(a) = Cli::try_parse_from(argv).unwrap().cmd else { panic!() };
        join_ask(*a, vars, &k.build, &|| None).map(|a| a.join).map_err(|p| p.plain)
    };
    let flags = ask(
        &[
            "pyo-server", "join", "--server", "pyo-cp.tail1234.ts.net", "--token", K3S_TOKEN, "--name", "server-2",
            "--k3s", "v1.37.2+k3s1", "--tailscale-key", TS_KEY, "--registry", "pyo-cp.tail1234.ts.net:5443",
            "--registry-token", REG_TOKEN,
        ],
        &Vars::default(),
    )
    .unwrap();
    assert_eq!(flags, token_join());
    let t = setup::encode(Kind::Join, &token_join());
    assert_eq!(ask(&["pyo-server", "join", &t], &Vars::default()).unwrap(), token_join());
    let from_env = Vars { token: Some(t.clone()), ..Vars::default() };
    assert_eq!(ask(&["pyo-server", "join"], &from_env).unwrap(), token_join());
    // TS_AUTHKEY, as join.sh took it.
    let j = ask(
        &["pyo-server", "join", "--server", "s", "--token", K3S_TOKEN, "--name", "n", "--k3s", "v1.37.2+k3s1"],
        &Vars { ts_authkey: Some(TS_KEY.into()), ..Vars::default() },
    )
    .unwrap();
    assert_eq!(j.tailscale_key.as_deref(), Some(TS_KEY));
    // Both at once, a sandbox token, another release.
    assert!(ask(&["pyo-server", "join", &t, "--name", "x"], &Vars::default()).unwrap_err().contains("not both"));
    let sandbox = setup::encode(Kind::Sandbox, &setup::Sandbox::default());
    assert_eq!(
        ask(&["pyo-server", "join", &sandbox], &Vars::default()).unwrap_err(),
        "This is a sandbox server's token. Run it with pyo-server sandbox."
    );
    assert!(ask(&["pyo-server", "join", &t, "--version", "0.52.2"], &Vars::default()).unwrap_err().contains("the command is for Pyo 0.52.2"));
    assert!(ask(&["pyo-server", "join", &t, "--version", "0.53.0"], &Vars::default()).is_ok());
    // What the bootstrap passes on for a development build, to every command.
    let dev = "a".repeat(40);
    assert!(ask(&["pyo-server", "join", &t, "--dev-commit", &dev], &Vars::default()).unwrap_err().contains("isn't the development build"));
    let tailnet = |argv: &[&str]| {
        let Cmd::Tailnet(a) = Cli::try_parse_from(argv).unwrap().cmd else { panic!() };
        crate::cli::tailnet_ask(*a, &Vars::default(), &k.build, &|| None).map_err(|p| p.plain)
    };
    let tt = setup::encode(Kind::Tailnet, &setup::Tailnet { tailscale_key: "k".into(), tailnet: None, expires_at: 0 });
    assert!(tailnet(&["pyo-server", "tailnet", &tt, "--version", "0.53.0"]).is_ok());
    assert!(tailnet(&["pyo-server", "tailnet", &tt, "--dev-commit", &dev]).is_err());
    let Cmd::Connect(_) = Cli::try_parse_from(["pyo-server", "connect", "--dev-commit", dev.as_str()]).unwrap().cmd else { panic!() };
    // --version and -V are the version command, as most programs take them.
    for flag in ["--version", "-V", "version"] {
        let Cmd::Version = Cli::try_parse_from(["pyo-server", flag]).unwrap().cmd else { panic!("{flag}") };
    }
}

#[test]
fn a_joined_server_is_brought_up_to_date() {
    let k = Kit::new();
    machine(&k);
    // Not joined, and no token.
    assert!(go(&k, setup::Join::default()).unwrap_err().contains("hasn't joined a cluster"));
    // Joined with a script before 0.52.1: no ghcr.io fallback.
    k.write("/etc/systemd/system/k3s-agent.service", "[Unit]\n");
    k.write(
        registries::FILE,
        "mirrors:\n  \"127.0.0.1:5005\":\n    endpoint:\n      - \"http://100.64.0.1:5443\"\nconfigs:\n  \"100.64.0.1:5443\":\n    auth:\n      username: pyo-cluster\n      password: \"kept\"\n",
    );
    go(&k, setup::Join::default()).unwrap();
    let reg = k.read(registries::FILE);
    assert!(reg.contains("\"ghcr.io\"") && reg.contains("password: \"kept\""), "{reg}");
    assert_eq!(k.tools.calls.borrow().iter().filter(|c| *c == "systemctl restart k3s-agent").count(), 1);
    assert!(installer_call(&k).is_none(), "nothing is installed");
    assert!(k.said().contains("This server is up to date."));
    // Again: nothing changed, no restart.
    k.tools.clear();
    go(&k, setup::Join::default()).unwrap();
    assert!(!k.tools.ran("systemctl restart k3s-agent"), "{}", k.tools.log());
}
