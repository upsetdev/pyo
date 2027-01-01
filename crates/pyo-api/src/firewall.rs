//! The firewall's rules, and the WAF's settings, per service
//! (pyo-proto's firewall.rs says how they're checked): sent to the agent
//! with each deploy and, when they change, to every running service on the
//! cluster at once (`SyncFirewall`), with the WAF's engine installed or
//! removed first as the cluster's services need it (bundles.rs). A command
//! gets them as they are when it's handed to the agent (routes.rs
//! `refresh`). A deploy they changed under after that may have written the
//! older ones, so its service gets them once more ([`resend_if_changed`]).

use pyo_proto::{
    Command, DeploySpec, FirewallSync, FirewallTarget,
    firewall::{
        BEHIND, Firewall, FirewallRule, MAX_POLICY_CIDRS, MAX_RATE_LIMITS, MAX_RULES, MAX_SOURCES,
        RateLimit, is_country, policy_size, preset, rate_limit_cost,
    },
};
use serde_json::Value;
use sqlx::{Postgres, Transaction};

use crate::error::{ApiError, ApiResult};

/// A source as stored: an address range ("203.0.113.7" becomes
/// "203.0.113.7/32"), an upper-case country code, or a preset's name
/// ("cloudflare", any case).
pub fn normalize_source(s: &str) -> ApiResult<String> {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    if let Some(p) = preset(&lower) {
        return Ok(p.name.to_owned());
    }
    if s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic()) {
        let cc = s.to_ascii_uppercase();
        if cc == "EU" || cc == "XX" || cc == "ZZ" {
            return Err(ApiError::bad_request(format!("{cc} isn't a country.")));
        }
        return Ok(cc);
    }
    crate::deploy::normalize_cidr(s).ok_or_else(|| {
        ApiError::bad_request(format!(
            "{s:?} isn't an IP address, a range (203.0.113.0/24), a two-letter country code or a preset ({}).",
            pyo_proto::firewall::PRESETS
                .iter()
                .map(|p| p.name)
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })
}

/// A rule as stored, from what was asked: its action, operator, sources
/// (normalized, as `normalize_source`) and limit. Any client is "in" with no
/// sources; a rule lists addresses and ranges, or countries, not both.
pub fn check_rule(
    action: &str,
    operator: &str,
    sources: &[String],
    requests: Option<u32>,
    per: Option<&str>,
) -> ApiResult<FirewallRule> {
    if !matches!(action, "allow" | "block" | "rateLimit") {
        return Err(ApiError::bad_request(
            "A rule's action is \"allow\", \"block\" or \"rateLimit\".",
        ));
    }
    if !matches!(operator, "in" | "notIn") {
        return Err(ApiError::bad_request(
            "A rule's operator is \"in\" or \"notIn\".",
        ));
    }
    if sources.len() > MAX_SOURCES {
        return Err(ApiError::bad_request(format!(
            "A rule lists at most {MAX_SOURCES} values."
        )));
    }
    let mut out: Vec<String> = vec![];
    for s in sources {
        let s = normalize_source(s)?;
        if !out.contains(&s) {
            out.push(s);
        }
    }
    if out.is_empty() && operator == "notIn" {
        return Err(ApiError::bad_request("\"notIn\" needs at least one value."));
    }
    let countries = out.iter().filter(|s| is_country(s)).count();
    if countries > 0 && countries < out.len() {
        return Err(ApiError::bad_request(
            "List addresses and ranges, or countries, not both: make two rules.",
        ));
    }
    let limit = if action == "rateLimit" {
        if countries > 0 {
            return Err(ApiError::bad_request("Rate limits can't match countries."));
        }
        if out.iter().any(|s| preset(s).is_some_and(|p| p.cdn)) {
            return Err(ApiError::bad_request(
                "Rate limits can't use a CDN's list: it holds more ranges than a rate limit takes.",
            ));
        }
        let ranges: usize = out
            .iter()
            .map(|s| preset(s).map_or(1, |p| p.fixed.len()))
            .sum();
        if operator == "notIn" && ranges > 1 {
            return Err(ApiError::bad_request(
                "A rate limit with \"notIn\" takes one address or range.",
            ));
        }
        let requests =
            requests.ok_or_else(|| ApiError::bad_request("A rate limit needs \"requests\"."))?;
        if !(1..=1_000_000).contains(&requests) {
            return Err(ApiError::bad_request(
                "A rate limit is between 1 and 1,000,000 requests.",
            ));
        }
        let per = per.unwrap_or("minute");
        if !matches!(per, "second" | "minute") {
            return Err(ApiError::bad_request(
                "A rate limit is per \"second\" or \"minute\".",
            ));
        }
        Some(RateLimit {
            requests,
            per: per.to_owned(),
        })
    } else {
        None
    };
    Ok(FirewallRule {
        id: String::new(),
        action: action.to_owned(),
        operator: operator.to_owned(),
        sources: out,
        limit,
    })
}

type Row = (
    String,
    String,
    String,
    Vec<String>,
    Option<i32>,
    Option<String>,
);

fn rule_of((id, action, operator, sources, requests, per): Row) -> FirewallRule {
    let limit = match (requests, per) {
        (Some(n), Some(per)) => Some(RateLimit {
            requests: n.max(0) as u32,
            per,
        }),
        _ => None,
    };
    FirewallRule {
        id,
        action,
        operator,
        sources,
        limit,
    }
}

/// A service's firewall: its rules, in order.
pub async fn for_service(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
) -> ApiResult<Firewall> {
    let rules: Vec<Row> = sqlx::query_as("SELECT id, action, operator, sources, requests, per FROM pyo.firewall_rules WHERE service_id = $1 ORDER BY position, created_at, id")
        .bind(service_id)
        .fetch_all(&mut **tx)
        .await?;
    let behind: Option<String> =
        sqlx::query_scalar("SELECT behind_cdn FROM pyo.services WHERE id = $1")
            .bind(service_id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    let mut fw = Firewall {
        rules: rules.into_iter().map(rule_of).collect(),
        behind,
        ..Default::default()
    };
    with_presets(tx, &mut fw).await;
    Ok(fw)
}

/// The current ranges of the CDNs a firewall names, with it.
pub async fn with_presets(tx: &mut Transaction<'_, Postgres>, fw: &mut Firewall) {
    let named = fw.named_presets();
    if named.iter().any(|n| preset(n).is_some_and(|p| p.cdn)) {
        let all = crate::cdn::current(&mut **tx).await;
        fw.presets = crate::cdn::only(&all, &named);
    }
}

/// A CDN a service can be behind: one of [`BEHIND`].
pub fn check_behind(cdn: Option<&str>) -> ApiResult<Option<String>> {
    match cdn {
        None | Some("") => Ok(None),
        Some(c) if BEHIND.contains(&c) => Ok(Some(c.to_owned())),
        Some(_) => Err(ApiError::bad_request(format!(
            "A service can be behind {}.",
            BEHIND
                .iter()
                .map(|c| format!("\"{c}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// A firewall's policies fit: at most [`MAX_POLICY_CIDRS`] ranges in all,
/// its presets expanded.
pub fn check_size(fw: &Firewall) -> ApiResult<()> {
    let n = policy_size(fw);
    if n > MAX_POLICY_CIDRS {
        return Err(ApiError::conflict(format!(
            "These rules would list {n} address ranges in all (CDN lists counted by their ranges), more than the {MAX_POLICY_CIDRS} a service's firewall takes. Use fewer CDN lists, or combine rules."
        )));
    }
    Ok(())
}

/// A service can take one more rule (`adding`), or this one changed
/// (`changing`): at most `MAX_RULES`, and its rate limits within what the
/// proxy takes.
pub async fn check_count(
    tx: &mut Transaction<'_, Postgres>,
    service_id: &str,
    rule: &FirewallRule,
    changing: Option<&str>,
) -> ApiResult<()> {
    let fw = for_service(tx, service_id).await?;
    let others: Vec<&FirewallRule> = fw
        .rules
        .iter()
        .filter(|r| Some(r.id.as_str()) != changing)
        .collect();
    if changing.is_none() && others.len() >= MAX_RULES {
        return Err(ApiError::conflict(format!(
            "A service's firewall can have at most {MAX_RULES} rules. Combine addresses into ranges, or remove rules first."
        )));
    }
    let cost: usize = others
        .iter()
        .copied()
        .chain([rule])
        .filter(|r| r.rate_limits())
        .map(rate_limit_cost)
        .sum();
    if cost > MAX_RATE_LIMITS {
        return Err(ApiError::conflict(format!(
            "A service's rate limits take at most {MAX_RATE_LIMITS} addresses or ranges in all (\"any client\" takes 2). Combine addresses into ranges first."
        )));
    }
    // With it, as it would be.
    let mut next = Firewall {
        rules: fw
            .rules
            .iter()
            .filter(|r| Some(r.id.as_str()) != changing)
            .cloned()
            .chain([rule.clone()])
            .collect(),
        behind: fw.behind.clone(),
        ..Default::default()
    };
    with_presets(tx, &mut next).await;
    check_size(&next)
}

/// A rule in words, for the activity log: "Block if client IP is in
/// 203.0.113.0/24".
pub fn describe(r: &FirewallRule) -> String {
    let action = match r.action.as_str() {
        "allow" => "Allow".to_owned(),
        "block" => "Block".to_owned(),
        _ => match &r.limit {
            Some(l) => format!("Rate limit to {} a {}", l.requests, l.per),
            None => "Rate limit".to_owned(),
        },
    };
    if r.any() {
        return match (&r.limit, r.rate_limits()) {
            (Some(l), true) => format!("Rate limit any client to {} a {}", l.requests, l.per),
            _ => format!("{action} any client"),
        };
    }
    let field = if r.has_countries() {
        "country"
    } else {
        "client IP"
    };
    let shown = |s: &String| match preset(s) {
        Some(p) => p.label.to_owned(),
        None => match s.split_once('/') {
            Some((a, "32")) if !a.contains(':') => a.to_owned(),
            Some((a, "128")) => a.to_owned(),
            _ => s.clone(),
        },
    };
    let op = if r.negated() { "is not in" } else { "is in" };
    let mut list = r
        .sources
        .iter()
        .take(3)
        .map(shown)
        .collect::<Vec<_>>()
        .join(", ");
    if r.sources.len() > 3 {
        list.push_str(&format!(" and {} more", r.sources.len() - 3));
    }
    format!("{action} if {field} {op} {list}")
}

/// The WAF for a deploy or a sync: none while no service on the cluster has
/// its WAF on (its engine isn't there); else the service's, which is off
/// for a service that hasn't turned it on (the agent then rebuilds the
/// engine's settings without its routes).
async fn waf_for(
    tx: &mut Transaction<'_, Postgres>,
    engine: bool,
    service_id: &str,
) -> ApiResult<Option<pyo_proto::Waf>> {
    Ok(if engine {
        Some(crate::waf::for_service(tx, service_id).await?)
    } else {
        None
    })
}

/// A service's firewall and WAF as they are now (`waf_for`).
pub async fn current(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    service_id: &str,
) -> ApiResult<(Firewall, Option<pyo_proto::Waf>)> {
    let engine = crate::waf::wanted(tx, cluster_id).await?;
    Ok((
        for_service(tx, service_id).await?,
        waf_for(tx, engine, service_id).await?,
    ))
}

/// What a firewall sync applies to each service on the cluster, or to
/// `only` one: its live deployment's routes and ports, or, before one has
/// succeeded, its newest's (a first rollout under way, or one that failed
/// and left its objects). The agent skips those with nothing there yet.
async fn targets(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    engine: bool,
    only: Option<&str>,
) -> ApiResult<Vec<FirewallTarget>> {
    let rows: Vec<(String, Value, bool, Value, i64, Value)> = sqlx::query_as(
        "SELECT a.id, d.spec, p.network_isolation, coalesce(a.spec->'domains', '[]'), a.routes_revision,
                jsonb_build_object('requestTimeout', a.spec->'requestTimeout')
           FROM pyo.services a JOIN pyo.projects p ON p.id = a.project_id
           JOIN LATERAL (SELECT spec FROM pyo.deployments
                          WHERE service_id = a.id AND (a.current_deployment_id IS NULL OR id = a.current_deployment_id)
                          ORDER BY created_at DESC, id DESC LIMIT 1) d ON true
          WHERE a.cluster_id = $1 AND NOT a.deleting AND ($2::text IS NULL OR a.id = $2)",
    )
    .bind(cluster_id)
    .bind(only)
    .fetch_all(&mut **tx)
    .await?;
    let mut targets = vec![];
    for (service_id, spec, isolation, domains, routes_revision, timeout) in rows {
        let firewall = for_service(tx, &service_id).await?;
        // Only what routes are made of: the live deployment's service and
        // ports (never its variables), and the service's domains.
        let Ok(service) = serde_json::from_value(spec["service"].clone()) else {
            continue;
        };
        targets.push(FirewallTarget {
            service,
            project_id: spec["projectId"].as_str().unwrap_or("").to_owned(),
            ports: serde_json::from_value(spec["ports"].clone()).unwrap_or_default(),
            domains: crate::routes::domain_specs(&domains),
            routes_revision,
            request_timeout: crate::routes::request_timeout(&timeout),
            compression: false,
            idle_timeout: None,
            split: None,
            network_isolation: isolation,
            firewall,
            waf: waf_for(tx, engine, &service_id).await?,
            site: serde_json::from_value(spec["site"].clone()).unwrap_or_default(),
        });
    }
    Ok(targets)
}

/// Send the firewall and WAF as they now stand to every service on the
/// cluster (`targets`), with the WAF's engine installed first when a
/// service there has its WAF on, or removed after the routes stop using it
/// when none has.
pub async fn sync(tx: &mut Transaction<'_, Postgres>, cluster_id: &str) -> ApiResult<()> {
    let engine = crate::waf::wanted(tx, cluster_id).await?;
    let targets = targets(tx, cluster_id, engine, None).await?;
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM pyo.clusters WHERE id = $1")
            .bind(cluster_id)
            .fetch_optional(&mut **tx)
            .await?;
    // A cluster that isn't connected gets it with its next deploys (and the
    // command waits in its queue meanwhile).
    if status.is_some() {
        // The agent runs these in this order (a sync takes turns with the
        // WAF's bundle): the engine's install before routes point at it, its
        // removal after they no longer do.
        if engine {
            crate::bundles::sync_waf(tx, cluster_id, true).await?;
        }
        crate::deploy::enqueue(
            tx,
            cluster_id,
            Command::SyncFirewall(Box::new(FirewallSync {
                targets,
                waf: engine,
            })),
        )
        .await?;
        if !engine {
            crate::bundles::sync_waf(tx, cluster_id, false).await?;
        }
    }
    Ok(())
}

/// A deployment has written its service's routes, or ended: when the
/// service's firewall or WAF isn't what the deployment was handed out with
/// (routes.rs `refresh`), it may have put the older one in place after the
/// change's own sync, so the service gets it as it is now. Only that
/// service: the agent leaves the others as they are. Whether it was queued.
pub async fn resend_if_changed(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    service_id: &str,
    deployment_id: &str,
) -> ApiResult<bool> {
    let (had, had_waf): (Value, Value) = sqlx::query_as(
        "SELECT coalesce(spec->'firewall', 'null'), coalesce(spec->'waf', 'null') FROM pyo.deployments WHERE id = $1",
    )
    .bind(deployment_id)
    .fetch_one(&mut **tx)
    .await?;
    let had: Option<Firewall> = serde_json::from_value(had).map_err(anyhow::Error::from)?;
    let had_waf: Option<pyo_proto::Waf> =
        serde_json::from_value(had_waf).map_err(anyhow::Error::from)?;
    if (had.unwrap_or_default(), had_waf) == current(tx, cluster_id, service_id).await? {
        return Ok(false);
    }
    let engine = crate::waf::wanted(tx, cluster_id).await?;
    let targets = targets(tx, cluster_id, engine, Some(service_id)).await?;
    if targets.is_empty() {
        return Ok(false);
    }
    crate::deploy::enqueue(
        tx,
        cluster_id,
        Command::SyncFirewall(Box::new(FirewallSync {
            targets,
            waf: engine,
        })),
    )
    .await?;
    Ok(true)
}

/// Fill in a deploy's firewall (none without rules) and WAF
/// (`waf_for`).
pub async fn fill(
    tx: &mut Transaction<'_, Postgres>,
    cluster_id: &str,
    service_id: &str,
    spec: &mut DeploySpec,
) -> ApiResult<()> {
    let (f, waf) = current(tx, cluster_id, service_id).await?;
    spec.firewall = (!f.is_unrestricted()).then_some(f);
    spec.waf = waf;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources() {
        assert_eq!(normalize_source(" de ").unwrap(), "DE");
        assert_eq!(normalize_source("203.0.113.7").unwrap(), "203.0.113.7/32");
        assert_eq!(
            normalize_source("203.0.113.7/24").unwrap(),
            "203.0.113.0/24"
        );
        assert_eq!(normalize_source("2001:db8::1/32").unwrap(), "2001:db8::/32");
        assert_eq!(normalize_source(" Cloudflare ").unwrap(), "cloudflare");
        assert_eq!(normalize_source("tailnet").unwrap(), "tailnet");
        assert!(
            normalize_source("Germany").is_err()
                && normalize_source("10.0.0.0/33").is_err()
                && normalize_source("EU").is_err()
        );
    }

    #[test]
    fn rules() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let r = check_rule(
            "block",
            "notIn",
            &v(&["203.0.113.7", "203.0.113.7/32"]),
            None,
            None,
        )
        .unwrap();
        assert_eq!((r.sources, r.limit), (v(&["203.0.113.7/32"]), None));
        assert!(
            check_rule("block", "notIn", &[], None, None).is_err(),
            "not in nothing"
        );
        assert!(
            check_rule("block", "in", &v(&["DE", "10.0.0.0/8"]), None, None).is_err(),
            "mixed"
        );
        assert!(
            check_rule("rateLimit", "in", &v(&["DE"]), Some(10), None).is_err(),
            "countries"
        );
        assert!(
            check_rule(
                "rateLimit",
                "notIn",
                &v(&["10.0.0.0/8", "10.1.0.0/16"]),
                Some(10),
                None
            )
            .is_err()
        );
        assert!(
            check_rule("rateLimit", "in", &[], None, None).is_err(),
            "no limit"
        );
        assert!(check_rule("rateLimit", "in", &[], Some(10), Some("hour")).is_err());
        let r = check_rule("rateLimit", "in", &[], Some(10), Some("second")).unwrap();
        assert_eq!(
            r.limit,
            Some(RateLimit {
                requests: 10,
                per: "second".into()
            })
        );
        assert_eq!(describe(&r), "Rate limit any client to 10 a second");
        assert!(check_rule("skip", "in", &[], None, None).is_err());
        // Presets: next to addresses, never next to countries.
        let r = check_rule(
            "block",
            "notIn",
            &v(&["Cloudflare", "203.0.113.7"]),
            None,
            None,
        )
        .unwrap();
        assert_eq!(r.sources, v(&["cloudflare", "203.0.113.7/32"]));
        assert_eq!(
            describe(&r),
            "Block if client IP is not in Cloudflare, 203.0.113.7"
        );
        assert!(check_rule("block", "in", &v(&["cloudflare", "DE"]), None, None).is_err());
        // Rate limits: your networks, not a CDN's list.
        assert!(check_rule("rateLimit", "in", &v(&["bunny"]), Some(10), None).is_err());
        assert!(check_rule("rateLimit", "in", &v(&["private"]), Some(10), None).is_ok());
        assert!(check_rule("rateLimit", "notIn", &v(&["tailnet"]), Some(10), None).is_err());
        assert_eq!(
            check_behind(Some("cloudflare")).unwrap().as_deref(),
            Some("cloudflare")
        );
        assert_eq!(check_behind(None).unwrap(), None);
        assert!(check_behind(Some("fastly")).is_err());
        assert_eq!(
            describe(&check_rule("block", "notIn", &v(&["DE", "FR"]), None, None).unwrap()),
            "Block if country is not in DE, FR"
        );
        assert_eq!(
            describe(
                &check_rule(
                    "allow",
                    "in",
                    &v(&["203.0.113.7", "2001:db8::/32"]),
                    None,
                    None
                )
                .unwrap()
            ),
            "Allow if client IP is in 203.0.113.7, 2001:db8::/32"
        );
    }
}

#[cfg(test)]
mod rollout_tests {
    use pyo_proto::DeploymentProgress;
    use serde_json::json;

    use super::*;
    use crate::{AppState, auth::User, ids::new_id, ops::run_json};

    /// A rule (or the WAF) changed while a deployment is under way is in
    /// place after it, however the deployment ends.
    /// DATABASE_URL=… cargo test -p pyo-api -- --ignored firewall::
    #[test]
    #[ignore = "needs DATABASE_URL (a throwaway Postgres)"]
    fn a_change_during_a_deployment_is_enforced() {
        crate::teamsec_tests::run_big(run());
    }

    struct T {
        s: AppState,
        user: User,
        cluster: String,
        svc: String,
    }

    impl T {
        async fn op(&self, op: Value) {
            run_json(&self.s, &self.user, op)
                .await
                .map_err(|e| e.message)
                .unwrap();
        }
        async fn deploy(&self) -> String {
            let id = new_id("dpl");
            self.op(json!({ "op": "deploy", "serviceId": self.svc, "deploymentId": id, "trigger": "manual" })).await;
            id
        }
        async fn block(&self, id: &str, source: &str) {
            self.op(json!({ "op": "addFirewallRule", "id": id, "serviceId": self.svc, "action": "block", "operator": "in", "sources": [source] })).await;
        }
        async fn unblock(&self, id: &str) {
            self.op(json!({ "op": "removeFirewallRule", "id": id })).await;
        }
        /// The commands of a kind queued since the last look, as the agent
        /// gets them.
        async fn handed(&self, kind: &str) -> Vec<Value> {
            let mut rows: Vec<(Value, i64)> = sqlx::query_as(
                "UPDATE pyo.commands SET status = 'sent' WHERE cluster_id = $1 AND status = 'pending'
                 RETURNING command, (extract(epoch FROM created_at) * 1000000)::bigint",
            )
            .bind(&self.cluster)
            .fetch_all(&self.s.db)
            .await
            .unwrap();
            rows.sort_by_key(|r| r.1);
            let mut out = vec![];
            for (mut c, _) in rows {
                crate::routes::refresh(&self.s.db, &mut c).await.unwrap();
                if c["kind"] == kind {
                    out.push(c);
                }
            }
            out
        }
        async fn report(&self, deployment: &str, status: &str, rolled_back: Option<bool>) {
            let p = DeploymentProgress {
                status: status.into(),
                rolled_back,
                ..Default::default()
            };
            crate::deploy::apply_progress(&self.s, &self.cluster, deployment, p)
                .await
                .map_err(|e| e.message)
                .unwrap();
        }
        /// The one firewall sync queued since the last look is for this
        /// service only: its sources blocked, and its WAF's mode.
        async fn resent(&self) -> (Vec<String>, Option<String>) {
            let syncs = self.handed("sync_firewall").await;
            assert_eq!(syncs.len(), 1, "one sync");
            let targets = syncs[0]["targets"].as_array().unwrap();
            assert_eq!(targets.len(), 1, "only the service that was deployed");
            assert_eq!(targets[0]["service"]["serviceId"], json!(self.svc));
            assert_eq!(targets[0]["ports"][0]["publicPort"], 9100);
            (blocked(&targets[0]), waf(&targets[0]))
        }
    }

    fn blocked(t: &Value) -> Vec<String> {
        t["firewall"]["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| r["sources"][0].as_str().unwrap().to_owned())
            .collect()
    }

    fn waf(t: &Value) -> Option<String> {
        t["waf"]["settings"]["mode"].as_str().map(str::to_owned)
    }

    async fn run() {
        let db = sqlx::PgPool::connect(&std::env::var("DATABASE_URL").expect("DATABASE_URL"))
            .await
            .unwrap();
        crate::migrate::run(&db).await.unwrap();
        crate::vault::init(crate::vault::Vault::new(
            db.clone(),
            crate::vault::Provider::from_env(),
        ));
        let run = new_id("t");
        let id = |kind: &str| format!("{kind}_{run}");
        let (user, team, cluster, project) = (id("usr"), id("team"), id("cl"), id("prj"));
        let q = |sql: &'static str| sqlx::query(sql);
        q("INSERT INTO pyo.users (id, email, name, password_hash) VALUES ($1, $1 || '@fw.test', 'ci', '')")
            .bind(&user).execute(&db).await.unwrap();
        q("INSERT INTO pyo.teams (id, name, slug) VALUES ($1, $1, $1)")
            .bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.members (id, team_id, user_id, email, role, status) VALUES ($1, $2, $3, $3 || '@fw.test', 'developer', 'active')")
            .bind(id("mem")).bind(&team).bind(&user).execute(&db).await.unwrap();
        q("INSERT INTO pyo.clusters (id, team_id, name, agent_token_hash, status, last_seen_at) VALUES ($1, $2, $1, $1, 'connected', now())")
            .bind(&cluster).bind(&team).execute(&db).await.unwrap();
        q("INSERT INTO pyo.projects (id, team_id, name, namespace) VALUES ($1, $2, 'shop', $3)")
            .bind(&project).bind(&team).bind(project.replace('_', "-")).execute(&db).await.unwrap();
        for (svc, name, port) in [(id("svc"), "db", 9100), (id("svc_o"), "other", 9200)] {
            let spec = json!({
                "name": name, "workloadKind": "Deployment", "replicas": 1,
                "source": { "type": "image", "image": "ghcr.io/acme/db", "reference": "v1" },
                "ports": [{ "name": "raw", "containerPort": 9000, "protocol": "TCP", "exposure": "loadbalancer", "publicPort": port, "proxy": {} }],
                "domains": [], "env": [], "resources": {}, "healthCheck": { "type": "none" },
            });
            q("INSERT INTO pyo.services (id, team_id, project_id, cluster_id, name, spec, status) VALUES ($1, $2, $3, $4, $5, $6, 'stopped')")
                .bind(&svc).bind(&team).bind(&project).bind(&cluster).bind(name).bind(&spec).execute(&db).await.unwrap();
            // The other one runs already.
            if name == "other" {
                let live = id("dpl_o");
                let made = crate::deploy::build_spec(&live, &svc, &project, &project.replace('_', "-"), &spec, &[])
                    .map_err(|e| e.message)
                    .unwrap();
                q("INSERT INTO pyo.deployments (id, team_id, project_id, service_id, cluster_id, status, data, spec) VALUES ($1, $2, $3, $4, $5, 'succeeded', '{}', $6)")
                    .bind(&live).bind(&team).bind(&project).bind(&svc).bind(&cluster).bind(serde_json::to_value(&made).unwrap()).execute(&db).await.unwrap();
                q("UPDATE pyo.services SET current_deployment_id = $2, status = 'running' WHERE id = $1")
                    .bind(&svc).bind(&live).execute(&db).await.unwrap();
            }
        }
        let t = T {
            s: crate::sandbox::e2e::test_state(db.clone()),
            user: User {
                id: user.clone(),
                name: "ci".into(),
                email: format!("{user}@fw.test"),
                timezone: "UTC".into(),
                is_admin: false,
                must_set_up: false,
                key: None,
            },
            cluster,
            svc: id("svc"),
        };
        let (r1, r2, r3) = (id("fwr_1"), id("fwr_2"), id("fwr_3"));
        let (a, b, c) = ("203.0.113.1/32", "203.0.113.2/32", "203.0.113.3/32");

        // The first deployment, with the agent already: a rule added now
        // goes to it at once, again once its routes are written, and when
        // it's live.
        let first = t.deploy().await;
        let sent = t.handed("deploy").await;
        assert!(blocked(&sent[0]).is_empty());
        t.report(&first, "applying", None).await;
        assert!(t.handed("sync_firewall").await.is_empty(), "no change yet");
        t.block(&r1, a).await;
        let own = t.handed("sync_firewall").await;
        let of = |s: &str| {
            let all = own[0]["targets"].as_array().unwrap();
            all.iter().find(|x| x["service"]["serviceId"] == s).map(blocked)
        };
        assert_eq!(of(&t.svc), Some(vec![a.to_owned()]), "its first deployment");
        assert_eq!(of(&id("svc_o")), Some(vec![]), "the one running");
        t.report(&first, "starting", None).await;
        assert_eq!(t.resent().await.0, [a]);
        t.report(&first, "succeeded", None).await;
        assert_eq!(t.resent().await.0, [a]);

        // Nothing changed: nothing more is sent.
        let second = t.deploy().await;
        assert_eq!(blocked(&t.handed("deploy").await[0]), [a]);
        for status in ["applying", "starting", "succeeded"] {
            t.report(&second, status, None).await;
        }
        assert!(t.handed("sync_firewall").await.is_empty(), "no change");

        // A rule added before the agent takes the deployment (a build, a
        // wait for a database): it goes out with it, and with the version
        // it falls back to.
        let third = t.deploy().await;
        t.block(&r2, b).await;
        let sent = t.handed("deploy").await;
        assert_eq!(blocked(&sent[0]), [a, b]);
        assert_eq!(blocked(&sent[0]["fallback"]), [a, b], "the version before");
        // One taken away after that, and the deployment fails: the version
        // put back has the rule, the service doesn't.
        t.unblock(&r2).await;
        t.report(&third, "applying", None).await;
        t.report(&third, "rolling_back", None).await;
        t.handed("sync_firewall").await;
        t.report(&third, "failed", Some(true)).await;
        assert_eq!(t.resent().await.0, [a]);

        // The WAF the same way, and a deployment that's cancelled.
        let fourth = t.deploy().await;
        t.handed("deploy").await;
        t.op(json!({ "op": "setServiceWaf", "serviceId": t.svc, "mode": "block" })).await;
        t.block(&r3, c).await;
        t.handed("sync_firewall").await;
        t.report(&fourth, "cancelled", Some(true)).await;
        let (sources, mode) = t.resent().await;
        assert_eq!((sources, mode.as_deref()), (vec![a.to_owned(), c.to_owned()], Some("block")));

        q("DELETE FROM pyo.teams WHERE id = $1").bind(&team).execute(&db).await.unwrap();
        q("DELETE FROM pyo.users WHERE id = $1").bind(&user).execute(&db).await.unwrap();
    }
}
