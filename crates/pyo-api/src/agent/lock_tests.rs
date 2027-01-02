//! Deployments, the agent's reports and other changes at the same time:
//! none of them waits for one that waits for it (Postgres would end one of
//! the two, an internal error).
//! DATABASE_URL=… cargo test -p pyo-api -- --ignored agent::lock_tests

use pyo_proto::{DeploymentProgress, ServerReport};
use sqlx::PgPool;

use super::*;
use crate::{auth::User, deploy, ids::new_id, teamsec_tests::run_big};

/// A cluster with two running services: `web`, and `api` on a path of its
/// hostname.
#[derive(Clone)]
struct T {
    s: AppState,
    user: User,
    team: String,
    cluster: String,
    web: String,
    api: String,
}

/// Long enough for a task to reach the row it waits for.
async fn a_moment() {
    tokio::time::sleep(Duration::from_millis(500)).await;
}

fn no_error<V>(r: ApiResult<V>) -> V {
    r.map_err(|e| e.message).unwrap()
}

impl T {
    async fn new() -> Self {
        let db = PgPool::connect(&std::env::var("DATABASE_URL").expect("DATABASE_URL")).await.unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(db.clone(), crate::vault::Provider::from_env()));
        let run = new_id("t");
        let id = |kind: &str| format!("{kind}_{run}");
        let (user, team, cluster, project) = (id("usr"), id("team"), id("cl"), id("prj"));
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $1 || '@lock.test', 'ci', '')").bind(&user).execute(&db).await.unwrap();
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)").bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $3 || '@lock.test', 'owner', 'active')")
            .bind(id("mem")).bind(&team).bind(&user).execute(&db).await.unwrap();
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at, capabilities) VALUES ($1, $2, $1, $1, 'connected', now(), '{\"gatewayRules\": 3, \"gatewaySettings\": true}')")
            .bind(&cluster).bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.cluster_bundles (cluster_id, bundle, version, state, objects) VALUES ($1, 'outbound', '1', 'applied', '[]')").bind(&cluster).execute(&db).await.unwrap();
        let namespace = project.replace('_', "-");
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)").bind(&project).bind(&team).bind(&namespace).execute(&db).await.unwrap();
        // `api` sorts first.
        let (web, api) = (id("svc_w"), id("svc_a"));
        for (svc, name, path) in [(&web, "web", None), (&api, "api", Some("/api"))] {
            let spec = json!({
                "name": name, "workloadKind": "Deployment", "replicas": 1,
                "source": { "type": "image", "image": "ghcr.io/acme/web", "reference": "v1" },
                "ports": [{ "name": "http", "containerPort": 8080, "protocol": "HTTP", "exposure": "http" }],
                "domains": [{ "id": format!("dom_{name}"), "hostname": format!("{namespace}.example.com"), "path": path, "portName": "http", "tlsMode": "auto" }],
                "env": [], "resources": {}, "healthCheck": { "type": "none" },
            });
            let live = format!("dpl_{svc}");
            let made = no_error(deploy::build_spec(&live, svc, &project, &namespace, &spec, &[]));
            q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, $5, $6, 'running')")
                .bind(svc).bind(&team).bind(&project).bind(&cluster).bind(name).bind(&spec).execute(&db).await.unwrap();
            q("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'succeeded', '{}', $6)")
                .bind(&live).bind(&team).bind(&project).bind(svc).bind(&cluster).bind(serde_json::to_value(&made).unwrap()).execute(&db).await.unwrap();
            q("UPDATE pyo.services SET current_deployment_id = $2 WHERE id = $1").bind(svc).bind(&live).execute(&db).await.unwrap();
        }
        T {
            s: crate::sandbox::e2e::test_state(db),
            user: User { id: user.clone(), name: "ci".into(), email: format!("{user}@lock.test"), timezone: "UTC".into(), is_admin: false, must_set_up: false, key: None },
            team,
            cluster,
            web,
            api,
        }
    }

    async fn done(self) {
        sqlx::query("DELETE FROM pyo.teams WHERE id = $1").bind(&self.team).execute(&self.s.db).await.unwrap();
        sqlx::query("DELETE FROM pyo.users WHERE id = $1").bind(&self.user.id).execute(&self.s.db).await.unwrap();
    }

    async fn heartbeat(self) -> ApiResult<()> {
        let services = [&self.web, &self.api].map(|id| {
            serde_json::from_value(json!({
                "serviceId": id, "desired": 1, "readyReplicas": 1, "restarts": 7, "cpuMillis": 0.0, "memoryMi": 0.0,
            }))
            .unwrap()
        });
        let hb = Heartbeat {
            protocol: PROTOCOL_VERSION,
            agent_version: "0.58.0".into(),
            services: services.into(),
            bundles: vec![serde_json::from_value(json!({ "id": "outbound", "version": "1" })).unwrap()],
            ..Default::default()
        };
        let cluster = AgentCluster { id: self.cluster, team_id: self.team };
        super::heartbeat(State(self.s), cluster, axum::http::HeaderMap::new(), Json(hb)).await.map(|_| ())
    }

    async fn deploy(self, service: String, id: String) -> ApiResult<()> {
        let mut tx = self.s.db.begin().await?;
        let req = deploy::DeployRequest {
            deployment_id: &id,
            service_id: &service,
            trigger: "manual",
            actor: "ci",
            rollback_of: None,
            retry_of: None,
            promote: None,
            commit: None,
            upload: None,
            reference: None,
        };
        deploy::create(&mut tx, req).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn report(self, deployment: String, status: &'static str) -> ApiResult<()> {
        let p = DeploymentProgress { status: status.into(), ..Default::default() };
        deploy::apply_progress(&self.s, &self.cluster, &deployment, p).await
    }

    async fn restarts(&self, service: &str) -> Value {
        sqlx::query_scalar("SELECT coalesce(runtime->'restarts', 'null') FROM pyo.services WHERE id = $1").bind(service).fetch_one(&self.s.db).await.unwrap()
    }

    async fn hold(&self, service: &str) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.s.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM pyo.services WHERE id = $1 FOR UPDATE").bind(service).execute(&mut *tx).await.unwrap();
        tx
    }
}

/// A deployment is made, and its end reported (with a firewall that changed
/// meanwhile, so it's sent again), while a heartbeat is halfway.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_deployment_doesnt_wait_for_a_heartbeat() {
    run_big(async {
        let t = T::new().await;
        let dep = new_id("dpl");
        for step in ["create", "report"] {
            let mut halfway = t.s.db.begin().await.unwrap();
            sqlx::query("SELECT 1 FROM pyo.cluster_bundles WHERE cluster_id = $1 FOR UPDATE").bind(&t.cluster).execute(&mut *halfway).await.unwrap();
            let beating = tokio::spawn(t.clone().heartbeat());
            a_moment().await;
            let change = if step == "create" {
                tokio::spawn(t.clone().deploy(t.web.clone(), dep.clone()))
            } else {
                sqlx::query("INSERT INTO pyo.firewall_rules (id, team_id, service_id, action, sources) VALUES ($1, $2, $3, 'block', '{203.0.113.1/32}')")
                    .bind(new_id("fwr")).bind(&t.team).bind(&t.web).execute(&t.s.db).await.unwrap();
                tokio::spawn(t.clone().report(dep.clone(), "succeeded"))
            };
            a_moment().await;
            let waited = !change.is_finished();
            assert!(!beating.is_finished());
            halfway.commit().await.unwrap();
            no_error(change.await.unwrap());
            no_error(beating.await.unwrap());
            assert!(!waited, "{step} waited for the heartbeat");
        }
        assert_eq!(t.restarts(&t.web).await, 7, "the heartbeat's numbers");
        t.done().await;
    });
}

/// A service's domains change, which changes the other service on its
/// hostname too, and a heartbeat has both.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_heartbeat_leaves_out_a_service_thats_changing() {
    run_big(async {
        let t = T::new().await;
        let mut change = t.hold(&t.web).await;
        let beating = tokio::spawn(t.clone().heartbeat());
        a_moment().await;
        no_error(crate::routes::changed(&mut change, &t.web, true).await);
        no_error(beating.await.unwrap());
        assert_eq!((t.restarts(&t.web).await, t.restarts(&t.api).await), (json!(0), json!(7)));
        change.commit().await.unwrap();
        // The next one has it.
        no_error(t.clone().heartbeat().await);
        assert_eq!(t.restarts(&t.web).await, 7);
        t.done().await;
    });
}

/// A service is deleted, which cancels its deployment, as the agent says
/// how that one ended.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_report_waits_for_its_service_first() {
    run_big(async {
        let t = T::new().await;
        let dep = new_id("dpl");
        no_error(t.clone().deploy(t.web.clone(), dep.clone()).await);
        let mut delete = t.hold(&t.web).await;
        let report = tokio::spawn(t.clone().report(dep.clone(), "succeeded"));
        a_moment().await;
        sqlx::query("UPDATE pyo.deployments SET status = 'cancelled' WHERE id = $1").bind(&dep).execute(&mut *delete).await.unwrap();
        delete.commit().await.unwrap();
        no_error(report.await.unwrap());
        t.done().await;
    });
}

/// The new version of a service's split is up, as the agent answers a
/// routes sync of the service (`routes_synced` looks at its split).
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_new_versions_report_waits_for_the_service_its_of() {
    run_big(async {
        let t = T::new().await;
        sqlx::query("UPDATE pyo.services SET preview_of = $2, split = '{\"state\": \"running\", \"percent\": 10}' WHERE id = $1").bind(&t.api).bind(&t.web).execute(&t.s.db).await.unwrap();
        let dep = new_id("dpl");
        no_error(t.clone().deploy(t.api.clone(), dep.clone()).await);
        let mut synced = t.hold(&t.web).await;
        let report = tokio::spawn(t.clone().report(dep.clone(), "succeeded"));
        a_moment().await;
        assert_eq!(crate::splits::of(&mut synced, &t.web).await.unwrap().unwrap().id, t.api);
        synced.commit().await.unwrap();
        no_error(report.await.unwrap());
        t.done().await;
    });
}

/// The Gateway section's settings are saved as a deployment is made.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_command_goes_in_while_the_gateway_settings_change() {
    run_big(async {
        let t = T::new().await;
        let mut change = t.hold(&t.web).await;
        let (s, user, op) = (t.s.clone(), t.user.clone(), json!({ "op": "setClusterGateway", "clusterId": t.cluster, "requestTimeout": 120 }));
        let saving = tokio::spawn(async move { crate::ops::run_json(&s, &user, op).await });
        a_moment().await;
        assert!(!saving.is_finished(), "it waits for the service");
        no_error(deploy::enqueue(&mut change, &t.cluster, pyo_proto::Command::MoveSiteFiles {}).await);
        change.commit().await.unwrap();
        no_error(saving.await.unwrap());
        t.done().await;
    });
}

/// Tailnet goes off for a cluster as the service's outbound server changes:
/// that takes the service, then its previews (`api`, first by name), and
/// sends a command.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn traffic_paths_change_a_service_before_its_previews() {
    run_big(async {
        let t = T::new().await;
        sqlx::query("UPDATE pyo.services SET spec = jsonb_set(spec, '{domains,0,hostname}', to_jsonb(name || '.tail1234.ts.net')), preview_of = CASE WHEN id = $2 THEN $1 END WHERE id IN ($1, $2)")
            .bind(&t.web).bind(&t.api).execute(&t.s.db).await.unwrap();
        let mut change = t.hold(&t.web).await;
        let (s, user, op) = (t.s.clone(), t.user.clone(), json!({ "op": "setClusterPaths", "clusterId": t.cluster, "tailnet": false, "confirm": true }));
        let saving = tokio::spawn(async move { crate::ops::run_json(&s, &user, op).await });
        a_moment().await;
        assert!(!saving.is_finished(), "it waits for the service");
        sqlx::query("SELECT 1 FROM pyo.services WHERE preview_of = $1 FOR UPDATE").bind(&t.web).execute(&mut *change).await.unwrap();
        no_error(deploy::enqueue(&mut change, &t.cluster, pyo_proto::Command::MoveSiteFiles {}).await);
        change.commit().await.unwrap();
        no_error(saving.await.unwrap());
        t.done().await;
    });
}

impl T {
    /// Its team's commands were held back, and its plan allows them again.
    /// The WAF's bundle is there and not needed, so sending its syncs
    /// again takes that row. What it gives back is held to the end.
    async fn held_back(&self) -> tokio::sync::MutexGuard<'static, ()> {
        let turn = crate::gate::test_plans::RESUMING.lock().await;
        crate::gate::test_plans::install();
        sqlx::query("INSERT INTO pyo.cluster_bundles (cluster_id, bundle, version, state, objects) VALUES ($1, $2, '1', 'applied', '[]')")
            .bind(&self.cluster).bind(pyo_proto::bundles::WAF_ID).execute(&self.s.db).await.unwrap();
        sqlx::query("UPDATE pyo.clusters SET tailscale = '{\"sent\": \"x\"}' WHERE id = $1").bind(&self.cluster).execute(&self.s.db).await.unwrap();
        sqlx::query("UPDATE pyo.teams SET commands_held_at = now() WHERE id = $1").bind(&self.team).execute(&self.s.db).await.unwrap();
        turn
    }

    fn resume(&self) -> tokio::task::JoinHandle<ApiResult<()>> {
        let s = self.s.clone();
        tokio::spawn(async move { crate::gate::resume(&s).await })
    }

    async fn bundles(&self, tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) {
        sqlx::query("SELECT 1 FROM pyo.cluster_bundles WHERE cluster_id = $1 FOR UPDATE").bind(&self.cluster).execute(&mut **tx).await.unwrap();
    }

    async fn firewall_syncs(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM pyo.commands WHERE cluster_id = $1 AND command->>'kind' = 'sync_firewall'").bind(&self.cluster).fetch_one(&self.s.db).await.unwrap()
    }
}

/// A report has the cluster's bundles and then says what happened in the
/// team's activity, as the team's commands are sent again. Another worker
/// doesn't send them too.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_team_gets_activity_while_its_commands_are_sent_again_once() {
    run_big(async {
        let t = T::new().await;
        let _turn = t.held_back().await;
        let mut report = t.s.db.begin().await.unwrap();
        t.bundles(&mut report).await;
        let first = t.resume();
        a_moment().await;
        assert!(!first.is_finished(), "it waits for the bundles");
        no_error(t.resume().await.unwrap());
        no_error(log_activity(&mut report, &t.team, "pyo", "deployment.succeeded", "success", "Deployed web", json!({}), json!({})).await);
        report.commit().await.unwrap();
        no_error(first.await.unwrap());
        no_error(t.resume().await.unwrap());
        assert_eq!(t.firewall_syncs().await, 1);
        t.done().await;
    });
}

/// A heartbeat has the cluster and then takes its bundles, as the team's
/// commands are sent again.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn commands_sent_again_take_the_cluster_first() {
    run_big(async {
        let t = T::new().await;
        let _turn = t.held_back().await;
        let mut beat = t.s.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM pyo.clusters WHERE id = $1 FOR NO KEY UPDATE").bind(&t.cluster).execute(&mut *beat).await.unwrap();
        let resumed = t.resume();
        a_moment().await;
        assert!(!resumed.is_finished(), "it waits for the cluster");
        t.bundles(&mut beat).await;
        beat.commit().await.unwrap();
        no_error(resumed.await.unwrap());
        assert_eq!(t.firewall_syncs().await, 1);
        t.done().await;
    });
}

/// A report while ServiceLB lists no address (a public port changed) leaves
/// a free domain where it is, and so does its server being offline. It moves
/// once its server is gone.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_free_domain_moves_only_when_its_server_is_gone() {
    run_big(async {
        let t = T::new().await;
        let server = |name: &str, status: &str, own: &str| -> ServerReport {
            serde_json::from_value(json!({
                "name": name, "roles": [], "status": status, "schedulable": true, "maintenance": false, "kubeletVersion": "", "osImage": "",
                "arch": "", "containerRuntime": "", "internalIP": own, "externalIP": null, "addresses": [own], "nicPublicIps": [own],
                "publicIp": "203.0.113.99", "publicIpv4": "203.0.113.99", "capacity": { "cpu": 2.0, "memoryGi": 4.0, "pods": 110 },
                "usage": { "cpu": 0.0, "memoryGi": 0.0 }, "podCount": 0, "conditions": [], "createdAt": 0,
            }))
            .unwrap()
        };
        let (a, b) = ("198.51.100.10", "198.51.100.20");
        let label = new_id("web").replace('_', "-");
        let host = |ip: &str| format!("{label}.{ip}.nip.io");
        sqlx::query("UPDATE pyo.services SET spec = jsonb_set(spec, '{domains,0,hostname}', to_jsonb($2::text)) WHERE id = $1")
            .bind(&t.web).bind(host(a)).execute(&t.s.db).await.unwrap();
        let both = |status: &str| vec![server("a", status, a), server("b", "ready", b)];
        for (what, servers, listed, want) in [
            ("as usual", both("ready"), vec![a, b], a),
            ("none listed", both("ready"), vec![], a),
            ("one listed", both("ready"), vec![b], a),
            ("offline", both("not_ready"), vec![b], a),
            ("gone", vec![server("b", "ready", b)], vec![b], b),
            ("none listed after that", vec![server("b", "ready", b)], vec![], b),
        ] {
            let mut hb = Heartbeat { protocol: PROTOCOL_VERSION, agent_version: "0.59.0".into(), servers, ..Default::default() };
            hb.capabilities.load_balancer_ips = listed.into_iter().map(str::to_owned).collect();
            let cluster = AgentCluster { id: t.cluster.clone(), team_id: t.team.clone() };
            no_error(super::heartbeat(State(t.s.clone()), cluster, axum::http::HeaderMap::new(), Json(hb)).await.map(|_| ()));
            let now: String = sqlx::query_scalar("SELECT spec->'domains'->0->>'hostname' FROM pyo.services WHERE id = $1").bind(&t.web).fetch_one(&t.s.db).await.unwrap();
            assert_eq!(now, host(want), "{what}");
        }
        t.done().await;
    });
}
