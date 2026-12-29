//! Deploy hooks: `POST /api/hooks/deploy/{token}` deploys one service, or every
//! service of a project, with its current settings (Git services build their branch
//! head). For CI pipelines, a CMS publishing content, a cron job. A project's
//! hook skips stopped services.
//!
//! A service's hook may send `{"reference": "v1.2.3"}` (or a digest) to run
//! that tag of the service's own image ([`crate::deploy::check_reference`]).
//! `GET /api/hooks/deploy/{token}/{deploymentId}` says how a deploy the hook
//! started is doing, so CI can wait for it without an API key.
//!
//! The token is the only credential, so it's long and random; the dashboard
//! reveals it only to developers of the team.

use crate::error::Json;
use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    AppState,
    deploy::{self, DeployRequest},
    error::{ApiError, ApiResult},
    ids::{new_id, sha256_hex},
    ops::log_activity,
    ratelimit::{self, ClientIp},
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/deploy/{token}", post(trigger))
        .route("/deploy/{token}/{deployment_id}", get(status))
}

/// What a hook's POST may send. Nothing is fine too.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct HookBody {
    reference: Option<String>,
}

/// The body, read whatever its content type (`curl -d` sends a form's).
fn hook_body(body: &[u8]) -> ApiResult<HookBody> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(HookBody::default());
    }
    serde_json::from_slice(body).map_err(|_| {
        ApiError::bad_request(
            "Send nothing, or JSON with only a reference: {\"reference\": \"v1.2.3\"}.",
        )
    })
}

/// The hook a token belongs to: id, team, project, service, name. A wrong
/// token counts against the address; a right one is given back.
async fn hook_of(
    s: &AppState,
    ip: &str,
    token: &str,
) -> ApiResult<(String, String, String, Option<String>, String)> {
    ratelimit::take(&s.db, &[(ratelimit::DEPLOY_HOOK_WRONG_IP, ip)]).await?;
    let hook: Option<(String, String, String, Option<String>, String)> =
        sqlx::query_as("SELECT id, team_id, project_id, service_id, name FROM pyo.deploy_hooks WHERE token_hash = $1").bind(sha256_hex(token)).fetch_optional(&s.db).await?;
    let Some(hook) = hook else {
        return Err(ApiError::not_found("Deploy hook"));
    };
    ratelimit::forgive(&s.db, &ratelimit::DEPLOY_HOOK_WRONG_IP, ip).await?;
    Ok(hook)
}

async fn trigger(
    State(s): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(token): Path<String>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (hook_id, team_id, project_id, service_id, name) = hook_of(&s, &ip, &token).await?;
    let reference = hook_body(&body)?.reference;
    if let Some(r) = &reference {
        if service_id.is_none() {
            return Err(ApiError::bad_request(
                "This hook deploys a whole project. Use a service's hook to send a reference.",
            ));
        }
        deploy::check_reference(r)?;
    }
    // A runaway pipeline can't queue deploys without end.
    ratelimit::take(&s.db, &[(ratelimit::DEPLOY_HOOK_CALLS, &hook_id)]).await?;
    let services: Vec<(String, String, String)> = match &service_id {
        Some(a) => sqlx::query_as("SELECT id, name, status FROM pyo.services WHERE id = $1 AND NOT deleting").bind(a).fetch_all(&s.db).await?,
        None => sqlx::query_as("SELECT id, name, status FROM pyo.services WHERE project_id = $1 AND NOT deleting AND split IS NULL ORDER BY created_at").bind(&project_id).fetch_all(&s.db).await?,
    };
    let actor = format!("Deploy hook \"{name}\"");
    let (mut started, mut skipped) = (vec![], vec![]);
    for (id, service_name, status) in services {
        // A project's hook doesn't start services someone stopped; a service's own hook does.
        if service_id.is_none() && status == "stopped" {
            skipped.push(
                json!({ "serviceId": id, "service": service_name, "reason": "It's stopped." }),
            );
            continue;
        }
        // One transaction per service: a busy service doesn't stop the others.
        let mut tx = s.db.begin().await?;
        let dep = new_id("dpl");
        // While its traffic is split, the new version gets the deploy.
        let split = crate::splits::replaceable(&mut tx, &id).await?;
        match deploy::create(
            &mut tx,
            DeployRequest {
                deployment_id: &dep,
                service_id: split.as_deref().unwrap_or(&id),
                trigger: "deploy_hook",
                actor: &actor,
                rollback_of: None,
                retry_of: None,
                promote: None,
                commit: None,
                upload: None,
                reference: reference.as_deref(),
            },
        )
        .await
        {
            Ok(cluster) => {
                // Which hook started it: its status is that hook's to read.
                sqlx::query("UPDATE pyo.deployments SET data = jsonb_set(data, '{hookId}', to_jsonb($2::text)) WHERE id = $1")
                    .bind(&dep)
                    .bind(&hook_id)
                    .execute(&mut *tx)
                    .await?;
                let warning = deploy::warning_of(&mut tx, &dep).await?;
                tx.commit().await?;
                s.wake(&cluster).await;
                let mut one = json!({ "serviceId": id, "service": service_name, "deploymentId": dep });
                // A tag an older agent runs as a server has it.
                if let Some(w) = warning {
                    one["warning"] = json!(w);
                }
                started.push(one);
            }
            Err(e) => {
                // A refused reference is the request's fault: say so plainly.
                if reference.is_some() && e.status == StatusCode::BAD_REQUEST {
                    return Err(e);
                }
                skipped
                    .push(json!({ "serviceId": id, "service": service_name, "reason": e.message }))
            }
        }
    }
    s.wake(&format!("builders:{team_id}")).await;
    let mut tx = s.db.begin().await?;
    sqlx::query("UPDATE pyo.deploy_hooks SET last_used_at = now() WHERE id = $1")
        .bind(&hook_id)
        .execute(&mut *tx)
        .await?;
    let what = if service_id.is_some() {
        "service"
    } else {
        "project"
    };
    let with = reference
        .as_deref()
        .map(|r| format!(" with {}", deploy::reference_label(r)))
        .unwrap_or_default();
    log_activity(
        &mut tx,
        &team_id,
        &actor,
        "deployment.started",
        "info",
        &format!(
            "Deploy hook \"{name}\" started {} of the {what}'s deploys{with}",
            started.len()
        ),
        json!({ "kind": "project", "id": project_id, "label": name }),
        json!({ "projectId": project_id, "serviceId": service_id, "reference": reference }),
    )
    .await?;
    tx.commit().await?;
    let status = if started.is_empty() && !skipped.is_empty() {
        StatusCode::CONFLICT
    } else {
        StatusCode::ACCEPTED
    };
    Ok((
        status,
        Json(json!({ "ok": !started.is_empty(), "deployments": started, "skipped": skipped })),
    ))
}

/// How a deploy this hook started is doing: its status, whether it's done,
/// the digest it runs once known, and why it failed. Nothing else, and
/// nothing of a deploy the hook didn't start.
async fn status(
    State(s): State<AppState>,
    ClientIp(ip): ClientIp,
    Path((token, deployment_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (hook_id, ..) = hook_of(&s, &ip, &token).await?;
    // CI polls: often, yet not without end.
    ratelimit::take(&s.db, &[(ratelimit::DEPLOY_HOOK_STATUS, &hook_id)]).await?;
    let row: Option<(String, String, Value)> = sqlx::query_as(
        "SELECT service_id, status, data FROM pyo.deployments WHERE id = $1 AND data->>'hookId' = $2",
    )
    .bind(&deployment_id)
    .bind(&hook_id)
    .fetch_optional(&s.db)
    .await?;
    let Some((service_id, status, data)) = row else {
        return Err(ApiError::not_found("Deployment"));
    };
    Ok(Json(shown_status(&deployment_id, &service_id, &status, &data)))
}

/// A deployment as its hook sees it.
fn shown_status(deployment_id: &str, service_id: &str, status: &str, data: &Value) -> Value {
    let digest = [&data["pinnedImage"], &data["imageId"], &data["revision"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find_map(|i| i.rsplit_once('@').map(|(_, d)| d.to_owned()))
        .filter(|d| d.starts_with("sha256:"));
    let failure = data["failure"]["message"]
        .as_str()
        .filter(|m| !m.is_empty() && status == "failed");
    json!({
        "deploymentId": deployment_id,
        "serviceId": service_id,
        "status": status,
        "done": deploy::is_final(status),
        "imageDigest": digest,
        "failure": failure,
        // What to look out for: a tag an older agent runs as a server has
        // it, or one pulled fresh because its registry couldn't be reached.
        "warnings": data["warnings"].as_array().cloned().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn a_body_is_nothing_or_a_reference() {
        assert!(hook_body(b"").unwrap().reference.is_none());
        assert!(hook_body(b" \n").unwrap().reference.is_none());
        assert!(hook_body(b"{}").unwrap().reference.is_none());
        assert_eq!(
            hook_body(br#"{"reference":"v1.2.3"}"#).unwrap().reference.as_deref(),
            Some("v1.2.3")
        );
        // The repository isn't the hook's to change, nor anything else.
        assert!(hook_body(br#"{"image":"registry.example.com/other"}"#).is_err());
        assert!(hook_body(br#"{"reference":"v1","image":"x"}"#).is_err());
        assert!(hook_body(b"reference=v1").is_err());
    }

    #[test]
    fn status_shows_only_the_deploys_outcome() {
        let data = json!({
            "pinnedImage": format!("registry.example.com/app@{D}"),
            "imageId": format!("registry.example.com/app@{D}"),
            "failure": { "message": "" },
            "actor": "Deploy hook \"ci\"",
            "source": { "type": "image", "image": "registry.example.com/app", "reference": "web" },
            "events": [{ "message": "pulled" }],
        });
        let v = shown_status("dpl_a", "svc_a", "succeeded", &data);
        assert_eq!(
            v,
            json!({ "deploymentId": "dpl_a", "serviceId": "svc_a", "status": "succeeded", "done": true, "imageDigest": D, "failure": null, "warnings": [] })
        );
        // Pulled fresh: the digest the pods ran, and why it wasn't known before.
        let w = "Couldn't ask the registry what tag web of registry.example.com/app is now (it couldn't be reached). The servers pull the tag fresh instead, and Pyo records its digest once it runs.";
        let v = shown_status(
            "dpl_a",
            "svc_a",
            "succeeded",
            &json!({ "revision": "registry.example.com/app:web", "imageId": format!("registry.example.com/app@{D}"), "tagUnresolved": true, "warnings": [w] }),
        );
        assert_eq!((&v["imageDigest"], &v["warnings"]), (&json!(D), &json!([w])));
        // Still going: no digest yet.
        let v = shown_status("dpl_a", "svc_a", "pulling", &json!({ "revision": "registry.example.com/app:web" }));
        assert_eq!(v["done"], false);
        assert_eq!(v["imageDigest"], Value::Null);
        // A digest deploy knows its digest from the start.
        let v = shown_status("dpl_a", "svc_a", "queued", &json!({ "revision": format!("registry.example.com/app@{D}") }));
        assert_eq!(v["imageDigest"], D);
        let v = shown_status("dpl_a", "svc_a", "failed", &json!({ "failure": { "message": "The image wasn't found." } }));
        assert_eq!(v["failure"], "The image wasn't found.");
    }
}
