//! `pyo-server uninstall` on a cluster: what `connect.sh --uninstall`
//! does. It deletes only what Pyo made, found by its names and labels: the
//! agent first (so nothing is put back), then projects and databases
//! (while their operators still run, for their finalizers), the system
//! bundles, Pyo Gateway, cert-manager (if Pyo installed it and nothing
//! else uses it), and the agent's roles. Other namespaces, CRDs and the
//! Gateway API stay. k3s itself always stays. With `--keep-data`, the
//! volumes in the namespaces it removes are set to Retain first: their
//! data stays on disk, listed at the end.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::{
    cmd::connect::{AUTO_UPDATE_FILE, INSTALL_URL_FILE, VERIFY_BIN, verify_remove},
    host::kube::{self, Kube},
    state,
    sys::{Ctx, Problem},
};

#[derive(Debug, Default, Clone)]
pub struct Ask {
    pub keep_data: bool,
    pub yes: bool,
    pub dry_run: bool,
    /// Pyo itself goes too (install.sh --uninstall on a k3s Pyo didn't
    /// install).
    pub with_pyo: bool,
}

struct Kept {
    pv: String,
    claim: String,
    policy: String,
    path: String,
    node: String,
}

struct Un<'c, 'a> {
    ctx: &'c Ctx<'a>,
    k: Kube,
    dry: bool,
}

impl Un<'_, '_> {
    /// A change: `--dry-run` only says it.
    fn act(&self, args: &[&str]) {
        if self.dry {
            self.ctx.ui.line(&format!("  would run: kubectl {}", args.join(" ")));
        } else {
            self.k.run(self.ctx, args);
        }
    }

    /// Waits until `get <args>` lists nothing, up to `secs`.
    fn gone(&self, secs: i64, args: &[&str]) -> bool {
        if self.dry {
            return true;
        }
        let mut a = vec!["get"];
        a.extend_from_slice(args);
        a.extend(["-o", "name"]);
        let until = self.ctx.clock.now() + secs;
        loop {
            if self.k.run(self.ctx, &a).text().is_empty() {
                return true;
            }
            if self.ctx.clock.now() >= until {
                return false;
            }
            self.ctx.clock.sleep(std::time::Duration::from_secs(3));
        }
    }

    /// Namespaces deleted, and waited for.
    fn del_ns(&self, names: &[String]) -> Result<(), Problem> {
        for ns in names {
            self.act(&["delete", "namespace", ns, "--ignore-not-found", "--wait=false"]);
        }
        for ns in names {
            if !self.gone(600, &["namespace", ns, "--ignore-not-found"]) {
                return Err(Problem::new(format!(
                    "Namespace {ns} is still being deleted after 10 minutes. Look at: kubectl get all -n {ns}. Run this again once it's gone. Nothing after it was removed yet."
                )));
            }
        }
        Ok(())
    }

    /// The outbound servers (pyo-agent's outbound), before their pods go:
    /// kept services no longer wait for them, and each server takes back
    /// its routes. Left behind, they'd hold for whatever gets a replica's
    /// address next.
    fn outbound_off(&self) {
        use pyo_proto::outbound::{LABEL, NAME, NS, OFF_KEY, STATUS_MARK, WAIT_CONTAINER};
        let ui = self.ctx.ui;
        let mut kept = false;
        for w in self.k.items(self.ctx, &["deployments,statefulsets,cronjobs", "-A"]) {
            let kind = w["kind"].as_str().unwrap_or("");
            let cron = kind == "CronJob";
            let template = if cron { &w["spec"]["jobTemplate"]["spec"]["template"] } else { &w["spec"]["template"] };
            if template["metadata"]["labels"][LABEL].is_null() {
                continue;
            }
            kept = true;
            let mut patch = json!({ "spec": { "template": {
                "metadata": { "labels": { LABEL: null } },
                "spec": { "initContainers": [{ "name": WAIT_CONTAINER, "$patch": "delete" }] },
            } } });
            if cron {
                patch = json!({ "spec": { "jobTemplate": patch } });
            }
            self.act(&["-n", kube::namespace(&w), "patch", kind, kube::name(&w), "-p", &patch.to_string()]);
        }
        if kept {
            ui.line("The outbound traffic of the kept services leaves from the servers they run on from now on.");
        }
        let off = json!({ "data": { OFF_KEY: "true" } }).to_string();
        self.act(&["-n", NS, "patch", "configmap", NAME, "--type=merge", "-p", &off]);
        if self.dry {
            return;
        }
        let label = format!("app.kubernetes.io/name={NAME}");
        let until = self.ctx.clock.now() + 300;
        let left = loop {
            let mut left = Vec::new();
            let mut wait = false;
            for p in self.k.items(self.ctx, &["-n", NS, "pods", "-l", &label]) {
                let ready = p["status"]["conditions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|c| c["type"] == "Ready" && c["status"] == "True");
                // A server that's off can't say, and isn't waited for.
                let clean = ready && {
                    let log = self.k.run(self.ctx, &["-n", NS, "logs", kube::name(&p), "--tail=200"]).text();
                    let last = log.lines().rev().find_map(|l| l.strip_prefix(STATUS_MARK));
                    last.and_then(|l| serde_json::from_str::<Value>(l).ok()).is_some_and(|s| s["clean"] == true)
                };
                if !clean {
                    left.push(p["spec"]["nodeName"].as_str().unwrap_or("?").to_owned());
                    wait |= ready;
                }
            }
            if !wait || self.ctx.clock.now() >= until {
                break left;
            }
            self.ctx.clock.sleep(std::time::Duration::from_secs(3));
        };
        if !left.is_empty() {
            ui.err_line(&format!("Couldn't clear the outbound routes on: {}. Restart those servers to clear them.", left.join(" ")));
        }
    }

    fn ours(&self, args: &[&str]) -> bool {
        self.k
            .json(self.ctx, args)
            .is_some_and(|v| kube::label(&v, "app.kubernetes.io/managed-by") == "pyo")
    }

    fn names(&self, args: &[&str]) -> Vec<String> {
        self.k
            .items(self.ctx, args)
            .iter()
            .map(|v| kube::name(v).to_owned())
            .filter(|n| !n.is_empty())
            .collect()
    }
}

/// Which tool reaches the cluster: `k3s kubectl` on its server, else
/// `kubectl` with `KUBECONFIG`.
pub fn which(ctx: &Ctx, kubeconfig: bool) -> Result<Kube, Problem> {
    if !kubeconfig && ctx.has("k3s") {
        return Ok(Kube::K3s);
    }
    if ctx.has("kubectl") {
        return Ok(Kube::Kubectl);
    }
    Err(Problem::new(
        "There's no k3s or kubectl on this machine. Run this on the cluster's first server.",
    ))
}

pub fn run(
    ctx: &Ctx,
    k: Kube,
    ask: Ask,
    confirm: &dyn Fn() -> Option<String>,
) -> Result<(), Problem> {
    let un = Un { ctx, k, dry: ask.dry_run };
    let ui = ctx.ui;
    if !k.has(ctx, &["namespace", "kube-system"]) {
        return Err(Problem::new(format!(
            "Can't reach the cluster with {}. Check that it runs, then run this again.",
            match k {
                Kube::K3s => "k3s kubectl",
                Kube::Kubectl => "kubectl",
            }
        )));
    }
    let server = k
        .run(ctx, &["config", "view", "--minify", "-o", "jsonpath={.clusters[0].cluster.server}"])
        .text();
    let pyo_here = k.has(ctx, &["-n", "pyo-system", "deployment", "pyo"]);
    if pyo_here && !ask.with_pyo {
        ui.err_line("This cluster runs Pyo itself. To remove Pyo from this machine, run:");
        ui.err_line("  curl -fsSL https://pyo.dev/install.sh | bash -s -- --uninstall");
        return Err(Problem::new("Pyo itself runs here, so this removes nothing. Use the command above."));
    }
    // What's here.
    let projects: Vec<String> = un
        .names(&["namespace", "-l", "pyo.dev/managed=true"])
        .into_iter()
        .filter(|n| n != "pyo-system")
        .collect();
    let mut bundles: Vec<(String, String)> = Vec::new();
    for ns in k.items(ctx, &["namespace", "-l", "pyo.dev/bundle"]) {
        let (id, name) = (kube::label(&ns, "pyo.dev/bundle"), kube::name(&ns));
        if id.is_empty()
            || name.is_empty()
            || matches!(name, "default" | "pyo-system" | "pyo-gateway" | "cert-manager")
            || name.starts_with("kube-")
        {
            continue;
        }
        bundles.push((id.to_owned(), name.to_owned()));
    }
    let dbs = if k.has(ctx, &["crd", "databases.pyo.dev"]) {
        k.items(ctx, &["databases.pyo.dev", "-A"]).len()
    } else {
        0
    };
    let keep_db_system = ask.keep_data && bundles.iter().any(|(id, _)| id == "databases");
    let gateway_chart = un.ours(&["-n", "kube-system", "helmchart.helm.cattle.io", "envoy-gateway"]);
    let cm_chart = un.ours(&["-n", "kube-system", "helmchart.helm.cattle.io", "cert-manager"]);
    let mut removed: BTreeSet<String> =
        ["pyo-system", "pyo-gateway", "cert-manager"].map(str::to_owned).into();
    for (id, ns) in &bundles {
        if !(keep_db_system && id == "databases") {
            removed.insert(ns.clone());
        }
    }
    if !ask.keep_data {
        removed.extend(projects.iter().cloned());
    }
    // cert-manager stays when something else uses it.
    let cm_users: Vec<String> = if cm_chart {
        k.items(ctx, &["certificates.cert-manager.io,issuers.cert-manager.io", "-A"])
            .iter()
            .map(|v| kube::namespace(v).to_owned())
            .filter(|ns| !ns.is_empty() && !removed.contains(ns))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };
    let remove_cm = cm_chart && !keep_db_system && cm_users.is_empty();
    let pvs = k.items(ctx, &["pv"]);
    let path_of = |pv: &Value| {
        pv["spec"]["local"]["path"]
            .as_str()
            .or(pv["spec"]["hostPath"]["path"].as_str())
            .unwrap_or("")
            .to_owned()
    };
    let retain: Vec<Kept> = if ask.keep_data {
        pvs.iter()
            .filter_map(|pv| {
                let claim = &pv["spec"]["claimRef"];
                let ns = claim["namespace"].as_str().unwrap_or("");
                (!ns.is_empty() && removed.contains(ns)).then(|| Kept {
                    pv: kube::name(pv).to_owned(),
                    claim: format!("{ns}/{}", claim["name"].as_str().unwrap_or("")),
                    policy: pv["spec"]["persistentVolumeReclaimPolicy"].as_str().unwrap_or("").to_owned(),
                    path: path_of(pv),
                    node: pv["spec"]["nodeAffinity"]["required"]["nodeSelectorTerms"][0]["matchExpressions"][0]["values"][0]
                        .as_str()
                        .unwrap_or("")
                        .to_owned(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let verify_here = k == Kube::K3s && ctx.path(VERIFY_BIN).exists();
    let has_gateway = k.has(ctx, &["namespace", "pyo-gateway"]);

    ui.line(&format!(
        "This removes Pyo from the cluster at {}:",
        if server.is_empty() { "?" } else { &server }
    ));
    ui.line("  - the Pyo agent, its roles and admission policy (namespace pyo-system)");
    if verify_here {
        ui.line("  - automatic updates on this server");
    }
    if pyo_here {
        ui.line("  - Pyo itself, with its own database, registry and backup store (pyo-system)");
    }
    if has_gateway {
        ui.line(&format!(
            "  - Pyo Gateway (namespace pyo-gateway{})",
            if gateway_chart { ", Envoy Gateway" } else { "" }
        ));
    }
    for (id, ns) in &bundles {
        if !(keep_db_system && id == "databases") {
            ui.line(&format!("  - the {id} system (namespace {ns})"));
        }
    }
    if remove_cm {
        ui.line("  - cert-manager (namespace cert-manager), which Pyo installed");
    }
    if !ask.keep_data && !projects.is_empty() {
        ui.line(&format!(
            "  - ALL PROJECT DATA: {} namespace(s) with their services, volumes and {dbs} database(s):",
            projects.len()
        ));
        ui.line(&format!("      {}", projects.join(" ")));
    }
    let mut kept = Vec::new();
    if ask.keep_data && !projects.is_empty() {
        kept.push(format!(
            "project namespaces, with their services, volumes and {dbs} database(s): {}",
            projects.join(" ")
        ));
    }
    if keep_db_system {
        kept.push("the databases system that runs them (pyo-databases), and cert-manager".to_owned());
    }
    if !cm_users.is_empty() && !keep_db_system {
        kept.push(format!("cert-manager, which these namespaces use: {}", cm_users.join(" ")));
    }
    if !kept.is_empty() {
        ui.line("Kept:");
        for l in &kept {
            ui.line(&format!("  - {l}"));
        }
    }
    let disk = |r: &Kept| {
        format!(
            "{}: PersistentVolume {}{}{}",
            r.claim,
            r.pv,
            if r.path.is_empty() { String::new() } else { format!(", {}", r.path) },
            if r.node.is_empty() { String::new() } else { format!(" on {}", r.node) }
        )
    };
    if !retain.is_empty() {
        ui.line("Kept on the servers' disks, with their volumes (set to Retain), the data of:");
        for r in &retain {
            ui.line(&format!("  - {}", disk(r)));
        }
    }
    if !ask.keep_data && !projects.is_empty() {
        ui.line("");
        ui.line("Deleted data can't be brought back. Back it up first: https://pyo.dev/docs/uninstall");
    }
    ui.line("");
    if ask.dry_run {
        ui.line("Dry run: nothing is changed.");
    } else if !ask.yes {
        match confirm() {
            None => {
                return Err(Problem::new("Run again with --yes to remove it without asking."));
            }
            Some(a) if a.trim() == "yes" => {}
            Some(_) => return Err(Problem::new("Nothing was changed.")),
        }
    }

    // 0. Kept volumes: Retain, so deleting their claims keeps their data.
    for r in &retain {
        if r.policy != "Retain" {
            un.act(&["patch", "pv", &r.pv, "--type=merge", "-p", r#"{"spec":{"persistentVolumeReclaimPolicy":"Retain"}}"#]);
        }
    }
    // 1. Automatic updates on this server, then the agent, so it stops
    // putting things back, and its admission policy.
    if verify_here {
        if ask.dry_run {
            ui.line("  would remove automatic updates from this server");
        } else {
            ui.line("Removing automatic updates…");
            if !verify_remove(ctx) {
                ui.err_line("Automatic updates couldn't be removed from this server.");
            }
        }
    }
    if k == Kube::K3s && !ask.dry_run {
        let _ = std::fs::remove_file(ctx.path(AUTO_UPDATE_FILE));
        let _ = std::fs::remove_file(ctx.path(INSTALL_URL_FILE));
    }
    ui.line("Stopping the Pyo agent…");
    un.act(&["-n", "pyo-system", "delete", "deployment", "pyo-agent", "--ignore-not-found", "--wait=true", "--timeout=120s"]);
    un.act(&["delete", "validatingadmissionpolicybinding,validatingadmissionpolicy", "-l", "app.kubernetes.io/part-of=pyo-agent", "--ignore-not-found"]);
    // 2. Projects and databases; or, keeping them, only the agent's
    // bindings in them.
    if !ask.keep_data {
        if dbs > 0 {
            ui.line(&format!("Deleting {dbs} database(s)…"));
            un.act(&["delete", "databases.pyo.dev", "--all", "-A", "--wait=false"]);
            if !un.gone(600, &["databases.pyo.dev", "-A"]) {
                ui.err_line("Some databases are still being deleted. Carrying on with their namespaces.");
            }
        }
        if !projects.is_empty() {
            ui.line(&format!("Deleting {} project namespace(s)…", projects.len()));
            un.del_ns(&projects)?;
        }
    } else {
        for ns in &projects {
            let role = k
                .run(ctx, &["-n", ns, "get", "rolebinding", "pyo-agent", "-o", "jsonpath={.roleRef.name}"])
                .text();
            if role == "pyo-agent-write" {
                un.act(&["-n", ns, "delete", "rolebinding", "pyo-agent", "--ignore-not-found"]);
            }
        }
    }
    // 3. System bundles: their webhooks, bindings, namespace, then CRDs
    // and cluster roles (all labelled pyo.dev/bundle=<id>).
    for (id, ns) in &bundles {
        if keep_db_system && id == "databases" {
            continue;
        }
        ui.line(&format!("Removing the {id} system ({ns})…"));
        if id == pyo_proto::bundles::OUTBOUND_ID {
            un.outbound_off();
        }
        let label = format!("pyo.dev/bundle={id}");
        un.act(&["delete", "validatingwebhookconfiguration,mutatingwebhookconfiguration", "-l", &label, "--ignore-not-found"]);
        un.act(&["delete", "validatingadmissionpolicybinding,validatingadmissionpolicy", "-l", &label, "--ignore-not-found"]);
        un.act(&["delete", "rolebinding", "-A", "-l", &label, "--ignore-not-found"]);
        un.del_ns(std::slice::from_ref(ns))?;
        un.act(&["delete", "crd", "-l", &label, "--ignore-not-found"]);
        un.act(&["delete", "clusterrolebinding,clusterrole", "-l", &label, "--ignore-not-found"]);
    }
    // 4. Pyo Gateway: its routes and Gateways, its class, then Envoy
    // Gateway itself and its CRDs.
    if has_gateway {
        ui.line("Removing Pyo Gateway…");
        let gw = k.has(ctx, &["crd", "gateways.gateway.networking.k8s.io"]);
        if gw {
            un.act(&["-n", "pyo-gateway", "delete", "gateways.gateway.networking.k8s.io,httproutes.gateway.networking.k8s.io", "--all", "--ignore-not-found", "--wait=false"]);
        }
        for kind in ["tcproutes", "udproutes"] {
            if k.has(ctx, &["crd", &format!("{kind}.gateway.networking.k8s.io")]) {
                un.act(&["-n", "pyo-gateway", "delete", &format!("{kind}.gateway.networking.k8s.io"), "--all", "--ignore-not-found", "--wait=false"]);
            }
        }
        if gw {
            un.gone(120, &["-n", "pyo-gateway", "gateways.gateway.networking.k8s.io"]);
        }
    }
    if un.ours(&["gatewayclass.gateway.networking.k8s.io", "pyo"]) {
        un.act(&["delete", "gatewayclass.gateway.networking.k8s.io", "pyo", "--ignore-not-found", "--wait=false"]);
        if !un.gone(60, &["gatewayclass.gateway.networking.k8s.io", "pyo", "--ignore-not-found"]) {
            un.act(&["patch", "gatewayclass.gateway.networking.k8s.io", "pyo", "--type=merge", "-p", r#"{"metadata":{"finalizers":null}}"#]);
        }
    }
    if gateway_chart {
        un.act(&["-n", "kube-system", "delete", "helmchart.helm.cattle.io", "envoy-gateway", "--ignore-not-found", "--wait=false"]);
        if !un.gone(300, &["-n", "kube-system", "helmchart.helm.cattle.io", "envoy-gateway", "--ignore-not-found"]) {
            ui.err_line("Envoy Gateway's chart is still being removed. Carrying on.");
        }
    }
    if k.has(ctx, &["namespace", "pyo-gateway"]) || (has_gateway && ask.dry_run) {
        un.del_ns(&["pyo-gateway".to_owned()])?;
    }
    // Its CRDs, unless another Envoy Gateway runs here. The Gateway API
    // stays.
    if gateway_chart {
        let other = k
            .items(ctx, &["deployment", "-A", "-l", "control-plane=envoy-gateway"])
            .iter()
            .any(|d| kube::namespace(d) != "pyo-gateway");
        if !other {
            let crds: Vec<String> = un
                .names(&["crd"])
                .into_iter()
                .filter(|n| n.ends_with(".gateway.envoyproxy.io"))
                .collect();
            if !crds.is_empty() {
                let mut args = vec!["delete", "crd"];
                args.extend(crds.iter().map(String::as_str));
                args.push("--ignore-not-found");
                un.act(&args);
            }
        }
    }
    // 5. cert-manager: Pyo's issuers; cert-manager itself if Pyo
    // installed it and nothing else uses it.
    un.act(&["delete", "clusterissuer.cert-manager.io", "-l", "app.kubernetes.io/managed-by=pyo", "--ignore-not-found"]);
    if remove_cm {
        ui.line("Removing cert-manager…");
        un.act(&["-n", "kube-system", "delete", "helmchart.helm.cattle.io", "cert-manager", "--ignore-not-found", "--wait=false"]);
        if !un.gone(300, &["-n", "kube-system", "helmchart.helm.cattle.io", "cert-manager", "--ignore-not-found"]) {
            ui.err_line("cert-manager's chart is still being removed. Carrying on.");
        }
        if k.has(ctx, &["namespace", "cert-manager"]) {
            un.del_ns(&["cert-manager".to_owned()])?;
        }
        un.act(&["delete", "crd", "-l", "app.kubernetes.io/instance=cert-manager,app.kubernetes.io/name=cert-manager", "--ignore-not-found"]);
    }
    // 6. kube-system: join tokens, the GPU device plugin, the CoreDNS
    // budget, the agent's role there. Then its cluster roles, and
    // pyo-system.
    ui.line("Removing the agent's roles…");
    un.act(&["-n", "kube-system", "delete", "secret,daemonset,poddisruptionbudget,rolebinding,role", "-l", "app.kubernetes.io/managed-by=pyo", "--ignore-not-found"]);
    un.act(&["delete", "clusterrolebinding,clusterrole", "-l", "app.kubernetes.io/part-of=pyo-agent", "--ignore-not-found"]);
    un.del_ns(&["pyo-system".to_owned()])?;
    // 7. Volumes left Released by what was deleted, but those kept.
    let mut kept_pv = Vec::new();
    for pv in k.items(ctx, &["pv"]) {
        let name = kube::name(&pv).to_owned();
        let ns = pv["spec"]["claimRef"]["namespace"].as_str().unwrap_or("");
        if pv["status"]["phase"] != "Released" || !removed.contains(ns) || retain.iter().any(|r| r.pv == name) {
            continue;
        }
        un.act(&["delete", "pv", &name, "--ignore-not-found"]);
        if pv["spec"]["persistentVolumeReclaimPolicy"] == "Retain" {
            let path = path_of(&pv);
            kept_pv.push(if path.is_empty() { name } else { format!("{name} ({path})") });
        }
    }
    ui.line("");
    if ask.dry_run {
        ui.line("Dry run done: nothing was changed.");
    } else {
        // On the server: it isn't one of Pyo's servers any more.
        if k == Kube::K3s {
            let _ = std::fs::remove_dir_all(ctx.path(state::DIR));
            let _ = std::fs::remove_dir(ctx.path("/etc/pyo"));
        }
        ui.ok_line("Removed Pyo from this cluster. The cluster and everything else in it stay.");
    }
    if !kept_pv.is_empty() {
        ui.line("These volumes kept their data on the server's disk (Retain). Delete it there when you're done:");
        for p in &kept_pv {
            ui.line(&format!("  {p}"));
        }
    }
    if ask.keep_data && !projects.is_empty() {
        ui.line(&format!(
            "Kept: {}. To delete one later: kubectl delete namespace <name>",
            projects.join(" ")
        ));
    }
    if !retain.is_empty() && !ask.dry_run {
        let tool = if k == Kube::K3s { "sudo k3s kubectl" } else { "kubectl" };
        ui.line("These volumes' data was kept on the servers' disks:");
        for r in &retain {
            ui.line(&format!("  {}", disk(r)));
        }
        let names: Vec<&str> = retain.iter().map(|r| r.pv.as_str()).collect();
        ui.line(&format!("To delete it later: {tool} delete pv {}", names.join(" ")));
        ui.line("then, on each server, remove its directory: sudo rm -rf <path above>");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Kit;

    fn cluster(k: &Kit) {
        k.tools.give(&["k3s"]);
        k.tools.says("k3s kubectl get", false, "");
        k.tools.says("k3s kubectl get namespace kube-system", true, "");
        k.tools.says("k3s kubectl config view", true, "https://127.0.0.1:6443");
        k.tools.says(
            "k3s kubectl get namespace -l pyo.dev/managed=true -o json",
            true,
            r#"{"items":[{"metadata":{"name":"pyo-system"}},{"metadata":{"name":"shop-prod"}}]}"#,
        );
        k.tools.says(
            "k3s kubectl get namespace -l pyo.dev/bundle -o json",
            true,
            r#"{"items":[{"metadata":{"name":"pyo-databases","labels":{"pyo.dev/bundle":"databases"}}},{"metadata":{"name":"kube-system","labels":{"pyo.dev/bundle":"x"}}}]}"#,
        );
        k.tools.says("k3s kubectl get namespace pyo-gateway", true, "");
    }

    fn go(k: &Kit, ask: Ask, answer: Option<&str>) -> Result<(), String> {
        let a = answer.map(str::to_owned);
        run(&k.ctx(), Kube::K3s, ask, &move || a.clone()).map_err(|p| p.plain)
    }

    #[test]
    fn it_says_what_goes_and_asks() {
        let k = Kit::new();
        cluster(&k);
        assert_eq!(go(&k, Ask::default(), Some("no")).unwrap_err(), "Nothing was changed.");
        let said = k.said();
        assert!(said.contains("This removes Pyo from the cluster at https://127.0.0.1:6443:"), "{said}");
        assert!(said.contains("  - the databases system (namespace pyo-databases)"));
        assert!(!said.contains("the x system"), "kube-* namespaces aren't bundles'");
        assert!(said.contains("ALL PROJECT DATA: 1 namespace(s)") && said.contains("shop-prod"));
        assert!(!k.tools.ran("k3s kubectl -n pyo-system delete"), "nothing was deleted");
        assert!(go(&k, Ask::default(), None).unwrap_err().contains("--yes"));
    }

    #[test]
    fn a_dry_run_changes_nothing() {
        let k = Kit::new();
        cluster(&k);
        go(&k, Ask { dry_run: true, ..Ask::default() }, None).unwrap();
        assert!(k.said().contains("  would run: kubectl -n pyo-system delete deployment pyo-agent"));
        assert!(k.said().contains("Dry run done: nothing was changed."));
        assert!(!k.tools.ran("k3s kubectl delete") && !k.tools.ran("k3s kubectl -n pyo-system delete"));
    }

    #[test]
    fn everything_in_order() {
        let k = Kit::new();
        cluster(&k);
        k.write(VERIFY_BIN, "v");
        k.write(AUTO_UPDATE_FILE, "on\n");
        k.write(&format!("{}/state.json", crate::state::DIR), r#"{"kind":"cluster"}"#);
        go(&k, Ask { yes: true, ..Ask::default() }, None).unwrap();
        let log = k.tools.log();
        let at = |s: &str| log.find(s).unwrap_or_else(|| panic!("{s} not run:\n{log}"));
        assert!(at("pyo-verify uninstall") < at("delete deployment pyo-agent"));
        assert!(at("delete deployment pyo-agent") < at("delete namespace shop-prod"));
        assert!(at("delete namespace shop-prod") < at("delete namespace pyo-databases"));
        assert!(at("delete namespace pyo-databases") < at("delete namespace pyo-gateway"));
        assert!(at("delete namespace pyo-gateway") < at("delete namespace pyo-system"));
        assert!(!k.at(AUTO_UPDATE_FILE).exists());
        assert!(!k.at(crate::state::DIR).exists(), "status no longer calls it a cluster");
        assert!(k.said().contains("Removed Pyo from this cluster."));
    }

    #[test]
    fn keeping_data_keeps_projects_and_their_volumes() {
        let k = Kit::new();
        cluster(&k);
        k.tools.says(
            "k3s kubectl get pv -o json",
            true,
            r#"{"items":[{"metadata":{"name":"pv-1"},"spec":{"claimRef":{"namespace":"pyo-databases","name":"data"},"persistentVolumeReclaimPolicy":"Delete","local":{"path":"/var/lib/pyo/pv-1"}}}]}"#,
        );
        go(&k, Ask { yes: true, keep_data: true, ..Ask::default() }, None).unwrap();
        assert!(!k.tools.ran("k3s kubectl delete namespace shop-prod"));
        assert!(!k.tools.ran("k3s kubectl delete namespace pyo-databases"), "the databases system stays");
        assert!(!k.tools.ran("k3s kubectl patch pv pv-1"), "pyo-databases stays, so its volume isn't touched");
        assert!(k.said().contains("Kept: shop-prod."));
    }

    /// The servers' routes go before the pods that know them, and a kept
    /// service doesn't wait for those pods any more.
    #[test]
    fn the_outbound_routes_go_first() {
        let k = Kit::new();
        cluster(&k);
        k.tools.says(
            "k3s kubectl get namespace -l pyo.dev/bundle -o json",
            true,
            r#"{"items":[{"metadata":{"name":"pyo-outbound","labels":{"pyo.dev/bundle":"outbound"}}}]}"#,
        );
        k.tools.says(
            "k3s kubectl get deployments,statefulsets,cronjobs -A -o json",
            true,
            r#"{"items":[
                {"kind":"Deployment","metadata":{"name":"web","namespace":"shop-prod"},"spec":{"template":{"metadata":{"labels":{"pyo/outbound":"svc_a"}}}}},
                {"kind":"CronJob","metadata":{"name":"web-daily","namespace":"shop-prod"},"spec":{"jobTemplate":{"spec":{"template":{"metadata":{"labels":{"pyo/outbound":"svc_a"}}}}}}},
                {"kind":"Deployment","metadata":{"name":"other","namespace":"shop-prod"},"spec":{"template":{"metadata":{"labels":{}}}}}]}"#,
        );
        let pod = |name: &str, node: &str, ready: &str| {
            json!({ "metadata": { "name": name }, "spec": { "nodeName": node }, "status": { "conditions": [{ "type": "Ready", "status": ready }] } })
        };
        k.tools.says(
            "k3s kubectl get -n pyo-outbound pods -l app.kubernetes.io/name=pyo-outbound -o json",
            true,
            &json!({ "items": [pod("o-1", "server-1", "True"), pod("o-2", "server-2", "False")] }).to_string(),
        );
        k.tools.says(
            "k3s kubectl -n pyo-outbound logs o-1",
            true,
            "pyoOutbound {\"services\":{},\"clean\":false}\npyoOutbound {\"services\":{},\"clean\":true}\n",
        );
        go(&k, Ask { yes: true, keep_data: true, ..Ask::default() }, None).unwrap();
        let log = k.tools.log();
        let at = |s: &str| log.find(s).unwrap_or_else(|| panic!("{s} not run:\n{log}"));
        assert!(at("-n shop-prod patch Deployment web ") < at("-n pyo-outbound patch configmap pyo-outbound"));
        assert!(at("-n pyo-outbound patch configmap pyo-outbound") < at("delete namespace pyo-outbound"));
        assert!(log.contains("patch CronJob web-daily") && !log.contains("patch Deployment other"));
        assert!(k.said().contains("Couldn't clear the outbound routes on: server-2. Restart those servers"));
    }

    #[test]
    fn pyo_s_own_cluster_is_refused() {
        let k = Kit::new();
        cluster(&k);
        k.tools.says("k3s kubectl get -n pyo-system deployment pyo", true, "");
        assert!(go(&k, Ask { yes: true, ..Ask::default() }, None).unwrap_err().contains("Pyo itself runs here"));
        assert!(k.said().contains("install.sh | bash -s -- --uninstall"));
    }
}
