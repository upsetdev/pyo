use super::*;

fn to(server: &str, backup: Option<&str>) -> Outbound {
    Outbound {
        server: server.into(),
        backup: backup.map(str::to_owned),
    }
}

#[test]
fn kept_as_a_server_and_a_backup() {
    let kept = |mut spec: Value, old: Option<Value>| {
        normalize(&mut spec, old.as_ref()).map(|()| spec.get("outbound").cloned())
    };
    assert_eq!(
        kept(
            json!({ "outbound": { "server": " server-1 ", "backup": "" } }),
            None
        )
        .unwrap(),
        Some(json!({ "server": "server-1" }))
    );
    assert_eq!(
        kept(
            json!({ "outbound": { "server": "server-1", "backup": "server-2", "x": 1 } }),
            None
        )
        .unwrap(),
        Some(json!({ "server": "server-1", "backup": "server-2" }))
    );
    // Null turns it off. A client that doesn't know it changes nothing.
    let old = json!({ "outbound": { "server": "server-1" } });
    assert_eq!(
        kept(json!({ "outbound": null }), Some(old.clone())).unwrap(),
        None
    );
    assert_eq!(
        kept(json!({}), Some(old.clone())).unwrap(),
        Some(json!({ "server": "server-1" }))
    );
    assert_eq!(kept(json!({}), Some(json!({}))).unwrap(), None);
    for bad in [
        json!({}),
        json!({ "backup": "server-1" }),
        json!("server-1"),
        json!({ "server": "a", "backup": "a" }),
    ] {
        assert!(
            kept(json!({ "outbound": bad }), Some(old.clone())).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn why_a_cluster_cant() {
    let caps = |network: Value, install: &str| json!({ "outboundNetwork": network, "agentInstall": { "state": install } });
    let ok = caps(json!(true), "current");
    assert_eq!(
        capability(&ok, 2),
        json!({ "available": true, "reason": null })
    );
    assert_eq!(
        capability(&ok, 1),
        json!({ "available": false, "reason": "servers" })
    );
    // A build-only server isn't one a service could pick.
    assert!(pickable(&json!({ "status": "not_ready" })) && !pickable(&json!({ "builder": true })));
    assert_eq!(
        unavailable(&caps(json!(false), "current"), 3),
        Some("network")
    );
    // An agent from before it, one that hasn't said, and an install that
    // would refuse the servers' pods.
    assert_eq!(unavailable(&caps(Value::Null, "current"), 3), Some("agent"));
    assert_eq!(unavailable(&json!({}), 0), Some("agent"));
    assert_eq!(
        unavailable(&caps(json!(true), "outdated"), 3),
        Some("agent")
    );
}

#[test]
fn only_a_new_server_has_to_be_there() {
    let server = |name: &str, report: Value| Server {
        name: name.into(),
        tags: vec![],
        report,
    };
    let servers = [
        server("server-1", json!({ "status": "ready" })),
        server("server-2", json!({ "status": "not_ready" })),
        server("build-1", json!({ "status": "ready", "builder": true })),
    ];
    let refused = |o: &Outbound, old: Option<&Outbound>| refusal(o, old, &servers);
    assert_eq!(refused(&to("server-1", None), None), None);
    assert_eq!(
        refused(&to("server-9", None), None).unwrap(),
        "server-9 isn't a server of this cluster."
    );
    assert_eq!(
        refused(&to("server-1", Some("server-2")), None).unwrap(),
        "server-2 is offline. Pick a server that's online."
    );
    assert!(
        refused(&to("build-1", None), None)
            .unwrap()
            .contains("only runs builds")
    );
    // A backup while the chosen server is down, and the two swapped.
    let old = to("server-2", None);
    assert_eq!(refused(&to("server-2", Some("server-1")), Some(&old)), None);
    let old = to("server-2", Some("server-1"));
    assert_eq!(refused(&to("server-1", Some("server-2")), Some(&old)), None);
    assert!(refused(&to("server-2", Some("server-9")), Some(&old)).is_some());
}

#[test]
fn how_it_goes_as_shown() {
    let on = json!({ "outbound": { "server": "server-1" } });
    let caps = json!({ "outboundServices": { "svc_a": { "state": "backup", "server": "server-2" }, "svc_b": { "state": "blocked" } } });
    assert_eq!(
        shown_state(&on, "svc_a", &caps),
        json!({ "state": "backup", "server": "server-2" })
    );
    assert_eq!(
        shown_state(&on, "svc_b", &caps),
        json!({ "state": "blocked", "server": null })
    );
    assert_eq!(
        shown_state(&on, "svc_c", &caps),
        json!({ "state": "starting", "server": null })
    );
    assert_eq!(
        shown_state(&json!({ "outbound": null }), "svc_a", &caps),
        Value::Null
    );
}

/// Blocked is said once, and back only after it. A report that leaves the
/// service out (its replicas restart) is neither.
#[test]
fn blocked_and_back_are_said_once() {
    let wanted = BTreeMap::from([("svc_a".to_owned(), to("server-1", None))]);
    let now = |state: &str| {
        BTreeMap::from([(
            "svc_a".to_owned(),
            State {
                state: state.into(),
                server: None,
            },
        )])
    };
    let mut said = vec![];
    let mut news = vec![];
    for state in [
        "starting", "active", "blocked", "blocked", "", "starting", "blocked", "backup", "active",
        "blocked",
    ] {
        let services = if state.is_empty() {
            BTreeMap::new()
        } else {
            now(state)
        };
        let (next, new) = alerts(&said, &services, &wanted);
        news.extend(new.into_iter().map(|(_, blocked)| (state, blocked)));
        said = next;
    }
    assert_eq!(
        news,
        [("blocked", true), ("backup", false), ("blocked", true)]
    );
    // Turned off while blocked: forgotten, so it isn't "back" later.
    let blocked = now("blocked");
    let (said, new) = alerts(&said, &blocked, &BTreeMap::new());
    assert!(said.is_empty() && new.is_empty());
}

/// Setting it, as a deployed service with a preview goes through it.
#[test]
#[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
fn an_outbound_server_end_to_end() {
    crate::teamsec_tests::run_big(async {
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").expect("DATABASE_URL"))
            .await
            .unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(
            db.clone(),
            crate::vault::Provider::from_env(),
        ));
        let s = crate::rls::tests::state(db.clone());
        let run = crate::ids::random_string(8).to_lowercase();
        let id = |p: &str| format!("{p}_ob{run}");
        let (team, cluster, project) = (id("team"), id("cl"), id("prj"));
        let (svc, copy) = (id("svc"), id("svcpr"));
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        let mut users = vec![];
        for (who, role) in [("ada", "admin"), ("dev", "developer")] {
            let usr = id(&format!("usr{who}"));
            let email = format!("{who}{run}@example.com");
            q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $2, $3, 'x')")
                .bind(&usr)
                .bind(&email)
                .bind(who)
                .execute(&db)
                .await
                .unwrap();
            q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $4, $5, 'active')")
                .bind(id(&format!("mem{who}"))).bind(&team).bind(&usr).bind(&email).bind(role).execute(&db).await.unwrap();
            users.push(User {
                id: usr,
                name: who.into(),
                email,
                timezone: "UTC".into(),
                is_admin: false,
                must_set_up: false,
                key: None,
            });
        }
        let (admin, dev) = (&users[0], &users[1]);
        // An agent from before it.
        let caps = |network: Value| json!({ "agentInstall": { "state": "current" }, "outboundNetwork": network });
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at, capabilities) VALUES ($1, $2, 'eu', $1, 'connected', now(), $3)")
            .bind(&cluster).bind(&team).bind(caps(Value::Null)).execute(&db).await.unwrap();
        for (n, status) in [(1, "ready"), (2, "ready"), (3, "not_ready")] {
            q("INSERT INTO pyo.servers (id, cluster_id, name, report) VALUES ($1, $2, $3, $4)")
                .bind(id(&format!("srv{n}"))).bind(&cluster).bind(format!("server-{n}")).bind(json!({ "status": status, "roles": if n == 1 { json!(["control-plane"]) } else { json!([]) } }))
                .execute(&db).await.unwrap();
        }
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $1)")
            .bind(&project)
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
        let service = |id: &str, name: &str| {
            json!({
                "id": id, "projectId": project, "clusterId": cluster, "name": name,
                "source": { "type": "image", "image": "nginx", "reference": "1.27" },
                "replicas": 1, "env": [], "resources": {}, "healthCheck": { "type": "none" }, "ports": [], "domains": [],
            })
        };
        for (sid, name, of) in [(&svc, "web", None), (&copy, "web-pr-1", Some(&svc))] {
            let dpl = format!("dpl_{sid}");
            q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status, preview_of) VALUES ($1, $2, $3, $4, $5, $6, 'running', $7)")
                .bind(sid).bind(&team).bind(&project).bind(&cluster).bind(name).bind(service(sid, name)).bind(of).execute(&db).await.unwrap();
            let live = json!({ "service": { "serviceId": sid, "name": name, "namespace": project, "workloadKind": "Deployment" }, "image": "nginx:1.27" });
            q("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'succeeded', '{}', $6)")
                .bind(&dpl).bind(&team).bind(&project).bind(sid).bind(&cluster).bind(live).execute(&db).await.unwrap();
            q("UPDATE pyo.services SET current_deployment_id = $2 WHERE id = $1")
                .bind(sid)
                .bind(&dpl)
                .execute(&db)
                .await
                .unwrap();
        }
        let set = |user: &User, outbound: Value| {
            let (s, user, svc) = (&s, user.clone(), svc.clone());
            async move {
                crate::ops::run_json(
                    s,
                    &user,
                    json!({ "op": "setServiceOutbound", "serviceId": svc, "outbound": outbound }),
                )
                .await
            }
        };
        let sent = || async {
            let rows: Vec<Value> = sqlx::query_scalar("UPDATE pyo.commands SET status = 'done' WHERE cluster_id = $1 AND status = 'pending' RETURNING command")
                .bind(&cluster).fetch_all(&db).await.unwrap();
            let mut kinds: Vec<String> = rows
                .iter()
                .map(|c| {
                    let of = c["service"]["name"]
                        .as_str()
                        .or(c["bundle"]["id"].as_str())
                        .or(c["id"].as_str())
                        .unwrap_or("");
                    format!(
                        "{} {of} {}",
                        c["kind"].as_str().unwrap(),
                        c["outbound"]["server"].as_str().unwrap_or("-")
                    )
                })
                .collect();
            kinds.sort();
            kinds
        };
        let saved = |table: &'static str, sid: String| {
            let db = db.clone();
            async move {
                let sql = format!("SELECT spec->'outbound' FROM pyo.{table} WHERE id = $1");
                sqlx::query_scalar::<_, Option<Value>>(sqlx::AssertSqlSafe(sql))
                    .bind(sid)
                    .fetch_one(&db)
                    .await
                    .unwrap()
                    .unwrap_or(Value::Null)
            }
        };
        let on = json!({ "server": "server-2" });

        // Who, and where.
        let e = set(dev, on.clone()).await.unwrap_err();
        assert_eq!(e.status, axum::http::StatusCode::FORBIDDEN);
        assert_eq!(
            set(admin, on.clone()).await.unwrap_err().message,
            AGENT_FIRST
        );
        let has = |c: Value| {
            q("UPDATE pyo.clusters SET capabilities = $2 WHERE id = $1")
                .bind(cluster.clone())
                .bind(c)
                .execute(&db)
        };
        has(caps(json!(false))).await.unwrap();
        assert_eq!(
            set(admin, on.clone()).await.unwrap_err().message,
            OTHER_NETWORK
        );
        has(caps(json!(true))).await.unwrap();
        assert!(set(admin, json!({ "server": "server-9" })).await.is_err());
        assert!(
            set(admin, json!({ "server": "server-3" }))
                .await
                .unwrap_err()
                .message
                .contains("offline")
        );
        assert!(sent().await.is_empty());

        // On: the servers' pods, the service and its preview. The version
        // that runs has it too, for a rollout that goes back to it.
        assert_eq!(set(admin, on.clone()).await.unwrap(), json!({ "ok": true }));
        assert_eq!(
            sent().await,
            [
                "apply_bundle outbound -",
                "set_outbound web server-2",
                "set_outbound web-pr-1 server-2"
            ]
        );
        for sid in [&svc, &copy] {
            assert_eq!(saved("services", sid.clone()).await, on);
            assert_eq!(saved("deployments", format!("dpl_{sid}")).await, on);
        }
        let mut c = db.acquire().await.unwrap();
        assert_eq!(super::wanted(&mut c, &cluster).await.unwrap().len(), 2);
        // The same again is no change.
        set(admin, on.clone()).await.unwrap();
        assert!(sent().await.is_empty());
        // Not on the copy itself.
        let e = crate::ops::run_json(
            &s,
            admin,
            json!({ "op": "setServiceOutbound", "serviceId": copy, "outbound": null }),
        )
        .await
        .unwrap_err();
        assert_eq!(e.status, axum::http::StatusCode::CONFLICT);

        // A save by a client that doesn't know it keeps it, and a developer
        // may do that. Not change it.
        let save = |user: &User, spec: Value| {
            let (s, user) = (&s, user.clone());
            async move {
                crate::ops::run_json(s, &user, json!({ "op": "saveService", "service": spec }))
                    .await
            }
        };
        let mut spec = service(&svc, "web");
        spec["description"] = json!("The shop");
        save(dev, spec.clone()).await.unwrap();
        assert_eq!(saved("services", svc.clone()).await, on);
        spec["outbound"] = Value::Null;
        assert_eq!(
            save(dev, spec.clone()).await.unwrap_err().status,
            axum::http::StatusCode::FORBIDDEN
        );

        // Its server goes down: a backup can still be added.
        q("UPDATE pyo.servers SET report = report || '{\"status\": \"not_ready\"}' WHERE cluster_id = $1 AND name = 'server-2'").bind(&cluster).execute(&db).await.unwrap();
        let both = json!({ "server": "server-2", "backup": "server-1" });
        set(admin, both.clone()).await.unwrap();
        assert_eq!(saved("services", svc.clone()).await, both);
        sent().await;
        // And it can't be removed, by force either.
        let e = crate::ops::run_json(
            &s,
            admin,
            json!({ "op": "removeServer", "serverId": id("srv2"), "force": true }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            e.message,
            "The outbound traffic of these services leaves from server-2, or falls back to it: web. Change their outbound server first."
        );

        // What the heartbeat says: shown, and told once.
        let beat = |report: Option<Report>| {
            let (db, team, cluster) = (db.clone(), team.clone(), cluster.clone());
            async move {
                let mut tx = db.begin().await.unwrap();
                let before: Value =
                    sqlx::query_scalar("SELECT capabilities FROM pyo.clusters WHERE id = $1")
                        .bind(&cluster)
                        .fetch_one(&mut *tx)
                        .await
                        .unwrap();
                super::heartbeat(&mut tx, &team, &cluster, &before, report.as_ref())
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            }
        };
        let says = |state: &str, idle: bool| {
            Some(Report {
                services: [(
                    svc.clone(),
                    State {
                        state: state.into(),
                        server: None,
                    },
                )]
                .into(),
                idle,
            })
        };
        for state in ["active", "blocked", "blocked", "active"] {
            beat(says(state, false)).await;
        }
        let told: Vec<String> = sqlx::query_scalar("SELECT data->>'title' FROM pyo.activity WHERE team_id = $1 AND data->>'type' LIKE 'service.outbound%' ORDER BY at")
            .bind(&team).fetch_all(&db).await.unwrap();
        assert_eq!(
            told,
            [
                "web's outbound traffic is stopped. server-2 and server-1 can't be reached.",
                "web's outbound traffic is back"
            ]
        );
        let snap = crate::snapshot::build(&db, admin, "").await.unwrap();
        let of = |list: &str, id: &str| {
            snap[list]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == json!(id))
                .unwrap()
                .clone()
        };
        assert_eq!(of("services", &svc)["outbound"], both);
        assert_eq!(of("services", &svc)["outboundState"]["state"], "active");
        assert_eq!(of("services", &copy)["outboundState"]["state"], "starting");
        assert_eq!(
            of("clusters", &cluster)["capabilities"]["outbound"],
            json!({ "available": true, "reason": null })
        );
        assert!(
            of("clusters", &cluster)["capabilities"]
                .get("outboundServices")
                .is_none()
        );

        // Not while a deploy that has the old setting runs.
        let running = |status: &'static str| {
            q("UPDATE pyo.deployments SET status = $2 WHERE id = $1")
                .bind(format!("dpl_{svc}"))
                .bind(status)
                .execute(&db)
        };
        running("rolling_out").await.unwrap();
        assert_eq!(
            set(admin, Value::Null).await.unwrap_err().message,
            DEPLOY_RUNS
        );
        running("succeeded").await.unwrap();

        // The servers' pods stay while they're needed, and until every
        // server is clean after.
        let bundle = |state: &'static str| {
            q("UPDATE pyo.cluster_bundles SET state = $2 WHERE cluster_id = $1 AND bundle = 'outbound'").bind(cluster.clone()).bind(state).execute(&db)
        };
        bundle("applied").await.unwrap();
        beat(says("active", true)).await;
        assert!(sent().await.is_empty());
        set(admin, Value::Null).await.unwrap();
        assert_eq!(saved("services", copy.clone()).await, Value::Null);
        assert_eq!(
            saved("deployments", format!("dpl_{svc}")).await,
            Value::Null
        );
        assert_eq!(
            sent().await,
            ["set_outbound web -", "set_outbound web-pr-1 -"]
        );
        beat(says("active", false)).await;
        beat(None).await;
        assert!(sent().await.is_empty());
        beat(Some(Report {
            idle: true,
            ..Default::default()
        }))
        .await;
        assert_eq!(sent().await, ["remove_bundle outbound -"]);

        // Off always works, and an older agent isn't sent what it can't read.
        q("UPDATE pyo.services SET spec = spec || '{\"outbound\": {\"server\": \"server-1\"}}' WHERE id = $1").bind(&svc).execute(&db).await.unwrap();
        has(caps(Value::Null)).await.unwrap();
        assert_eq!(
            set(admin, Value::Null).await.unwrap()["warning"],
            json!(AGENT_AFTER)
        );
        assert!(sent().await.is_empty());
        assert_eq!(saved("services", svc.clone()).await, Value::Null);
        // Nor a deploy that it would send out on its own server.
        q("UPDATE pyo.services SET spec = spec || '{\"outbound\": {\"server\": \"server-1\"}}' WHERE id = $1").bind(&svc).execute(&db).await.unwrap();
        let e = crate::ops::run_json(&s, admin, json!({ "op": "deploy", "serviceId": svc, "deploymentId": crate::ids::new_id("dpl"), "trigger": "manual" })).await.unwrap_err();
        assert_eq!(e.message, AGENT_FIRST);
        // On an agent that can, the deploy has it, and brings the pods back.
        has(caps(json!(true))).await.unwrap();
        crate::ops::run_json(&s, admin, json!({ "op": "deploy", "serviceId": svc, "deploymentId": crate::ids::new_id("dpl"), "trigger": "manual" })).await.unwrap();
        assert_eq!(
            sent().await,
            ["apply_bundle outbound -", "deploy web server-1"]
        );
        q("DELETE FROM pyo.teams WHERE id = $1")
            .bind(&team)
            .execute(&db)
            .await
            .unwrap();
    });
}
