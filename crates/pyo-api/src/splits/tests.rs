use super::*;
use pyo_proto::DeploymentProgress;

fn web() -> Value {
    json!({
        "name": "web", "workloadKind": "Deployment", "replicas": 2,
        "source": { "type": "image", "image": "ghcr.io/acme/web", "reference": "v1" },
        "ports": [
            { "name": "http", "containerPort": 8080, "protocol": "HTTP", "exposure": "http" },
            { "name": "raw", "containerPort": 9000, "protocol": "TCP", "exposure": "loadbalancer", "publicPort": 9100, "proxy": {} },
        ],
        "domains": [{ "id": "dom_1", "hostname": "shop.example.com", "portName": "http", "tlsMode": "auto" }],
        "env": [{ "id": "env_1", "key": "MODE", "value": "live", "secret": false }],
        "cronJobs": [{ "id": "crn_1", "name": "n", "schedule": "0 3 * * *", "command": "true", "paused": false }],
        "resources": {}, "healthCheck": { "type": "none" },
    })
}

#[test]
fn the_new_version_has_only_what_two_can_have() {
    let c = copy_spec(&web(), "web-new");
    assert_eq!((c["name"].as_str(), c["replicas"].as_i64()), (Some("web-new"), Some(2)));
    assert_eq!(c["domains"], json!([]));
    assert!(c["cronJobs"].is_null());
    assert_eq!(c["env"], web()["env"], "the same variables");
    for p in c["ports"].as_array().unwrap() {
        assert_eq!(p["exposure"], "internal");
        assert!(p["publicPort"].is_null());
    }
}

#[test]
fn what_cant_be_split_says_why() {
    assert_eq!(refusal(&web(), false), None);
    assert!(refusal(&web(), true).unwrap().contains("volume"));
    let with = |k: &str, v: Value| {
        let mut s = web();
        s[k] = v;
        refusal(&s, false)
    };
    assert!(with("domains", json!([])).unwrap().contains("domain"));
    // A domain that only redirects has no visitors to split.
    assert!(with("domains", json!([{ "hostname": "www.example.com", "portName": "" }])).is_some());
    assert!(with("workloadKind", json!("CronJob")).is_some());
    assert!(with("source", json!({ "type": "upload" })).is_some());
}

#[test]
fn worse_takes_enough_requests_and_a_clear_difference() {
    assert!(worse((9000.0, 27.0), (900.0, 38.0)));
    assert!(!worse((9000.0, 27.0), (40.0, 10.0)), "too few to say");
    assert!(!worse((9000.0, 27.0), (900.0, 9.0)), "less than a point more");
    assert!(!worse((9000.0, 900.0), (900.0, 120.0)), "both fail a lot");
    assert!(!worse((0.0, 0.0), (0.0, 0.0)));
}

/// A split from start to both ends, with the agent's answers played.
/// DATABASE_URL=… cargo test -p pyo-api -- --ignored splits::
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn a_split_runs_and_ends() {
    crate::teamsec_tests::run_big(run_split());
}

struct T {
    s: AppState,
    user: User,
    cluster: String,
}

impl T {
    async fn op(&self, op: Value) -> Result<Value, String> {
        crate::ops::run_json(&self.s, &self.user, op).await.map_err(|e| e.message)
    }
    /// The commands queued since the last look.
    async fn queued(&self) -> Vec<(String, Value)> {
        let rows: Vec<(String, Value)> = sqlx::query_as("UPDATE pyo.commands SET status = 'sent' WHERE cluster_id = $1 AND status = 'pending' RETURNING id, command")
            .bind(&self.cluster)
            .fetch_all(&self.s.db)
            .await
            .unwrap();
        rows
    }
    async fn settle(&self, dep: &str, status: &str, image: &str) {
        let p = DeploymentProgress { status: status.into(), revision: Some(image.into()), ..Default::default() };
        deploy::apply_progress(&self.s, &self.cluster, dep, p).await.map_err(|e| e.message).unwrap();
    }
    /// The split a service's routes have when they're handed to the agent.
    async fn routed(&self, service: &str) -> Value {
        let mut c = json!({ "kind": "sync_routes", "service": { "serviceId": service } });
        crate::routes::refresh(&self.s.db, &mut c).await.unwrap();
        c["split"].clone()
    }
    async fn split(&self, service: &str) -> Option<Split> {
        of(&mut self.s.db.acquire().await.unwrap(), service).await.unwrap()
    }
    async fn target(&self, service: &str, sha: &str, polled: bool) -> Option<String> {
        push_target(&mut self.s.db.acquire().await.unwrap(), service, sha, polled).await.map_err(|e| e.message).unwrap()
    }
    async fn synced(&self, (id, command): &(String, Value), ok: bool) {
        let mut tx = self.s.db.begin().await.unwrap();
        routes_synced(&mut tx, id, command, ok, &mut vec![]).await.map_err(|e| e.message).unwrap();
        tx.commit().await.unwrap();
    }
    async fn text(&self, sql: &'static str, id: &str) -> Option<String> {
        sqlx::query_scalar::<_, Option<String>>(sql).bind(id).fetch_optional(&self.s.db).await.unwrap().flatten()
    }
}

async fn run_split() {
    let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").expect("DATABASE_URL")).await.unwrap();
    crate::migrate::run(&db).await.unwrap();
    crate::vault::init(crate::vault::Vault::new(db.clone(), crate::vault::Provider::from_env()));
    let run = new_id("t");
    let id = |kind: &str| format!("{kind}_{run}");
    let (user, team, cluster, project, svc, first) = (id("usr"), id("team"), id("cl"), id("prj"), id("svc"), id("dpl"));
    let q = |sql: &'static str| sqlx::query(sql);
    q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $1 || '@split.test', 'ci', '')").bind(&user).execute(&db).await.unwrap();
    q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)").bind(&team).execute(&db).await.unwrap();
    q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $3 || '@split.test', 'developer', 'active')")
        .bind(id("mem")).bind(&team).bind(&user).execute(&db).await.unwrap();
    q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at, agent_version, capabilities) VALUES ($1, $2, $1, $1, 'connected', now(), '0.52.0', '{\"gatewayRules\": 2}')")
        .bind(&cluster).bind(&team).execute(&db).await.unwrap();
    q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)")
        .bind(&project).bind(&team).bind(project.replace('_', "-")).execute(&db).await.unwrap();
    let host = format!("{}.example.com", run.replace('_', "-"));
    let mut spec = web();
    spec["domains"][0]["hostname"] = json!(host);
    let made = deploy::build_spec(&first, &svc, &project, &project.replace('_', "-"), &spec, &[]).map_err(|e| e.message).unwrap();
    q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, 'web', $5, 'running')")
        .bind(&svc).bind(&team).bind(&project).bind(&cluster).bind(&spec).execute(&db).await.unwrap();
    q("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'succeeded', '{}', $6)")
        .bind(&first).bind(&team).bind(&project).bind(&svc).bind(&cluster).bind(serde_json::to_value(&made).unwrap()).execute(&db).await.unwrap();
    q("UPDATE pyo.services SET current_deployment_id = $2 WHERE id = $1").bind(&svc).bind(&first).execute(&db).await.unwrap();
    let t = T {
        s: crate::sandbox::e2e::test_state(db.clone()),
        user: User { id: user.clone(), name: "ci".into(), email: format!("{user}@split.test"), timezone: "UTC".into(), is_admin: false, must_set_up: false, key: None },
        cluster: cluster.clone(),
    };
    let start = |percent: i64| json!({ "op": "startSplit", "serviceId": svc, "percent": percent, "reference": "v2" });
    let (v2, digest) = ("ghcr.io/acme/web", format!("sha256:{}", "2".repeat(64)));
    let v2_image = format!("{v2}@{digest}");

    // An agent that can't, a share that isn't one, a commit for an image.
    assert!(t.op(start(10)).await.unwrap_err().contains("Update the agent"));
    q("UPDATE pyo.clusters SET capabilities = '{\"gatewayRules\": 3}' WHERE id = $1").bind(&cluster).execute(&db).await.unwrap();
    assert!(t.op(start(0)).await.is_err());
    assert!(t.op(start(100)).await.is_err());
    assert!(t.op(json!({ "op": "startSplit", "serviceId": svc, "percent": 10, "commit": "a".repeat(40) })).await.is_err());

    // Started: the new version rolls out, nobody gets it yet.
    let r = t.op(start(10)).await.unwrap();
    let (copy, dep) = (r["newServiceId"].as_str().unwrap().to_owned(), r["deploymentId"].as_str().unwrap().to_owned());
    let c = t.queued().await;
    assert_eq!(c.len(), 1);
    assert_eq!((c[0].1["kind"].as_str(), c[0].1["service"]["name"].as_str()), (Some("deploy"), Some("web-new")));
    assert_eq!(c[0].1["image"], "ghcr.io/acme/web:v2");
    assert_eq!(t.routed(&svc).await, Value::Null);
    // The service waits meanwhile.
    let plain = || json!({ "op": "deploy", "serviceId": svc, "deploymentId": new_id("dpl"), "trigger": "manual" });
    assert!(t.op(plain()).await.unwrap_err().contains("split"));
    assert!(t.op(start(10)).await.unwrap_err().contains("already split"));
    assert!(t.op(json!({ "op": "stopService", "id": svc })).await.unwrap_err().contains("split"));
    assert!(t.op(json!({ "op": "finishSplit", "serviceId": svc })).await.unwrap_err().contains("isn't running yet"));

    // Up: the routes carry both.
    t.settle(&dep, "succeeded", &v2_image).await;
    assert_eq!(t.split(&svc).await.unwrap().state(), "running");
    assert_eq!(t.queued().await[0].1["kind"], "sync_routes");
    let routed = t.routed(&svc).await;
    assert_eq!((routed["percent"].as_i64(), routed["service"]["name"].as_str()), (Some(10), Some("web-new")));
    t.op(json!({ "op": "setSplit", "serviceId": svc, "percent": 50 })).await.unwrap();
    assert_eq!(t.routed(&svc).await["percent"], 50);
    // The gateway didn't take it: the split says so, until it does.
    let c = t.queued().await;
    assert_eq!(c.len(), 1);
    t.synced(&c[0], false).await;
    assert_eq!(t.split(&svc).await.unwrap().split["error"], ROUTES_FAILED);
    t.synced(&c[0], true).await;
    assert!(t.split(&svc).await.unwrap().split["error"].is_null());

    // Everyone, but it fails: the split goes on, with the old tag back.
    let tag = "SELECT spec->'source'->>'reference' FROM pyo.services WHERE id = $1";
    let finish = json!({ "op": "finishSplit", "serviceId": svc });
    let all = t.op(finish.clone()).await.unwrap()["deploymentId"].as_str().unwrap().to_owned();
    let c = t.queued().await;
    assert_eq!((c[0].1["image"].as_str(), c[0].1["service"]["name"].as_str()), (Some(v2_image.as_str()), Some("web")), "the image that was tried");
    assert_eq!(c[0].1["resolveTag"], Value::Null);
    assert_eq!(t.text(tag, &svc).await.as_deref(), Some("v2"));
    assert!(t.op(json!({ "op": "stopSplit", "serviceId": svc })).await.is_err());
    t.settle(&all, "failed", "").await;
    let s = t.split(&svc).await.unwrap();
    assert_eq!(s.state(), "running");
    assert!(s.split["error"].as_str().unwrap().contains("The split goes on"));
    assert_eq!(t.text(tag, &svc).await.as_deref(), Some("v1"));
    assert_eq!(t.routed(&svc).await["percent"], 50);

    // Again, and it works: the routes first, then the copy.
    let all = t.op(finish).await.unwrap()["deploymentId"].as_str().unwrap().to_owned();
    t.queued().await;
    t.settle(&all, "succeeded", &v2_image).await;
    assert_eq!(t.split(&svc).await.unwrap().state(), "stopping");
    assert_eq!(t.routed(&svc).await, Value::Null);
    let c = t.queued().await;
    assert_eq!((c.len(), c[0].1["kind"].as_str()), (1, Some("sync_routes")));
    // The routes didn't change: both versions stay, and it can be tried again.
    t.synced(&c[0], false).await;
    assert_eq!(t.split(&svc).await.unwrap().state(), "running");
    t.op(json!({ "op": "stopSplit", "serviceId": svc })).await.unwrap();
    let c = t.queued().await;
    t.synced(&c[0], true).await;
    assert!(t.split(&svc).await.is_none());
    let c = t.queued().await;
    assert_eq!((c[0].1["kind"].as_str(), c[0].1["serviceId"].as_str()), (Some("delete_service"), Some(copy.as_str())));
    assert_eq!(t.text("SELECT current_deployment_id FROM pyo.services WHERE id = $1", &svc).await, Some(all));
    assert_eq!(t.text(tag, &svc).await.as_deref(), Some("v2"));
    // And the service deploys again, a new split starts next to the one going.
    let again = t.op(start(5)).await.unwrap();
    assert_ne!(again["newServiceId"], json!(copy));
    // A new version that never started is dropped without touching the routes.
    t.settle(again["deploymentId"].as_str().unwrap(), "failed", "").await;
    assert_eq!(t.split(&svc).await.unwrap().state(), "starting");
    t.queued().await;
    t.op(json!({ "op": "stopSplit", "serviceId": svc })).await.unwrap();
    assert_eq!(t.queued().await.iter().map(|c| c.1["kind"].clone()).collect::<Vec<_>>(), ["delete_service"]);
    t.op(plain()).await.unwrap();
    t.queued().await;

    // Pushes, for a service built from Git.
    let (old, tried, next) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    q("UPDATE pyo.deployments SET status = 'succeeded' WHERE service_id = $1").bind(&svc).execute(&db).await.unwrap();
    q("UPDATE pyo.services SET status = 'running', spec = jsonb_set(spec, '{source}', '{\"type\": \"git\", \"repoUrl\": \"https://github.com/acme/web\", \"branch\": \"main\"}') WHERE id = $1").bind(&svc).execute(&db).await.unwrap();
    q("INSERT INTO pyo.builders (id, team_id, cluster_id, name, kind, token_hash, status) VALUES ($1, $2, $3, 'b', 'cluster', $1, 'ready')").bind(id("bld")).bind(&team).bind(&cluster).execute(&db).await.unwrap();
    assert_eq!(t.target(&svc, &old, true).await.as_ref(), Some(&svc));
    let r = t.op(json!({ "op": "startSplit", "serviceId": svc, "percent": 10, "commit": tried })).await.unwrap();
    let copy = r["newServiceId"].as_str().unwrap().to_owned();
    let repo = t.text("SELECT job->>'pushRepository' FROM pyo.build_jobs WHERE deployment_id = $1", r["deploymentId"].as_str().unwrap()).await.unwrap();
    assert!(repo.ends_with(&format!("pyo/services/{svc}")), "its image outlives the copy: {repo}");
    // The branch's head was there before: the picked commit stays. A new
    // commit replaces it.
    assert_eq!(t.target(&svc, &old, true).await, None);
    assert_eq!(t.target(&svc, &old, true).await, None);
    assert_eq!(t.target(&svc, &next, true).await.as_ref(), Some(&copy));
    assert_eq!(t.target(&svc, &next, false).await.as_ref(), Some(&copy));
    // Stopped: nobody gets what it tried by a push seen late.
    t.op(json!({ "op": "stopSplit", "serviceId": svc })).await.unwrap();
    assert_eq!(t.target(&svc, &tried, true).await, None);
    assert_eq!(t.target(&svc, &old, true).await, None);
    assert_eq!(t.target(&svc, &next, true).await.as_ref(), Some(&svc));

    // The service goes, and its split with it.
    let r = t.op(json!({ "op": "startSplit", "serviceId": svc, "percent": 10 })).await.unwrap();
    t.queued().await;
    t.op(json!({ "op": "deleteService", "id": svc })).await.unwrap();
    let gone: Vec<Value> = t.queued().await.into_iter().filter(|c| c.1["kind"] == "delete_service").map(|c| c.1["serviceId"].clone()).collect();
    assert!(gone.contains(&r["newServiceId"]) && gone.contains(&json!(svc)), "{gone:?}");

    q("DELETE FROM pyo.commands WHERE cluster_id = $1").bind(&cluster).execute(&db).await.unwrap();
    q("DELETE FROM pyo.teams WHERE id = $1").bind(&team).execute(&db).await.unwrap();
    q("DELETE FROM pyo.users WHERE id = $1").bind(&user).execute(&db).await.unwrap();
}
