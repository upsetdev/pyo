use pyo_proto::setup::{self, Registry};

use super::*;
use crate::{
    host::k3s::{Pin, TEST_PIN},
    release::Build,
    testkit::{Kit, out},
};

const TOKEN: &str = "c0ffee0123456789abcdef";
const REG_TOKEN: &str = "beef0123456789abcdef";
const TS_KEY: &str = "tskey-auth-kSECRET";
const INSTALLER: &[u8] = b"#!/bin/sh\n# k3s's installer\n";
const BINARY: &[u8] = b"k3s, the binary";
const MANIFEST: &str = "https://pyo.example/install/agent.yaml?token=c0ffee0123456789abcdef";
const CRDS: &str = "https://pyo.example/install/gateway-crds.yaml?gatewayApi=1";

fn sha(b: &[u8]) -> &'static str {
    use sha2::{Digest, Sha256};
    Box::leak(hex::encode(Sha256::digest(b)).into_boxed_str())
}

fn connect() -> setup::Connect {
    setup::Connect {
        api: "https://pyo.example".into(),
        connect_token: TOKEN.into(),
        install_url: None,
        tailscale_key: None,
        registry: Some(Registry { host: "registry.pyo.example:5443".into(), token: REG_TOKEN.into() }),
        local_registry: false,
        expires_at: 0,
    }
}

/// A fresh machine Pyo can reach, and a k3s that installs and answers.
fn machine(k: &Kit) {
    TEST_PIN.with(|p| {
        p.set(Some(Pin { version: "v1.37.2+k3s1", installer: sha(INSTALLER), amd64: sha(BINARY), arm64: sha(b"-") }))
    });
    k.tools.give(&["curl", "systemctl"]);
    k.tools.says("hostname", true, "server-1\n");
    // kubectl finds nothing unless a test says so.
    k.tools.says("k3s kubectl get", false, "");
    k.tools.says("k3s kubectl get --raw=/readyz", true, "ok");
    k.tools.says("k3s kubectl get nodes", true, "");
    let have = k.tools.have.clone();
    k.tools.on("sh", move |argv| {
        if argv.last() == Some(&"server") {
            have.borrow_mut().insert("k3s".into());
        }
        out(true, "")
    });
    k.web.page("https://raw.githubusercontent.com/k3s-io/k3s/v1.37.2%2Bk3s1/install.sh", INSTALLER);
    k.web.page("https://github.com/k3s-io/k3s/releases/download/v1.37.2%2Bk3s1/k3s", BINARY);
    k.web.page(MANIFEST, "kind: List\n");
    k.web.page(CRDS, "kind: List\n");
}

fn go(k: &Kit, connect: setup::Connect, auto_update: Option<bool>) -> Result<(), String> {
    run(&k.ctx(), Ask { connect, auto_update }).map_err(|p| p.plain)
}

#[test]
fn a_first_connect() {
    let k = Kit::new();
    machine(&k);
    go(&k, connect(), None).unwrap();
    assert_eq!(std::fs::read(k.at("/usr/local/bin/k3s")).unwrap(), BINARY);
    assert_eq!(
        k.read(K3S_CONFIG),
        "secrets-encryption: true\nsecrets-encryption-provider: secretbox\ndisable:\n  - traefik\n"
    );
    assert!(k.tools.ran("sh "), "k3s's installer ran");
    let reg = k.read(registries::FILE);
    assert!(reg.contains("\"registry.pyo.example:5443\"") && reg.contains(REG_TOKEN), "{reg}");
    assert!(k.web.log().contains(MANIFEST) && k.web.log().contains(CRDS));
    assert!(k.tools.ran("k3s kubectl apply --server-side --force-conflicts --field-manager=pyo --request-timeout=120s -f"));
    assert!(k.tools.ran("k3s kubectl -n pyo-system rollout status deployment/pyo-agent --timeout=180s"));
    assert!(k.said().contains("Connected server-1. It shows up in Pyo in a few seconds."), "{}", k.said());
    let st = crate::state::State::load(&k.ctx());
    assert_eq!(st.str("kind"), Some("cluster"));
    assert!(!k.at(WORK).exists());
}

#[test]
fn no_secret_reaches_the_log_or_a_tool_s_arguments() {
    let k = Kit::new();
    machine(&k);
    k.tools.give(&["tailscale"]);
    let on = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = on.clone();
    k.tools.on("tailscale ip -4", move |_| if seen.get() { out(true, "100.64.0.9\n") } else { out(false, "") });
    let set = on.clone();
    k.tools.on("tailscale up", move |_| {
        set.set(true);
        out(true, "")
    });
    go(&k, setup::Connect { tailscale_key: Some(TS_KEY.into()), ..connect() }, None).unwrap();
    assert!(k.tools.ran("tailscale up --auth-key=file:/run/pyo-server/tailscale-key --hostname server-1"));
    for secret in [TOKEN, REG_TOKEN, TS_KEY] {
        assert!(!k.tools.log().contains(secret), "{secret} in a tool's arguments");
        assert!(!k.log.text().contains(secret), "{secret} in the log");
        assert!(!k.said().contains(secret), "{secret} on the terminal");
    }
    // On the tailnet: k3s is too.
    assert!(k.read(k3s::TAILNET_CONFIG).starts_with("node-ip: \"100.64.0.9\""));
}

#[test]
fn what_pyo_answers_for_the_manifest() {
    for (why, says) in [
        ("curl: (22) The requested URL returned error: 404", "doesn't know this token"),
        ("curl: (22) The requested URL returned error: 409", "This command was used already."),
        ("curl: (22) The requested URL returned error: 410", "This command expired."),
        ("curl: (22) The requested URL returned error: 502", "answered 502 for the agent's manifest"),
        ("curl: (7) Failed to connect", "Can't reach Pyo at https://pyo.example from this machine. Check that it's on the same network or tailnet and that port 443 is open"),
    ] {
        let k = Kit::new();
        machine(&k);
        k.web.pages.borrow_mut().insert(MANIFEST.into(), Err(why.into()));
        let e = go(&k, connect(), None).unwrap_err();
        assert!(e.contains(says), "{why}: {e}");
        assert!(!k.at("/usr/local/bin/k3s").exists() && !k.at(K3S_CONFIG).exists(), "nothing installed: {why}");
    }
}

#[test]
fn ports_in_use_keep_public_traffic_off() {
    let k = Kit::new();
    machine(&k);
    k.tools.give(&["ufw"]);
    k.tools.says("ufw status", true, "Status: active\n");
    k.tools.says(
        "ss -Hltnp",
        true,
        "LISTEN 0 511 0.0.0.0:80 0.0.0.0:* users:((\"nginx\",pid=1,fd=6))\nLISTEN 0 511 127.0.0.1:443 0.0.0.0:* users:((\"caddy\",pid=2,fd=7))\n",
    );
    k.web.page(&format!("{MANIFEST}&webPorts=busy"), "kind: List\n");
    go(&k, connect(), None).unwrap();
    assert!(k.web.log().contains("&webPorts=busy"));
    assert!(!k.tools.ran("ufw allow 80/tcp"), "{}", k.tools.log());
    assert!(k.said().contains("Port 80 is in use by nginx. Public traffic stays off, so your sites keep working."), "{}", k.said());
}

#[test]
fn another_cert_manager_stops_it_before_anything() {
    let k = Kit::new();
    machine(&k);
    k.tools.give(&["k3s"]);
    k.tools.says(
        "k3s kubectl get deployments -A -l app.kubernetes.io/name=cert-manager -o json",
        true,
        r#"{"items":[{"metadata":{"name":"cert-manager","namespace":"infra"}}]}"#,
    );
    let e = go(&k, connect(), None).unwrap_err();
    assert!(e.contains("already runs cert-manager that Pyo didn't install"), "{e}");
    assert!(!k.web.log().contains("agent.yaml"), "the token isn't used");
}

#[test]
fn a_refresh_reads_the_agent_s_own_address_and_token() {
    let k = Kit::new();
    machine(&k);
    k.tools.give(&["k3s"]);
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    k.tools.says(
        "k3s kubectl -n pyo-system get secret pyo-agent -o jsonpath={.data.PYO_API_URL}",
        true,
        &b64("http://pyo-api.pyo-system.svc.cluster.local:8000"),
    );
    k.tools.says("k3s kubectl -n pyo-system get secret pyo-agent -o jsonpath={.data.PYO_AGENT_TOKEN}", true, &b64(TOKEN));
    k.tools.says("k3s kubectl get -n pyo-system deployment pyo-agent", true, "");
    k.web.page("http://127.0.0.1:8000/install/agent.yaml?token=c0ffee0123456789abcdef", "kind: List\n");
    k.web.page("http://127.0.0.1:8000/install/gateway-crds.yaml?gatewayApi=1", "kind: List\n");
    // On Pyo's own server, from Pyo's address in the cluster: a service
    // with public port 8000 takes 127.0.0.1:8000 there.
    k.write(OWN_SERVER, "#!/bin/sh\n");
    assert!(go(&k, setup::Connect::default(), None).unwrap_err().contains("Can't reach Pyo on this machine."));
    assert_eq!(k.web.log(), "", "the token goes nowhere");
    k.tools.says("k3s kubectl -n pyo-system get service pyo -o jsonpath={.spec.clusterIP}", true, "10.43.0.9");
    go(&k, setup::Connect::default(), None).unwrap();
    assert_eq!(*k.web.headers.borrow(), ["- - 127.0.0.1:8000:10.43.0.9:8000"; 2]);
    assert!(k.said().contains("Updating this cluster's Pyo agent."));
    assert!(!k.tools.ran("sh "), "k3s isn't installed again");
    // A kept install address is used, on a hosted Pyo's servers.
    let k = Kit::new();
    machine(&k);
    k.tools.give(&["k3s"]);
    k.tools.says("k3s kubectl -n pyo-system get secret pyo-agent -o jsonpath={.data.PYO_API_URL}", true, &b64("https://agent.pyo.example"));
    k.tools.says("k3s kubectl -n pyo-system get secret pyo-agent -o jsonpath={.data.PYO_AGENT_TOKEN}", true, &b64(TOKEN));
    k.write(INSTALL_URL_FILE, "https://pyo.example\n");
    go(&k, setup::Connect::default(), None).unwrap();
    assert!(k.web.log().contains(MANIFEST), "{}", k.web.log());
    assert_eq!(k.read(INSTALL_URL_FILE), "https://pyo.example\n", "kept");
}

#[test]
fn what_stops_it_first() {
    let k = Kit::new();
    machine(&k);
    for (c, says) in [
        (setup::Connect { connect_token: String::new(), ..connect() }, "missing parts"),
        (setup::Connect { connect_token: "not-hex".into(), ..connect() }, "doesn't look like one from Pyo"),
        (setup::Connect { api: "http://203.0.113.10:8000".into(), ..connect() }, "must be https://"),
        (setup::Connect { registry: Some(Registry { host: "r:1".into(), token: "zz".into() }), ..connect() }, "registry token"),
        (setup::Connect { expires_at: 1_000, ..connect() }, "expired at 00:00 UTC"),
    ] {
        let e = go(&k, c, None).unwrap_err();
        assert!(e.contains(says), "{says}: {e}");
    }
    k.write(crate::cmd::sandbox::UNIT, "[Unit]\n");
    assert!(go(&k, connect(), None).unwrap_err().contains("sandbox server"));
    assert!(!k.web.log().contains("agent.yaml"));
}

#[test]
fn automatic_updates_are_kept_and_turned_off() {
    let k = Kit::new();
    machine(&k);
    k.write(VERIFY_BIN, "verifier");
    go(&k, connect(), Some(false)).unwrap();
    assert_eq!(k.read(AUTO_UPDATE_FILE), "off\n");
    assert!(k.tools.ran(&format!("{} uninstall", k.ctx().at(VERIFY_BIN))));
    // A development build has no signed verifier to set up.
    let mut k = Kit::new();
    k.build = Build::Dev { commit: "a".repeat(40), version: crate::testkit::v("0.53.0") };
    machine(&k);
    go(&k, connect(), Some(true)).unwrap();
    assert_eq!(k.read(AUTO_UPDATE_FILE), "on\n");
    assert!(k.said().contains("Automatic updates aren't available here."));
    // The machine Pyo runs on keeps neither.
    let k = Kit::new();
    machine(&k);
    k.write(OWN_SERVER, "#!/bin/sh\n");
    go(&k, setup::Connect { install_url: Some("https://pyo.example".into()), ..connect() }, Some(true)).unwrap();
    assert!(!k.at(AUTO_UPDATE_FILE).exists() && !k.at(INSTALL_URL_FILE).exists());
}

#[test]
fn private_addresses_only_over_http() {
    for ok in [
        "https://pyo.example",
        "http://127.0.0.1:8000",
        "http://10.1.2.3",
        "http://192.168.1.5:80/x",
        "http://172.16.0.1",
        "http://172.31.255.1",
        "http://100.64.0.1:8000",
        "http://100.127.0.1",
        "http://pyo.tail1234.ts.net:8000",
        "http://pyo.tail1234.ts.net.",
        "http://localhost:8000",
        "http://pyo-api.pyo-system.svc:8000",
        "http://pyo-api.pyo-system.svc.cluster.local:8000",
        "http://[fd7a:115c:a1e0::1]:8000",
        "http://[::1]:8000",
        "http://user@10.0.0.1",
    ] {
        assert!(api_ok(ok), "{ok}");
    }
    for bad in ["http://203.0.113.10", "http://pyo.example", "http://172.32.0.1", "http://100.128.0.1", "ftp://x", "https://", "pyo.example", "http://1.2.3.4.5"] {
        assert!(!api_ok(bad), "{bad}");
    }
}

#[test]
fn who_holds_the_web_ports() {
    assert_eq!(web_program("users:((\"nginx\",pid=1,fd=6))"), "nginx");
    assert_eq!(web_program("users:((\"apache2\",pid=1,fd=6))"), "Apache");
    assert_eq!(web_program("users:((\"docker-proxy\",pid=1,fd=6))"), "Docker");
    assert_eq!(web_user("kube-system", "traefik"), "Traefik");
    assert_eq!(web_user("ingress-nginx", "controller"), "ingress-nginx");
    assert_eq!(web_user("web", "my-lb"), "my-lb");
    let w = WebPorts { by80: Some("?".into()), by443: Some("nginx".into()) };
    assert_eq!(w.line(), "Ports 80 and 443 are in use. Public traffic stays off, so your sites keep working.");
    assert!(reached("0.0.0.0") && reached("[::]") && !reached("127.0.0.1") && !reached("100.100.1.1") && !reached("[fd7a:115c:a1e0:ab::1]"));
}

#[test]
fn the_local_registry_is_connect_sh_s_own() {
    let script = include_str!("../../../pyo-api/assets/connect.sh");
    let start = "  k3s kubectl apply --server-side --force-conflicts --field-manager=pyo -f - >/dev/null <<'YAML'\n";
    let body = &script[script.find(start).expect("the heredoc") + start.len()..];
    let body = &body[..body.find("\nYAML\n").expect("its end") + 1];
    assert_eq!(body, LOCAL_REGISTRY);
}
