//! `pyo-server uninstall` on the machine Pyo runs on: what install.sh
//! --uninstall does. The host's timers and scripts first, then k3s with
//! everything in it (k3s's own k3s-uninstall.sh) when Pyo installed it
//! and nothing but Pyo and k3s's own runs in it, or with `--remove-k3s`.
//! The volumes' files are moved aside first, unless `--purge`. A k3s that
//! was here before Pyo, or that runs other things too, stays: Pyo is
//! taken out of it as from any cluster. Tailscale stays.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::{
    cmd::{
        cluster_uninstall,
        install::{K3S_MARKER, NS},
    },
    host::{
        apparmor,
        kube::{self, Kube},
        tailscale,
    },
    sys::{Ctx, Problem},
};

const STORAGE: &str = "/var/lib/rancher/k3s/storage";
const UNITS: [&str; 4] = ["pyo-connect.timer", "pyo-connect.service", "pyo-tailnet.timer", "pyo-tailnet.service"];

#[derive(Debug, Default, Clone)]
pub struct Ask {
    pub purge: bool,
    pub keep_k3s: bool,
    pub remove_k3s: bool,
    pub dry_run: bool,
    pub yes: bool,
}

/// What runs in k3s that's neither Pyo's nor k3s's own (each keeps a k3s
/// Pyo installed), and other namespaces with nothing in them (which
/// don't). None: the cluster can't be read.
pub fn foreign(ctx: &Ctx) -> Option<(Vec<String>, Vec<String>)> {
    let k = Kube::K3s;
    if !k.has(ctx, &["namespace", "kube-system"]) {
        return None;
    }
    let k3s_ns = ["default", "kube-system", "kube-public", "kube-node-lease"];
    let k3s_charts = ["traefik", "traefik-crd", "gateway-api-crd"];
    let k3s_deploys = ["coredns", "local-path-provisioner", "metrics-server", "traefik"];
    let mut pyo_ns: BTreeSet<String> = ["pyo-system", "pyo-gateway", "pyo-waf", "pyo-databases", "pyo-outbound"].map(str::to_owned).into();
    let mut pyo_charts = BTreeSet::new();
    let mut found = Vec::new();
    let list = |args: &[&str]| -> Option<Vec<Value>> { k.json(ctx, args).map(|v| v["items"].as_array().cloned().unwrap_or_default()) };
    if k.has(ctx, &["crd", "helmcharts.helm.cattle.io"]) {
        for c in list(&["helmcharts.helm.cattle.io", "-A"])? {
            let (ns, name) = (kube::namespace(&c), kube::name(&c));
            if ns == "kube-system" && kube::label(&c, "app.kubernetes.io/managed-by") == "pyo" {
                pyo_charts.insert(name.to_owned());
                if let Some(t) = c["spec"]["targetNamespace"].as_str().filter(|t| !t.is_empty()) {
                    pyo_ns.insert(t.to_owned());
                }
            } else if !(ns == "kube-system" && k3s_charts.contains(&name)) {
                found.push(format!("HelmChart {ns}/{name}"));
            }
        }
    }
    let mut busy: BTreeMap<String, bool> = BTreeMap::new();
    for n in list(&["namespaces"])? {
        let name = kube::name(&n).to_owned();
        let ours = pyo_ns.contains(&name)
            || name.starts_with("pyo-db-")
            || kube::label(&n, "pyo.dev/managed") == "true"
            || !kube::label(&n, "pyo.dev/bundle").is_empty()
            || kube::label(&n, "app.kubernetes.io/managed-by") == "pyo"
            || kube::label(&n, "app.kubernetes.io/part-of") == "pyo";
        if ours {
            pyo_ns.insert(name);
        } else if !k3s_ns.contains(&name.as_str()) {
            busy.insert(name, false);
        }
    }
    // Helm releases (Helm 3 keeps them in Secrets or ConfigMaps).
    let mut releases = BTreeSet::new();
    for r in list(&["secrets,configmaps", "-A", "-l", "owner=helm"])? {
        let (ns, name) = (kube::namespace(&r).to_owned(), kube::label(&r, "name").to_owned());
        if !name.is_empty() {
            releases.insert((ns, name));
        }
    }
    for (ns, name) in releases {
        if pyo_ns.contains(&ns) || (ns == "kube-system" && (k3s_charts.contains(&name.as_str()) || pyo_charts.contains(&name))) {
            continue;
        }
        found.push(format!("Helm release {name} (namespace {ns})"));
        if !k3s_ns.contains(&ns.as_str()) {
            busy.insert(ns, true);
        }
    }
    // Another namespace counts with something in it; in k3s's, each object.
    let mut thing = |ns: &str, what: String, found: &mut Vec<String>| {
        if pyo_ns.contains(ns) {
            return;
        }
        if k3s_ns.contains(&ns) {
            let (kind, name) = what.split_once(' ').unwrap_or((&what, ""));
            found.push(format!("{kind} {ns}/{name}"));
        } else {
            busy.insert(ns.to_owned(), true);
        }
    };
    // Workloads: in k3s's namespaces, only what isn't a controller's or
    // k3s's own; elsewhere any.
    for w in list(&["deployments,statefulsets,daemonsets,replicasets,jobs,cronjobs,pods", "-A"])? {
        let (kind, ns, name) = (w["kind"].as_str().unwrap_or(""), kube::namespace(&w), kube::name(&w));
        if name.is_empty() {
            continue;
        }
        if k3s_ns.contains(&ns) {
            let owner = w["metadata"]["ownerReferences"][0]["kind"].as_str().unwrap_or("");
            if matches!(
                (kind, owner),
                ("ReplicaSet", "Deployment") | ("Job", "CronJob") | ("Pod", "ReplicaSet" | "DaemonSet" | "StatefulSet" | "Job")
            ) {
                continue;
            }
            if ns == "kube-system" {
                if kube::label(&w, "app.kubernetes.io/managed-by") == "pyo" {
                    continue;
                }
                let skip = match kind {
                    "Deployment" => k3s_deploys.contains(&name),
                    "DaemonSet" => name.starts_with("svclb-"),
                    "Job" => !kube::label(&w, "helmcharts.helm.cattle.io/chart").is_empty(),
                    _ => false,
                };
                if skip {
                    continue;
                }
            }
        }
        thing(ns, format!("{kind} {name}"), &mut found);
    }
    let mut claims = BTreeSet::new();
    for c in list(&["persistentvolumeclaims", "-A"])? {
        let (ns, name) = (kube::namespace(&c).to_owned(), kube::name(&c).to_owned());
        claims.insert(format!("{ns}/{name}"));
        thing(&ns, format!("PersistentVolumeClaim {name}"), &mut found);
    }
    for pv in list(&["persistentvolumes"])? {
        let name = kube::name(&pv);
        let ns = pv["spec"]["claimRef"]["namespace"].as_str().unwrap_or("");
        let claim = pv["spec"]["claimRef"]["name"].as_str().unwrap_or("");
        if !ns.is_empty() && pyo_ns.contains(ns) {
            continue;
        }
        if !ns.is_empty() && claims.contains(&format!("{ns}/{claim}")) {
            continue;
        }
        found.push(if ns.is_empty() {
            format!("PersistentVolume {name}")
        } else {
            format!("PersistentVolume {name} (claim {ns}/{claim})")
        });
    }
    let mut foreign: Vec<String> = busy.iter().filter(|(_, b)| **b).map(|(n, _)| format!("namespace {n}")).collect();
    foreign.extend(found);
    let extra = busy.iter().filter(|(_, b)| !**b).map(|(n, _)| format!("namespace {n}")).collect();
    Some((foreign, extra))
}

pub fn run(ctx: &Ctx, ask: Ask, confirm: &dyn Fn() -> Option<String>) -> Result<(), Problem> {
    let ui = ctx.ui;
    let dry = ask.dry_run;
    let on_tailnet = ctx.has("tailscale") && tailscale::ip(ctx).is_some();
    // A change: --dry-run only says it.
    let act = |argv: &[&str]| {
        if dry {
            ui.line(&format!("  would run: {}", argv.join(" ")));
        } else {
            ctx.run(argv);
        }
    };
    let rm = |path: &str| {
        if dry {
            ui.line(&format!("  would run: rm -rf {path}"));
        } else {
            let p = ctx.path(path);
            let _ = std::fs::remove_dir_all(&p).or_else(|_| std::fs::remove_file(&p));
        }
    };
    let has_k3s = ctx.has("k3s");
    let mut ours = has_k3s && ctx.path(K3S_MARKER).exists();
    if ask.remove_k3s && has_k3s && !ours {
        return Err(Problem::new("--remove-k3s only removes a k3s that Pyo installed. This one was here before Pyo."));
    }
    if ask.keep_k3s {
        ours = false;
    }
    let apparmor_ours = ctx.read(apparmor::FILE).is_some_and(|t| t.starts_with("# Managed by Pyo"));
    let units = UNITS[..1].iter().chain(&UNITS[2..3]).any(|u| ctx.path(&format!("/etc/systemd/system/{u}")).exists())
        || ctx.path("/usr/local/lib/pyo").is_dir()
        || ctx.path("/etc/pyo").is_dir();
    if !units && !(has_k3s && Kube::K3s.has(ctx, &["namespace", NS])) {
        ui.say("Pyo isn't installed on this machine. Nothing to do");
        return Ok(());
    }
    // A k3s Pyo installed goes only with nothing else in it.
    let (mut foreign_list, mut extra, mut checked, mut foreign_kept) = (Vec::new(), Vec::new(), false, false);
    if ours {
        match foreign(ctx) {
            Some((f, e)) => {
                foreign_list = f;
                extra = e;
                checked = true;
            }
            None if !ask.remove_k3s => {
                return Err(Problem::new(
                    "Can't reach k3s (k3s kubectl) to check whether anything besides Pyo runs in it, so it isn't removed. Start it (sudo systemctl start k3s) and run this again. Or run again with --remove-k3s to remove it with everything in it, or with --keep-k3s to keep it.",
                ));
            }
            None => {}
        }
        if !foreign_list.is_empty() && !ask.remove_k3s {
            ours = false;
            foreign_kept = true;
        }
    }
    let host = ctx.run(&["hostname"]).text();
    let others: Vec<String> = if ours {
        Kube::K3s
            .items(ctx, &["nodes"])
            .iter()
            .map(|n| kube::name(n).to_owned())
            .filter(|n| !n.is_empty() && *n != host)
            .collect()
    } else {
        Vec::new()
    };
    let keep_storage = ours
        && !ask.purge
        && std::fs::read_dir(ctx.path(STORAGE)).is_ok_and(|mut d| d.next().is_some());
    let stamp = pyo_verify::status::rfc3339(ctx.clock.now()).replace(['-', ':'], "");
    let kept_dir = format!("/var/lib/pyo-kept/{}-{}", &stamp[..8], &stamp[9..15]);

    ui.line("This removes Pyo from this machine:");
    if units {
        ui.line("  - Pyo's timers and scripts (pyo-connect, pyo-tailnet, pyo-reset-login; /usr/local/lib/pyo, /etc/pyo)");
    }
    if ours {
        ui.line("  - k3s, which Pyo installed, with everything in it: Pyo, its database and registry,");
        ui.line("    and ALL YOUR SERVICES, DATABASES AND VOLUMES (with k3s's k3s-uninstall.sh)");
        if !foreign_list.is_empty() {
            ui.line("    AND THESE, WHICH AREN'T PYO'S (--remove-k3s):");
            for f in &foreign_list {
                ui.line(&format!("      {f}"));
            }
        } else if ask.remove_k3s && !checked {
            ui.line("    k3s can't be reached, so what else is in it wasn't checked (--remove-k3s).");
        }
        if !extra.is_empty() {
            let names: Vec<&str> = extra.iter().map(|e| e.trim_start_matches("namespace ")).collect();
            ui.line(&format!("    Also its empty namespaces that aren't Pyo's: {}", names.join(" ")));
        }
        if keep_storage {
            ui.line(&format!("    The volumes' files ({STORAGE}) are moved to {kept_dir} first."));
        } else {
            ui.line(&format!("    Their data is deleted too{}.", if ask.purge { " (--purge)" } else { "" }));
        }
        if apparmor_ours {
            ui.line(&format!("  - Pyo's AppArmor profile ({})", apparmor::FILE));
        }
        ui.line("  - firewall rules Pyo added (ufw, commented \"Pyo ingress\" or \"k3s over Tailscale\")");
    } else if has_k3s {
        ui.line("  - Pyo itself and everything it put into k3s");
        if ask.purge {
            ui.line("    with ALL YOUR SERVICES, DATABASES AND VOLUMES (--purge)");
        } else {
            ui.line("    Your projects' namespaces, databases and volumes stay in k3s. The volumes of what's");
            ui.line("    removed (Pyo's own database, registry and backup store) keep their data on disk.");
        }
        if foreign_kept {
            ui.line("    k3s itself stays, though Pyo installed it, because these in it aren't Pyo's:");
            for f in &foreign_list {
                ui.line(&format!("      {f}"));
            }
            if !extra.is_empty() {
                let names: Vec<&str> = extra.iter().map(|e| e.trim_start_matches("namespace ")).collect();
                ui.line(&format!("    Empty namespaces that aren't Pyo's (these alone don't keep k3s): {}", names.join(" ")));
            }
            ui.line("    (--remove-k3s removes k3s with them.)");
        } else {
            ui.line(&format!(
                "    k3s itself stays: {}.",
                if ask.keep_k3s { "--keep-k3s" } else { "it was here before Pyo" }
            ));
        }
    }
    if on_tailnet {
        ui.line("Tailscale stays as it is: this machine stays on your tailnet.");
    }
    ui.line("");
    ui.line("Back up first: https://pyo.dev/docs/uninstall");
    ui.line("");
    if dry {
        ui.line("Dry run: nothing is changed.");
    } else if !ask.yes {
        match confirm() {
            None => return Err(Problem::new("Run again with --yes to uninstall without asking.")),
            Some(a) if a.trim() == "yes" => {}
            Some(_) => return Err(Problem::new("Nothing was changed.")),
        }
    }

    // 1. The host's timers first, so nothing connects this machine again.
    ui.say("Removing Pyo's timers and scripts");
    for u in UNITS {
        if ctx.path(&format!("/etc/systemd/system/{u}")).exists() {
            act(&["systemctl", "disable", "--now", u]);
            rm(&format!("/etc/systemd/system/{u}"));
        }
    }
    act(&["systemctl", "daemon-reload"]);
    rm("/usr/local/lib/pyo");
    rm("/usr/local/bin/pyo-reset-login");
    // 2. k3s, or Pyo out of a k3s that stays.
    if ours {
        if !crate::sys::executable(&ctx.path("/usr/local/bin/k3s-uninstall.sh")) {
            return Err(Problem::new("There's no /usr/local/bin/k3s-uninstall.sh, so k3s can't be removed here. Run again with --keep-k3s to keep it."));
        }
        if keep_storage {
            // Stopped first, so the files are as the services left them.
            ui.say(&format!("Stopping k3s and moving the volumes' files to {kept_dir}"));
            act(&[ctx.at("/usr/local/bin/k3s-killall.sh").as_str()]);
            if dry {
                ui.line(&format!("  would run: mv {STORAGE} {kept_dir}/storage"));
            } else {
                let kept = ctx.path(&kept_dir);
                std::fs::create_dir_all(&kept)
                    .and_then(|()| std::fs::rename(ctx.path(STORAGE), kept.join("storage")))
                    .map_err(|e| Problem::with(format!("Couldn't move {STORAGE} to {kept_dir}. Nothing more was removed. Check the disk, then run this again."), e.to_string()))?;
            }
        }
        ui.say("Uninstalling k3s");
        act(&[ctx.at("/usr/local/bin/k3s-uninstall.sh").as_str()]);
        for f in [
            "/etc/systemd/system/k3s.service.d/pyo-memory.conf",
            "/run/pyo-k3s.env",
            "/etc/rancher/k3s/config.yaml.d/50-pyo-memory.yaml",
            "/etc/rancher/k3s/config.yaml.d/40-pyo-tailnet.yaml",
            pyo_proto::system::TAILSCALED_DROP_IN,
        ] {
            rm(f);
        }
        act(&["systemctl", "daemon-reload"]);
        if ctx.path("/etc/systemd/system/pyo-zram.service").exists() {
            act(&["systemctl", "disable", "--now", "pyo-zram.service"]);
            rm("/etc/systemd/system/pyo-zram.service");
        }
        rm("/usr/local/lib/pyo-memory.sh");
        act(&["systemctl", "daemon-reload"]);
        if apparmor_ours {
            act(&["apparmor_parser", "-R", ctx.at(apparmor::FILE).as_str()]);
            rm(apparmor::FILE);
        }
        if crate::host::firewall::active(ctx) {
            // Highest number first: deleting one renumbers those after it.
            let numbered = ctx.run(&["ufw", "status", "numbered"]).text();
            let mut nums: Vec<u32> = numbered
                .lines()
                .filter(|l| l.trim_end().ends_with("# Pyo ingress") || l.trim_end().ends_with("# k3s over Tailscale"))
                .filter_map(|l| l.trim_start().strip_prefix('[')?.split(']').next()?.trim().parse().ok())
                .collect();
            nums.sort_unstable_by(|a, b| b.cmp(a));
            for n in nums {
                act(&["ufw", "--force", "delete", &n.to_string()]);
            }
        }
    } else if has_k3s {
        cluster_uninstall::run(
            ctx,
            Kube::K3s,
            cluster_uninstall::Ask { keep_data: !ask.purge, yes: true, dry_run: dry, with_pyo: true },
            &|| Some("yes".to_owned()),
        )?;
    }
    if foreign_kept {
        // The marker stays, so --remove-k3s can still remove k3s later.
        if let Ok(entries) = std::fs::read_dir(ctx.path("/etc/pyo")) {
            for e in entries.flatten() {
                if e.file_name() != "k3s-installed" {
                    rm(&format!("/etc/pyo/{}", e.file_name().to_string_lossy()));
                }
            }
        }
    } else {
        rm("/etc/pyo");
    }
    ui.line("");
    if foreign_kept {
        ui.line(&format!("These aren't Pyo's: {}", foreign_list.join(", ")));
        ui.line(&format!(
            "k3s {} kept. Run again with --remove-k3s to remove it anyway.",
            if dry { "would be" } else { "was" }
        ));
    }
    if dry {
        ui.line("Dry run done: nothing was changed.");
        return Ok(());
    }
    ui.ok_line("Pyo is uninstalled");
    if keep_storage {
        ui.line("Kept the volumes' files (Pyo's own database, registry and your volumes and databases) in:");
        ui.line(&format!("  {kept_dir}/storage"));
        ui.line(&format!("Delete them when you no longer need them: sudo rm -rf {kept_dir}"));
    }
    if !others.is_empty() {
        ui.line(&format!("Other servers of this cluster: {}. On each, run:", others.join(" ")));
        ui.line("  sudo /usr/local/bin/k3s-agent-uninstall.sh");
    }
    if on_tailnet {
        ui.line("This machine is still on your tailnet. You can remove it in the Tailscale admin console.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Kit;
    use serde_json::json;

    fn pyo_machine(k: &Kit) {
        k.tools.give(&["k3s"]);
        k.tools.says("k3s kubectl get", false, "");
        k.tools.says("k3s kubectl get namespace kube-system", true, "");
        k.tools.says("hostname", true, "pyo-1\n");
        k.write(K3S_MARKER, "k3s was installed by Pyo's install.sh.\n");
        k.write("/etc/systemd/system/pyo-connect.timer", "[Timer]\n");
        k.write("/usr/local/lib/pyo/addresses.sh", "#\n");
        k.write("/usr/local/bin/k3s-uninstall.sh", "#!/bin/sh\n");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(k.at("/usr/local/bin/k3s-uninstall.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let empty = r#"{"items":[]}"#;
        for what in [
            "namespaces",
            "secrets,configmaps -A -l owner=helm",
            "deployments,statefulsets,daemonsets,replicasets,jobs,cronjobs,pods -A",
            "persistentvolumeclaims -A",
            "persistentvolumes",
        ] {
            k.tools.says(&format!("k3s kubectl get {what} -o json"), true, empty);
        }
    }

    fn go(k: &Kit, ask: Ask) -> Result<(), String> {
        run(&k.ctx(), ask, &|| Some("yes".into())).map_err(|p| p.plain)
    }

    #[test]
    fn a_k3s_pyo_installed_goes_with_its_files_kept() {
        let k = Kit::new();
        pyo_machine(&k);
        k.write(&format!("{STORAGE}/pvc-1/data"), "kept");
        go(&k, Ask::default()).unwrap();
        assert!(k.tools.ran(&k.ctx().at("/usr/local/bin/k3s-uninstall.sh")));
        assert!(!k.at("/usr/local/lib/pyo").exists() && !k.at("/etc/pyo").exists());
        let kept = std::fs::read_dir(k.at("/var/lib/pyo-kept")).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read_to_string(kept.join("storage/pvc-1/data")).unwrap(), "kept");
        assert!(k.said().contains("Pyo is uninstalled"));
    }

    #[test]
    fn something_else_in_k3s_keeps_it() {
        let k = Kit::new();
        pyo_machine(&k);
        k.tools.says(
            "k3s kubectl get namespaces -o json",
            true,
            &json!({"items": [{"metadata": {"name": "shop"}}, {"metadata": {"name": "empty"}}, {"metadata": {"name": "pyo-system"}}]}).to_string(),
        );
        k.tools.says(
            "k3s kubectl get deployments,statefulsets,daemonsets,replicasets,jobs,cronjobs,pods -A -o json",
            true,
            &json!({"items": [{"kind": "Deployment", "metadata": {"name": "web", "namespace": "shop"}}, {"kind": "Deployment", "metadata": {"name": "coredns", "namespace": "kube-system"}}]}).to_string(),
        );
        let (f, e) = foreign(&k.ctx()).unwrap();
        assert_eq!((f, e), (vec!["namespace shop".to_owned()], vec!["namespace empty".to_owned()]));
        go(&k, Ask { yes: true, ..Ask::default() }).unwrap();
        assert!(!k.tools.ran(&k.ctx().at("/usr/local/bin/k3s-uninstall.sh")), "k3s stays");
        assert!(k.at(K3S_MARKER).exists(), "the marker stays for --remove-k3s");
        assert!(k.said().contains("These aren't Pyo's: namespace shop"));
    }

    #[test]
    fn a_dry_run_changes_nothing() {
        let k = Kit::new();
        pyo_machine(&k);
        go(&k, Ask { dry_run: true, ..Ask::default() }).unwrap();
        assert!(k.at("/usr/local/lib/pyo").exists() && k.at("/etc/pyo").exists());
        assert!(!k.tools.ran("systemctl disable"));
        assert!(k.said().contains("Dry run done: nothing was changed."));
    }

    #[test]
    fn a_k3s_that_was_here_before_isn_t_removed() {
        let k = Kit::new();
        pyo_machine(&k);
        std::fs::remove_file(k.at(K3S_MARKER)).unwrap();
        assert!(go(&k, Ask { remove_k3s: true, ..Ask::default() }).unwrap_err().contains("only removes a k3s that Pyo installed"));
        k.tools.says("k3s kubectl config view", true, "https://127.0.0.1:6443");
        go(&k, Ask { yes: true, ..Ask::default() }).unwrap();
        assert!(k.tools.ran("k3s kubectl -n pyo-system delete deployment pyo-agent"), "Pyo comes out of k3s");
        assert!(!k.tools.ran(&k.ctx().at("/usr/local/bin/k3s-uninstall.sh")));
    }

    #[test]
    fn nothing_here() {
        let k = Kit::new();
        go(&k, Ask::default()).unwrap();
        assert!(k.said().contains("Pyo isn't installed on this machine."));
    }
}
