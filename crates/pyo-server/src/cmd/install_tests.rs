use serde_json::json;

use super::*;
use crate::testkit::{Kit, out, v};

const SCRIPT: &str = include_str!("../../../../deploy/install.sh");
const AGENT: &str = "ghcr.io/upsetdev/pyo-agent:0.53.0@sha256:1111111111111111111111111111111111111111111111111111111111111111";
const PYO: &str = "ghcr.io/upsetdev/pyo:0.53.0@sha256:2222222222222222222222222222222222222222222222222222222222222222";
const CH: &str = "docker.io/clickhouse/clickhouse-server:25.8@sha256:3333333333333333333333333333333333333333333333333333333333333333";
const GH: &str = "https://github.com/upsetdev/pyo/releases/download/v0.53.0";

/// The body of the heredoc that starts on the line beginning with `start`.
fn heredoc(start: &str, end: &str) -> String {
    let at = SCRIPT.find(start).unwrap_or_else(|| panic!("{start}"));
    let body = &SCRIPT[at..];
    let body = &body[body.find('\n').unwrap() + 1..];
    body[..body.find(&format!("\n{end}\n")).unwrap() + 1].to_owned()
}

#[test]
fn the_host_s_files_are_install_sh_s_own() {
    for (path, text, _) in HOST_FILES {
        let end = if path.ends_with("addresses.sh") {
            "ADDR"
        } else if path.starts_with("/etc/systemd") {
            "UNIT"
        } else {
            "SH"
        };
        assert_eq!(heredoc(&format!("  \"${{sudo[@]}}\" tee {path} "), end), *text, "{path}");
    }
    assert_eq!(
        heredoc("  kc apply --server-side --force-conflicts --field-manager=pyo -f - >/dev/null <<'JSON'", "JSON"),
        UPGRADER_RBAC
    );
}

fn release_json() -> Value {
    json!({
        "version": "0.53.0",
        "images": {"agent": AGENT},
        "manifests": {"platform": {"items": [
            {"spec": {"template": {"spec": {"containers": [{"image": PYO}, {"image": PYO}]}}}},
            {"spec": {"containers": [{"image": CH}]}}
        ]}},
        "k3s": {"version": "v1.37.2+k3s1", "installerSha256": "0".repeat(64), "amd64Sha256": "0".repeat(64), "arm64Sha256": "0".repeat(64)},
        "beforeYouUpdate": [],
        "manualOnly": false
    })
}

fn meta(tag: &str) -> Value {
    json!({"tag_name": tag, "assets": [
        {"name": "release.json", "browser_download_url": format!("{GH}/release.json")},
        {"name": "release.json.sigstore.json", "browser_download_url": format!("{GH}/release.json.sigstore.json")}
    ]})
}

fn published(k: &Kit, rel: &Value) {
    k.web.page("https://api.pyo.dev/v1/releases/latest", meta("v0.53.0").to_string());
    k.web.page(&format!("{GH}/release.json"), rel.to_string());
    k.web.page(&format!("{GH}/release.json.sigstore.json"), "{}");
}

#[test]
fn the_release_is_looked_up_and_checked() {
    let k = Kit::new();
    published(&k, &release_json());
    let r = fetch_release(&k.ctx(), &Ask::default()).unwrap();
    assert_eq!((r.version, r.agent.as_str()), (v("0.53.0"), AGENT));
    assert_eq!(k.seal.asked.borrow().as_slice(), ["release 0.53.0"], "the signature, for exactly that tag");
    // GitHub when api.pyo.dev's copy fails.
    let k = Kit::new();
    published(&k, &release_json());
    k.web.fails("https://api.pyo.dev/v1/releases/latest");
    k.web.page("https://api.github.com/repos/upsetdev/pyo/releases/latest", meta("v0.53.0").to_string());
    assert!(fetch_release(&k.ctx(), &Ask::default()).is_ok());
    // A signature that doesn't check out.
    let k = Kit::new();
    published(&k, &release_json());
    *k.seal.refuse.borrow_mut() = true;
    assert!(fetch_release(&k.ctx(), &Ask::default()).unwrap_err().plain.contains("signature doesn't check out"));
    // An agent image that isn't pinned.
    let k = Kit::new();
    let mut rel = release_json();
    rel["images"]["agent"] = json!("ghcr.io/upsetdev/pyo-agent:0.53.0");
    published(&k, &rel);
    assert!(fetch_release(&k.ctx(), &Ask::default()).unwrap_err().plain.contains("isn't pinned by digest"));
    // --version that doesn't exist.
    let k = Kit::new();
    k.web.pages.borrow_mut().insert(
        "https://api.github.com/repos/upsetdev/pyo/releases/tags/v9.9.9".into(),
        Err("curl: (22) The requested URL returned error: 404".into()),
    );
    let ask = Ask { version: Some("9.9.9".into()), ..Ask::default() };
    assert!(fetch_release(&k.ctx(), &ask).unwrap_err().plain.contains("There's no release 9.9.9."));
}

fn rel(notices: &[&str], manual: bool, min: Option<&str>) -> Rel {
    Rel {
        version: v("0.53.0"),
        json: release_json(),
        agent: AGENT.into(),
        min_from: min.map(v),
        manual,
        notices: notices.iter().map(|s| (*s).to_owned()).collect(),
    }
}

#[test]
fn the_update_rules() {
    let k = Kit::new();
    let ctx = k.ctx();
    let no = |_: &str| None;
    let yes = |_: &str| Some("y".to_owned());
    assert!(!check_update(&ctx, &rel(&[], false, None), Some(v("0.53.0")), false, &no).unwrap(), "the same: nothing to do");
    assert!(check_update(&ctx, &rel(&[], false, None), Some(v("0.54.0")), false, &no).unwrap_err().plain.contains("Going back isn't supported"));
    assert!(check_update(&ctx, &rel(&[], false, Some("0.52.0")), Some(v("0.51.0")), true, &no).unwrap_err().plain.contains("Update to 0.52.0 first"));
    assert!(check_update(&ctx, &rel(&[], false, None), Some(v("0.52.2")), false, &no).unwrap(), "nothing to ask");
    let notice = rel(&["Postgres restarts once."], true, None);
    assert!(check_update(&ctx, &notice, Some(v("0.52.2")), false, &no).unwrap_err().plain.contains("--yes"));
    assert!(check_update(&ctx, &notice, Some(v("0.52.2")), false, &|_| Some("n".into())).unwrap_err().plain.contains("Not updated."));
    assert!(check_update(&ctx, &notice, Some(v("0.52.2")), false, &yes).unwrap());
    assert!(check_update(&ctx, &notice, Some(v("0.52.2")), true, &no).unwrap());
    assert!(k.said().contains("  - Postgres restarts once."));
}

#[test]
fn the_dashboard_is_asked_at_pyo_s_own_address() {
    let k = Kit::new();
    k.web.page("http://127.0.0.1:8000/api/v1/meta", "{}");
    assert!(!dashboard_up(&k.ctx()));
    assert_eq!(k.web.log(), "");
    k.tools.says("k3s kubectl -n pyo-system get service pyo -o jsonpath={.spec.clusterIP}", true, "10.43.0.9");
    assert!(dashboard_up(&k.ctx()));
    assert_eq!(*k.web.headers.borrow(), ["- - 127.0.0.1:8000:10.43.0.9:8000"]);
}

#[test]
fn the_images_to_pull() {
    let k = Kit::new();
    k.tools.says("k3s kubectl get", false, "");
    assert_eq!(release_images(&k.ctx(), &release_json()), [PYO, CH]);
    // A small server keeps ClickHouse stopped.
    k.write("/proc/meminfo", "MemTotal:        2048000 kB\n");
    assert_eq!(release_images(&k.ctx(), &release_json()), [PYO]);
}

#[test]
fn pulling_an_image_and_where_it_came_from() {
    let k = Kit::new();
    let ctx = k.ctx();
    let mut down = Vec::new();
    // Here already.
    k.tools.says("k3s crictl inspecti", true, "");
    pull_image(&ctx, PYO, &mut down).unwrap();
    assert!(!k.tools.ran("timeout 900 k3s crictl pull"));
    // ghcr.io doesn't answer: Docker Hub's copy, and the line says why.
    k.tools.says("k3s crictl inspecti", false, "");
    let hub = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = hub.clone();
    k.tools.on("curl -sS --proto =https", move |argv| {
        if argv.last().is_some_and(|u| u.starts_with("https://registry-1.docker.io")) {
            seen.set(true);
            out(true, "HTTP/1.1 200 OK\n\n200")
        } else {
            out(false, "000")
        }
    });
    pull_image(&ctx, PYO, &mut down).unwrap();
    assert!(hub.get());
    assert!(k.said().contains("Pulled pyo from Docker Hub (ghcr.io didn't answer)"), "{}", k.said());
    assert_eq!(down, ["ghcr.io"]);
    // Docker Hub's limit.
    k.tools.on("curl -sS --proto =https", |_| out(true, "HTTP/1.1 429\nRetry-After: 30\n\n429"));
    k.tools.says("timeout 900 k3s crictl pull", false, "toomanyrequests: You have reached your pull rate limit");
    let e = pull_image(&ctx, CH, &mut Vec::new()).unwrap_err().plain;
    assert!(e.contains("Docker Hub's pull limit for this machine's address is used up") && e.contains("Wait 1 minutes"), "{e}");
}

#[test]
fn secrets_go_in_files_never_in_arguments() {
    let k = Kit::new();
    std::fs::create_dir_all(k.at(WORK)).unwrap();
    // kubectl prints what it applied: that must not reach the log either.
    k.tools.on("k3s kubectl apply -f", |argv| {
        let text = std::fs::read_to_string(argv.last().unwrap()).unwrap();
        out(true, &format!("secret/pyo-admin configured\n{}", if text.contains("\"password\"") { "" } else { "no password" }))
    });
    k.tools.says("k3s kubectl get", false, "");
    let p = first_sign_in(&k.ctx()).unwrap();
    assert_eq!(p.len(), 32);
    assert!(!k.tools.log().contains(&p), "{}", k.tools.log());
    let b64 = base64::engine::general_purpose::STANDARD.encode(&p);
    assert!(!k.log.text().contains(&p) && !k.log.text().contains(&b64), "{}", k.log.text());
    assert!(!k.log.text().contains("no password"), "the password went in the file");
    assert_eq!(std::fs::read_dir(k.at(WORK)).unwrap().count(), 0, "the files go");
    // Read back: neither the value nor its encoding is logged.
    k.tools.says(
        "k3s kubectl -n pyo-system get secret pyo-admin -o json",
        true,
        &json!({"data": {"password": b64}}).to_string(),
    );
    assert_eq!(first_sign_in(&k.ctx()).unwrap(), p);
    assert!(!k.log.text().contains(&b64));
}

#[test]
fn installed_already_at_this_version() {
    let k = Kit::new();
    published(&k, &release_json());
    k.tools.give(&["curl", "ss", "k3s"]);
    k.tools.says("k3s kubectl get", false, "");
    k.tools.says(
        "k3s kubectl get -n pyo-system deployment pyo",
        true,
        &json!({"spec": {"template": {"spec": {"containers": [{"image": "ghcr.io/upsetdev/pyo:0.53.0@sha256:22"}]}}}}).to_string(),
    );
    k.tools.says("k3s kubectl get nodes", true, "");
    run(&k.ctx(), Ask::default(), &|_| None).unwrap();
    assert!(k.said().contains("Pyo 0.53.0 is already installed. Nothing to update"), "{}", k.said());
    for (path, text, _) in HOST_FILES {
        assert_eq!(k.read(path), *text);
    }
    assert_eq!(std::fs::read_link(k.at("/usr/local/bin/pyo-reset-login")).unwrap().to_string_lossy(), "/usr/local/lib/pyo/pyo-reset-login");
    assert!(!k.tools.ran("k3s kubectl apply"), "no upgrader");
}
