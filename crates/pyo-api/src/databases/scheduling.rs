//! Placement is a rule, not permission to move a database. Resolve it at
//! creation, growth and explicit moves, never on a tag change or a restart.
use super::*;
use crate::placement::Placement;

struct Targets {
    matching: Vec<String>,
    available: Vec<String>,
}

async fn resolve(
    tx: &mut Transaction<'_, Postgres>,
    cluster: &str,
    rule: &Value,
) -> ApiResult<Targets> {
    let placement = Placement::of(rule);
    let location = rule["location"].as_str();
    let mut matching = vec![];
    let mut available = vec![];
    let rows: Vec<(String, Vec<String>, String, Value)> = sqlx::query_as(
        "SELECT n.name, coalesce(t.tags, '{}'), coalesce(n.location, c.location, ''), coalesce(n.report, '{}')
         FROM pyo.servers n JOIN pyo.clusters c ON c.id = n.cluster_id
         LEFT JOIN pyo.server_tags t ON t.cluster_id = n.cluster_id AND t.name = n.name
         WHERE n.cluster_id = $1 AND n.removal IS NULL ORDER BY n.name",
    ).bind(cluster).fetch_all(&mut **tx).await?;
    for (name, tags, place, report) in rows {
        if !placement.takes(&name, &tags) || location.is_some_and(|l| l != place) {
            continue;
        }
        matching.push(name.clone());
        if report["status"] == "ready"
            && report["schedulable"] == true
            && report["builder"] != true
            && report["gpuDedicated"] != true
            && report["maintenance"] != true
        {
            available.push(name);
        }
    }
    if placement.servers.iter().any(|n| !matching.contains(n)) {
        return Err(bad("Pick servers in this cluster."));
    }
    if available.is_empty() && (!placement.any() || location.is_some()) {
        return Err(bad("No available server matches this placement."));
    }
    Ok(Targets {
        matching,
        available,
    })
}

fn rule(p: Placement, location: String) -> ApiResult<Value> {
    let mut v = json!({"placement": p.to_value()});
    if p.servers.iter().any(|n| n.trim().is_empty()) || p.tags.iter().any(|t| t.trim().is_empty()) {
        return Err(bad("A server name or tag can't be empty."));
    }
    crate::placement::normalize(&mut v)?;
    // "servers" below is the running template, not the legacy service
    // property that Placement::of reads when "placement" is absent.
    if p.any() {
        v["placement"] = Value::Null;
    }
    if !location.trim().is_empty() {
        if !p.any() {
            return Err(bad("Pick a location or servers and tags, not both."));
        }
        v["location"] = json!(location.trim());
    }
    Ok(v)
}

pub(super) async fn initial(
    tx: &mut Transaction<'_, Postgres>,
    cluster: &str,
    placement: Option<Placement>,
    location: Option<String>,
    instances: i32,
) -> ApiResult<Value> {
    let mut v = rule(placement.unwrap_or_default(), location.unwrap_or_default())?;
    let restricted = !v["placement"].is_null() || !v["location"].is_null();
    if restricted || instances > 1 {
        let targets = resolve(tx, cluster, &v).await?;
        if restricted {
            for key in ["servers", "readServers"] {
                v[key] = json!(targets.available);
            }
        }
        if instances > 1 && targets.available.len() >= instances as usize {
            v["separateInstances"] = json!(true);
        }
    }
    Ok(v)
}

pub(super) fn idle(db: &Db) -> ApiResult<()> {
    if db.scheduling["move"]["state"] == "moving" {
        return Err(ApiError::conflict("Wait for the database move to finish."));
    }
    Ok(())
}

pub(super) async fn update_rule(
    tx: &mut Transaction<'_, Postgres>,
    db: &mut Db,
    u: &Update,
) -> ApiResult<()> {
    idle(db)?;
    let edit = u.placement.is_some() || u.location.is_some();
    let grow = u.instances.is_some_and(|n| n > db.instances);
    let reads = u.read_replicas.is_some_and(|n| n > db.read_replicas);
    if !edit && !grow && !reads {
        return Ok(());
    }
    let mut next = rule(
        u.placement
            .clone()
            .unwrap_or_else(|| Placement::of(&db.scheduling)),
        u.location.clone().unwrap_or_else(|| {
            db.scheduling["location"]
                .as_str()
                .unwrap_or_default()
                .into()
        }),
    )?;
    let restricted = !next["placement"].is_null() || !next["location"].is_null();
    let targets = if restricted || grow {
        Some(resolve(tx, &db.cluster_id, &next).await?)
    } else {
        None
    };
    let instances = u.instances.unwrap_or(db.instances);
    let separate = db.scheduling["separateInstances"] == true;
    if instances > 1 && separate {
        if grow
            && targets
                .as_ref()
                .is_some_and(|t| t.available.len() < instances as usize)
        {
            return Err(bad(format!(
                "Pick at least {instances} available servers to keep each instance on a separate server."
            )));
        }
        next["separateInstances"] = json!(true);
    } else if grow
        && db.instances == 1
        && targets
            .as_ref()
            .is_some_and(|t| t.available.len() >= instances as usize)
    {
        // Already co-located local disks must never be forced apart by a resize.
        next["separateInstances"] = json!(true);
    }
    let status: Value = sqlx::query_scalar("SELECT status FROM pyo.databases WHERE id = $1")
        .bind(&db.id)
        .fetch_one(&mut **tx)
        .await?;
    for (key, growing, count, group) in [
        ("servers", grow, db.instances, &status),
        (
            "readServers",
            reads,
            db.read_replicas,
            &status["readReplicas"],
        ),
    ] {
        if !growing {
            if let Some(nodes) = db.scheduling.get(key) {
                next[key] = nodes.clone();
            }
        } else if restricted && let Some(t) = &targets {
            // A single template serves the whole group. Tightening it past
            // an existing disk would strand that instance on restart.
            let members = group["members"].as_array().map_or(&[][..], Vec::as_slice);
            if members.len() != count as usize
                || members
                    .iter()
                    .any(|m| !t.available.iter().any(|n| m["node"] == *n))
            {
                return Err(ApiError::conflict(
                    "Move existing instances onto available matching servers before adding more.",
                ));
            }
            next[key] = json!(t.available);
        }
    }
    if !edit && let Some(last) = db.scheduling.get("move") {
        next["move"] = last.clone();
    }
    db.scheduling = next;
    Ok(())
}

fn plan(status: &Value, targets: &Targets, instances: i32, reads: i32) -> ApiResult<Vec<Value>> {
    let mut steps = vec![];
    let mut load = vec![0; targets.available.len()];
    for (group, count, read) in [
        (&status["readReplicas"], reads, true),
        (status, instances, false),
    ] {
        let members = group["members"].as_array().map_or(&[][..], Vec::as_slice);
        if members.len() != count as usize
            || (!read && members.iter().filter(|m| m["role"] == "primary").count() != 1)
        {
            return Err(ApiError::conflict(
                "Wait for all instances to report their roles.",
            ));
        }
        for m in members {
            let from = m["node"].as_str().unwrap_or_default();
            let name = m["name"].as_str().unwrap_or_default();
            if m["ready"] != true || from.is_empty() || name.is_empty() {
                return Err(ApiError::conflict("Wait for all instances to be ready."));
            }
            if let Some(i) = targets.available.iter().position(|n| n == from) {
                load[i] += 1;
            } else if !targets.matching.iter().any(|n| n == from) {
                let role = if read {
                    "read"
                } else if m["role"] == "primary" {
                    "primary"
                } else {
                    "replica"
                };
                steps.push(json!({"member":name,"role":role,"from":from,"state":"waiting"}));
            }
        }
    }
    steps.sort_by_key(|m| m["role"] == "primary");
    for step in &mut steps {
        let i = (0..load.len())
            .min_by_key(|&i| load[i])
            .ok_or_else(|| bad("No matching server."))?;
        step["to"] = json!(targets.available[i]);
        load[i] += 1;
    }
    Ok(steps)
}

pub async fn move_instances(
    s: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    id: &str,
) -> ApiResult<Value> {
    let mut db = load(tx, id).await?;
    require_role(tx, user, &db.team_id, Role::Admin).await?;
    idle(&db)?;
    let status: Value = sqlx::query_scalar("SELECT status FROM pyo.databases WHERE id = $1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    if db.state != "active"
        || status["phase"] != "Ready"
        || matches!(
            status["import"]["phase"].as_str(),
            Some("Pending" | "Running")
        )
    {
        return Err(ApiError::conflict("Wait for the database to be ready."));
    }
    if Placement::of(&db.scheduling).any() && db.scheduling["location"].is_null() {
        return Ok(json!({"ok":true,"moves":0}));
    }
    let targets = resolve(tx, &db.cluster_id, &db.scheduling).await?;
    if db.scheduling["separateInstances"] == true && targets.available.len() < db.instances as usize
    {
        return Err(ApiError::conflict(
            "There aren't enough available servers to keep the instances separate.",
        ));
    }
    let mut steps = plan(&status, &targets, db.instances, db.read_replicas)?;
    let n = steps.len();
    if n == 0 {
        return Ok(json!({"ok":true,"moves":0}));
    }
    let rebuild = status["portableStorage"] != true;
    if rebuild
        && (db.engine != "valkey"
            || db.instances < 3
            || db.scheduling["separateInstances"] != true
            || status["replicaRebuild"] != true)
    {
        return Err(ApiError::conflict(
            "These disks aren't confirmed to work on another server. Moving requires portable storage.",
        ));
    }
    if rebuild && targets.available != targets.matching {
        return Err(ApiError::conflict(
            "Wait for all matching servers to be available before moving local disks.",
        ));
    }
    steps[0]["state"] = json!("moving");
    let first = if steps[0]["role"] == "read" {
        "readServers"
    } else {
        "servers"
    };
    db.scheduling[first] = json!(targets.available);
    db.scheduling["move"] =
        json!({"state":"moving","startedAt":pyo_proto::now_ms(),"steps":steps,"rebuild":rebuild});
    sqlx::query("UPDATE pyo.databases SET scheduling = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(&db.scheduling)
        .execute(&mut **tx)
        .await?;
    send(s, tx, &db).await?;
    log_activity(
        tx,
        &db.team_id,
        &user.name,
        "database.updated",
        "info",
        &format!("Started moving instances of {}", db.name),
        label_of(&db),
        json!({"clusterId":db.cluster_id,"moves":n}),
    )
    .await?;
    Ok(json!({"ok":true,"moves":n,"clusterId":db.cluster_id}))
}

// Reconcile from observed pods, including after API restarts. A successful
// apply says only that the operator accepted its template, not that the
// disks are attached or that the database is serving again.
fn advance(v: &mut Value, status: &Value, now: i64) -> bool {
    let servers = v["servers"].clone();
    let read_servers = v["readServers"].clone();
    let mv = &mut v["move"];
    if mv["state"] != "moving" {
        return false;
    }
    let expired = now - mv["startedAt"].as_i64().unwrap_or_default() >= 30 * 60_000;
    let failed = expired || status["phase"] == "Failed";
    let rebuild = mv["rebuild"] == true;
    let Some(steps) = mv["steps"].as_array_mut() else {
        return false;
    };
    let reads_first = steps
        .iter()
        .any(|step| step["role"] == "read" && step["state"] != "done");
    let mut waiting = false;
    for step in steps {
        if step["state"] == "done" {
            continue;
        }
        let read = step["role"] == "read";
        let allowed = if read { &read_servers } else { &servers };
        let group = if read {
            &status["readReplicas"]
        } else {
            status
        };
        let member = group["members"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["name"] == step["member"]);
        if (!reads_first || read)
            && (!rebuild || status["replicaRebuild"] == true)
            && let Some(m) = member
            && m["ready"] == true
            && m["node"] != step["from"]
            && allowed
                .as_array()
                .is_some_and(|nodes| nodes.contains(&m["node"]))
        {
            step["state"] = json!("done");
            step["to"] = m["node"].clone();
            continue;
        }
        if !waiting {
            step["state"] = json!(if failed { "failed" } else { "moving" });
            waiting = true;
            if reads_first && !read && !failed {
                v["servers"] = v["readServers"].clone();
                return true;
            }
        }
    }
    if !waiting || failed {
        let mv = &mut v["move"];
        mv["finishedAt"] = json!(now);
        mv["state"] = json!(if waiting { "failed" } else { "done" });
        if waiting {
            mv["message"] = if expired {
                json!("The move timed out. Check where the instances are running.")
            } else {
                status["message"].clone()
            };
        }
        if rebuild {
            // A partially moved group may now have disks on both sets of
            // nodes. Keep both mountable and withdraw the rebuild request.
            if waiting {
                for step in mv["steps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect::<Vec<_>>()
                {
                    let key = if step["role"] == "read" {
                        "readServers"
                    } else {
                        "servers"
                    };
                    if let Some(nodes) = v[key].as_array_mut()
                        && !nodes.contains(&step["from"])
                    {
                        nodes.push(step["from"].clone());
                    }
                }
            }
            return true;
        }
    }
    false
}

pub(super) async fn observe(
    tx: &mut Transaction<'_, Postgres>,
    cluster: &str,
    id: &str,
    status: &Value,
    failed_spec: Option<&Value>,
) -> ApiResult<bool> {
    let Some(mut v) = sqlx::query_scalar::<_, Value>(
        "SELECT scheduling FROM pyo.databases WHERE id = $1 AND cluster_id = $2
         AND scheduling->'move'->>'state' = 'moving' FOR UPDATE",
    )
    .bind(id)
    .bind(cluster)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(false);
    };
    if let Some(spec) = failed_spec
        && ["servers", "readServers"]
            .iter()
            .any(|&key| v[key] != spec[key])
    {
        return Ok(false);
    }
    let before = v.clone();
    let resend = advance(&mut v, status, pyo_proto::now_ms());
    if v != before {
        sqlx::query("UPDATE pyo.databases SET scheduling = $2 WHERE id = $1")
            .bind(id)
            .bind(v)
            .execute(&mut **tx)
            .await?;
    }
    Ok(resend)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_move_needs_replication_and_reopens_source_on_timeout() {
        let mut v = json!({"servers":["b","c","d"],"move":{"state":"moving","startedAt":1,
            "rebuild":true,"steps":[{"member":"db-0","role":"replica","from":"a","state":"moving"}]}});
        let mut status = json!({"members":[{"name":"db-0","ready":true,"node":"d"}]});
        assert!(!advance(&mut v, &status, 20));
        assert_eq!(v["move"]["state"], "moving");
        let mut timeout = v.clone();
        assert!(advance(&mut timeout, &status, 2_000_000));
        assert_eq!(timeout["move"]["state"], "failed");
        assert_eq!(timeout["servers"], json!(["b", "c", "d", "a"]));
        status["replicaRebuild"] = json!(true);
        assert!(advance(&mut v, &status, 30));
        assert_eq!(v["move"]["state"], "done");
    }

    #[test]
    fn move_waits_for_healthy_reads_before_switching_writers() {
        let mut status = json!({
            "members":[{"name":"writer","node":"old","role":"primary","ready":true},
                {"name":"peer","node":"old","role":"replica","ready":true}],
            "readReplicas":{"members":[{"name":"reader","node":"old","ready":true}]}
        });
        let targets = Targets {
            matching: vec!["a".into(), "b".into()],
            available: vec!["a".into(), "b".into()],
        };
        let steps = plan(&status, &targets, 2, 1).unwrap();
        assert_eq!(
            steps
                .iter()
                .map(|s| s["member"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["reader", "peer", "writer"]
        );
        let mut v = json!({"readServers":["a","b"],"servers":["old"],
            "move":{"startedAt":1,"state":"moving","steps":steps}});
        let read = &mut status["readReplicas"]["members"][0];
        read["node"] = json!("b");
        read["ready"] = json!(false);
        assert!(!advance(&mut v, &status, 2));
        assert_eq!(v["servers"], json!(["old"]));
        status["readReplicas"]["members"][0]["ready"] = json!(true);
        assert!(advance(&mut v, &status, 3));
        assert_eq!(v["servers"], json!(["a", "b"]));
        assert!(!advance(&mut v, &status, 4));
        assert_eq!(v["move"]["steps"][0]["to"], "b");
        assert_eq!(v["move"]["steps"][2]["state"], "waiting");
        status["members"][1]["node"] = json!("a");
        status["members"][0]["node"] = json!("b");
        assert!(!advance(&mut v, &status, 5));
        assert_eq!(v["move"]["state"], "done");
        assert_eq!(v["move"]["finishedAt"], 5);
    }

    #[test]
    fn an_update_can_clear_placement_without_clearing_it_on_resize() {
        use crate::ops::Op;
        let parse = |patch: Value| {
            let mut v = json!({"op":"updateDatabase","id":"mdb_test"});
            v.as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            let Op::UpdateDatabase {
                placement,
                location,
                ..
            } = serde_json::from_value(v).unwrap()
            else {
                panic!()
            };
            (placement, location)
        };
        assert_eq!(parse(json!({"instances":3})), (None, None));
        assert_eq!(
            parse(json!({"placement":null,"location":null})),
            (Some(Placement::default()), Some(String::new()))
        );
        assert!(
            rule(
                Placement {
                    servers: vec![],
                    tags: vec!["a/b".into()]
                },
                String::new()
            )
            .is_err()
        );
    }
}
