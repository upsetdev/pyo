//! The tunnel loop's steps against the fake Cloudflare account: the tunnel
//! made, taken back or made again, records switched and put back exactly,
//! only Pyo's own records deleted, the certificate issued, and the health
//! it shows.

use serde_json::json;

use super::*;
use crate::cloudflare::tests::{Dns, Fake, MARK, rec};

const TARGET: &str = "00000000-0000-4000-8000-000000000001.cfargotunnel.com";

fn row() -> Row {
    Row {
        cluster_id: "cl_1".into(),
        team_id: "team_1".into(),
        account_id: "acct1".into(),
        tunnel_name: "pyo-cl_1-abc123".into(),
        state: "creating".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_tunnel_is_made_taken_back_or_made_again() {
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    let mut r = row();
    let (t, again) = ensure_tunnel(&cf, &r, "abc123").await.unwrap();
    assert_eq!(t.name, "pyo-cl_1-abc123");
    assert!(!again);
    // A pass that stopped before keeping its id: the same tunnel, not a second.
    let (same, _) = ensure_tunnel(&cf, &r, "abc123").await.unwrap();
    assert_eq!(same.id, t.id);
    assert_eq!(cf.tunnel_list().len(), 1);
    // Kept: read, not made.
    r.tunnel_id = Some(t.id.clone());
    let (kept, again) = ensure_tunnel(&cf, &r, "abc123").await.unwrap();
    assert_eq!((kept.id.as_str(), again), (t.id.as_str(), false));
    // Deleted by hand in Cloudflare: a new one, with a name of its own.
    cf.tunnels.lock().unwrap()[0].1.deleted = true;
    let (new, again) = ensure_tunnel(&cf, &r, "abc123").await.unwrap();
    assert!(again);
    assert_ne!(new.id, t.id);
    // Its name is free again once the old one is deleted.
    assert_eq!(new.name, "pyo-cl_1-abc123");
    // Taken by a live one (a pass that stopped halfway): the next name.
    r.tunnel_id = Some("00000000-0000-4000-8000-00000000ffff".into());
    let (third, again) = ensure_tunnel(&cf, &r, "abc123").await.unwrap();
    assert!(again);
    assert_eq!(third.name, "pyo-cl_1-abc123-2");
}

#[tokio::test]
async fn someone_elses_tunnel_is_never_taken() {
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    cf.tunnels.lock().unwrap().push((
        "acct1".into(),
        tunnel::Tunnel {
            id: "11111111-2222-4333-8444-555555555555".into(),
            name: "pyo-cl_1-zzz999".into(),
            ..Default::default()
        },
    ));
    let (t, _) = ensure_tunnel(&cf, &row(), "abc123").await.unwrap();
    assert_eq!(t.name, "pyo-cl_1-abc123");
    assert_ne!(t.id, "11111111-2222-4333-8444-555555555555");
}

#[tokio::test]
async fn a_free_name_switches_without_asking() {
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    let out = switch_record(&cf, "z1", "blog.example.com", TARGET, false, MARK)
        .await
        .unwrap();
    let Switched::Done { record, previous } = out else {
        panic!("{out:?}")
    };
    assert_eq!(
        (record.kind.as_str(), record.content.as_str(), record.proxied),
        ("CNAME", TARGET, true)
    );
    assert_eq!(record.comment.as_deref(), Some(MARK));
    assert!(previous.is_empty());
    // Again: nothing more to do.
    let again = switch_record(&cf, "z1", "blog.example.com", TARGET, false, MARK)
        .await
        .unwrap();
    assert!(matches!(again, Switched::Done { ref previous, .. } if previous.is_empty()));
    assert_eq!(cf.at("z1").len(), 1);
}

#[tokio::test]
async fn pyos_own_direct_record_goes_without_asking_and_isnt_kept() {
    let mine = rec("m1", "A", "blog.example.com", "203.0.113.7", Some(MARK));
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]).with("z1", mine);
    let out = switch_record(&cf, "z1", "blog.example.com", TARGET, false, MARK)
        .await
        .unwrap();
    assert!(matches!(out, Switched::Done { ref previous, .. } if previous.is_empty()));
    let now = cf.at("z1");
    assert_eq!(now.len(), 1);
    assert_eq!(now[0].kind, "CNAME");
}

#[tokio::test]
async fn someone_elses_record_asks_first_then_is_kept_and_put_back_exactly() {
    let mut theirs = rec("t1", "A", "blog.example.com", "198.51.100.9", Some("by hand"));
    theirs.proxied = true;
    let mx = rec("x1", "MX", "blog.example.com", "mail.example.com", None);
    let other = rec("o1", "A", "shop.example.com", "198.51.100.9", None);
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)])
        .with("z1", theirs.clone())
        .with("z1", mx.clone())
        .with("z1", other.clone());
    cf.ttls.lock().unwrap().insert("t1".into(), 300);
    // Asked first: nothing changes.
    let out = switch_record(&cf, "z1", "blog.example.com", TARGET, false, MARK)
        .await
        .unwrap();
    assert_eq!(out, Switched::Confirm(vec![theirs.clone()]));
    assert_eq!(cf.at("z1").len(), 3);
    // Replaced: kept as it was, every field.
    let Switched::Done { record, previous } =
        switch_record(&cf, "z1", "blog.example.com", TARGET, true, MARK)
            .await
            .unwrap()
    else {
        panic!("not switched")
    };
    assert_eq!(previous.len(), 1);
    let k = &previous[0];
    assert_eq!(
        (k.kind.as_str(), k.content.as_str(), k.proxied, k.ttl, k.comment.as_deref()),
        ("A", "198.51.100.9", true, 300, Some("by hand"))
    );
    // Other types and names stay.
    let names: Vec<String> = cf.at("z1").iter().map(|r| r.id.clone()).collect();
    assert!(names.contains(&"x1".to_owned()) && names.contains(&"o1".to_owned()));
    // Switch back: Pyo's CNAME goes, the kept record comes back as it was.
    let made = revert_record(&cf, "z1", "blog.example.com", Some(&record.id), &previous, Some("203.0.113.7"), MARK)
        .await
        .unwrap();
    assert_eq!(made, None, "a kept record wins over the public IP");
    let back: Vec<Record> = cf
        .at("z1")
        .into_iter()
        .filter(|r| r.name == "blog.example.com" && r.kind != "MX")
        .collect();
    assert_eq!(back.len(), 1);
    assert_eq!(
        (back[0].kind.as_str(), back[0].content.as_str(), back[0].proxied, back[0].comment.as_deref()),
        ("A", "198.51.100.9", true, Some("by hand"))
    );
    assert_eq!(cf.ttls.lock().unwrap().get(&back[0].id), Some(&300));
}

#[tokio::test]
async fn switching_back_without_a_kept_record() {
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    let Switched::Done { record, .. } =
        switch_record(&cf, "z1", "blog.example.com", TARGET, false, MARK)
            .await
            .unwrap()
    else {
        panic!("not switched")
    };
    // Public ports: Pyo's own A record to the cluster.
    let made = revert_record(&cf, "z1", "blog.example.com", Some(&record.id), &[], Some("203.0.113.7"), MARK)
        .await
        .unwrap()
        .expect("an A record");
    assert_eq!((made.kind.as_str(), made.content.as_str()), ("A", "203.0.113.7"));
    assert_eq!(made.comment.as_deref(), Some(MARK));
    assert_eq!(cf.at("z1").len(), 1);
    // Neither: the name is left empty.
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    let Switched::Done { record, .. } =
        switch_record(&cf, "z1", "blog.example.com", TARGET, false, MARK)
            .await
            .unwrap()
    else {
        panic!("not switched")
    };
    assert_eq!(
        revert_record(&cf, "z1", "blog.example.com", Some(&record.id), &[], None, MARK)
            .await
            .unwrap(),
        None
    );
    assert!(cf.at("z1").is_empty());
}

#[tokio::test]
async fn a_cname_changed_by_hand_is_left_when_switching_back() {
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    let Switched::Done { record, .. } =
        switch_record(&cf, "z1", "blog.example.com", TARGET, false, MARK)
            .await
            .unwrap()
    else {
        panic!("not switched")
    };
    // Someone took the comment off: no longer Pyo's.
    for (_, r) in cf.records.lock().unwrap().iter_mut() {
        r.comment = Some("mine now".into());
    }
    revert_record(&cf, "z1", "blog.example.com", Some(&record.id), &[], None, MARK)
        .await
        .unwrap();
    assert_eq!(cf.at("z1").len(), 1, "not Pyo's to delete");
}

#[tokio::test]
async fn a_cname_to_an_old_tunnel_is_repointed() {
    let old = rec("c1", "CNAME", "blog.example.com", "old.cfargotunnel.com", Some(MARK));
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]).with("z1", old);
    let out = switch_record(&cf, "z1", "blog.example.com", TARGET, false, MARK)
        .await
        .unwrap();
    assert!(matches!(out, Switched::Done { .. }));
    let now = cf.at("z1");
    assert_eq!(now.len(), 1);
    assert_eq!(now[0].content, TARGET);
    assert_eq!(now[0].id, "c1", "repointed in place");
    assert!(cf.emptied().is_empty());
}

/// The calls that changed records, in order.
fn writes(cf: &Fake) -> Vec<String> {
    cf.calls()
        .into_iter()
        .filter(|c| ["create", "overwrite", "delete", "proxy"].iter().any(|w| c.starts_with(w)))
        .collect()
}

#[tokio::test]
async fn a_name_never_goes_without_a_record() {
    // Someone's proxied A and AAAA and an MX: the AAAA goes first (a CNAME
    // can't share the name), then the A becomes the CNAME in place.
    let mut a = rec("a1", "A", "blog.example.com", "198.51.100.9", Some("by hand"));
    a.proxied = true;
    let mut v6 = rec("v1", "AAAA", "blog.example.com", "2001:db8::9", None);
    v6.proxied = true;
    let mx = rec("x1", "MX", "blog.example.com", "mail.example.com", None);
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)])
        .with("z1", v6.clone())
        .with("z1", a.clone())
        .with("z1", mx.clone());
    cf.ttls.lock().unwrap().insert("v1".into(), 600);
    let Switched::Done { record, previous } =
        switch_record(&cf, "z1", "blog.example.com", TARGET, true, MARK)
            .await
            .unwrap()
    else {
        panic!("not switched")
    };
    assert_eq!(record.id, "a1", "the A became the CNAME");
    assert_eq!(
        (record.kind.as_str(), record.content.as_str(), record.proxied, record.comment.as_deref()),
        ("CNAME", TARGET, true, Some(MARK))
    );
    assert_eq!(
        writes(&cf),
        ["delete z1 v1".to_owned(), format!("overwrite z1 a1 CNAME blog.example.com {TARGET}")]
    );
    assert_eq!(previous.len(), 2, "both kept: {previous:?}");
    assert!(cf.emptied().is_empty(), "{:?}", cf.emptied());

    // Back: the CNAME becomes the A in place, then the AAAA is made again.
    revert_record(&cf, "z1", "blog.example.com", Some(&record.id), &previous, None, MARK)
        .await
        .unwrap();
    assert!(cf.emptied().is_empty(), "{:?}", cf.emptied());
    let mut back = cf.at("z1");
    back.sort_by(|x, y| x.kind.cmp(&y.kind));
    assert_eq!(back.len(), 3);
    assert_eq!(back[0], a, "the A, as it was, with its own id");
    assert_eq!(
        (back[1].kind.as_str(), back[1].content.as_str(), back[1].proxied, back[1].comment.as_deref()),
        ("AAAA", "2001:db8::9", true, None)
    );
    assert_eq!(cf.ttls.lock().unwrap().get(&back[1].id), Some(&600));
    assert_eq!(back[2], mx);
}

#[tokio::test]
async fn a_cname_in_the_way_is_edited_in_place_both_ways() {
    let theirs = rec("c9", "CNAME", "blog.example.com", "shop.example.net", Some("by hand"));
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]).with("z1", theirs.clone());
    cf.ttls.lock().unwrap().insert("c9".into(), 300);
    let Switched::Done { record, previous } =
        switch_record(&cf, "z1", "blog.example.com", TARGET, true, MARK)
            .await
            .unwrap()
    else {
        panic!("not switched")
    };
    assert_eq!(record.id, "c9");
    revert_record(&cf, "z1", "blog.example.com", Some(&record.id), &previous, Some("203.0.113.7"), MARK)
        .await
        .unwrap();
    assert_eq!(cf.at("z1"), vec![theirs], "as it was, the public IP not used");
    assert_eq!(cf.ttls.lock().unwrap().get("c9"), Some(&300));
    assert!(writes(&cf).iter().all(|w| w.starts_with("overwrite")), "{:?}", writes(&cf));
    assert!(cf.emptied().is_empty());
}

#[tokio::test]
async fn several_dns_only_records_leave_one_answering() {
    // DNS-only A, A and AAAA: an A stays (most visitors ask for A) until
    // it becomes the CNAME. The other two go first.
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)])
        .with("z1", rec("v1", "AAAA", "blog.example.com", "2001:db8::9", None))
        .with("z1", rec("a1", "A", "blog.example.com", "198.51.100.9", None))
        .with("z1", rec("a2", "A", "blog.example.com", "198.51.100.10", None));
    let Switched::Done { record, previous } =
        switch_record(&cf, "z1", "blog.example.com", TARGET, true, MARK)
            .await
            .unwrap()
    else {
        panic!("not switched")
    };
    assert_eq!(record.id, "a1");
    let w = writes(&cf);
    assert_eq!(w.len(), 3, "{w:?}");
    assert!(w[..2].iter().all(|c| c.starts_with("delete")) && w[2].starts_with("overwrite z1 a1 CNAME"), "{w:?}");
    assert!(cf.emptied().is_empty());
    assert_eq!(previous.len(), 3);
    revert_record(&cf, "z1", "blog.example.com", Some(&record.id), &previous, None, MARK)
        .await
        .unwrap();
    assert!(cf.emptied().is_empty());
    let mut back: Vec<(String, String)> = cf.at("z1").into_iter().map(|r| (r.kind, r.content)).collect();
    back.sort();
    assert_eq!(
        back,
        [
            ("A".to_owned(), "198.51.100.10".to_owned()),
            ("A".to_owned(), "198.51.100.9".to_owned()),
            ("AAAA".to_owned(), "2001:db8::9".to_owned())
        ]
    );
}

#[tokio::test]
async fn switching_back_to_the_public_ip_edits_pyos_cname_in_place() {
    let mine = rec("m1", "A", "blog.example.com", "203.0.113.7", Some(MARK));
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]).with("z1", mine);
    let Switched::Done { record, previous } =
        switch_record(&cf, "z1", "blog.example.com", TARGET, false, MARK)
            .await
            .unwrap()
    else {
        panic!("not switched")
    };
    assert_eq!(record.id, "m1", "Pyo's own A became the CNAME");
    assert!(previous.is_empty());
    let made = revert_record(&cf, "z1", "blog.example.com", Some(&record.id), &[], Some("203.0.113.7"), MARK)
        .await
        .unwrap()
        .expect("Pyo's A record");
    assert_eq!(
        (made.id.as_str(), made.kind.as_str(), made.content.as_str(), made.proxied, made.comment.as_deref()),
        ("m1", "A", "203.0.113.7", false, Some(MARK))
    );
    assert!(writes(&cf).iter().all(|w| w.starts_with("overwrite")), "{:?}", writes(&cf));
    assert!(cf.emptied().is_empty());
}

#[tokio::test]
async fn a_record_gone_meanwhile_is_made_new() {
    // Listed, then deleted by hand before Pyo's edit: the name is free.
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    let gone = Kept {
        id: "g1".into(),
        kind: "CNAME".into(),
        name: "blog.example.com".into(),
        content: TARGET.into(),
        proxied: true,
        ttl: 1,
        comment: Some(MARK.into()),
    };
    assert_eq!(cf.overwrite("z1", "g1", &gone).await, Err(CfError::NotFound));
    // Switching back when Pyo's CNAME is already gone: the kept record is made.
    let kept = Kept {
        comment: Some("by hand".into()),
        kind: "A".into(),
        content: "198.51.100.9".into(),
        proxied: false,
        ..gone
    };
    revert_record(&cf, "z1", "blog.example.com", Some("g1"), std::slice::from_ref(&kept), None, MARK)
        .await
        .unwrap();
    let now = cf.at("z1");
    assert_eq!((now.len(), now[0].content.as_str()), (1, "198.51.100.9"));
}

#[tokio::test]
async fn the_certificate_is_issued_for_the_names_with_a_key_kept_here() {
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    let names = vec!["*.example.com".to_owned(), "example.com".to_owned()];
    let (cert, key) = issue(&cf, &names).await.unwrap();
    assert!(key.contains("PRIVATE KEY"));
    let issued = cf.certs.lock().unwrap().clone();
    assert_eq!(issued, vec![(cert.id.clone(), names.clone(), false)]);
    // Without SSL and Certificates:Edit: said plainly.
    let mut cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    cf.no_certs = vec!["z1".into()];
    let e = issue(&cf, &names).await.unwrap_err();
    assert_eq!(
        e.to_string(),
        "Cloudflare refused the token: give the token SSL and Certificates:Edit on the tunnel's zones."
    );
}

#[test]
fn health_from_both_views() {
    let agent = |w: i64, r: i64| json!({ "replicas": w, "readyReplicas": r });
    // No read of Cloudflare's view yet: starting while it's new, then Pyo
    // can't reach Cloudflare (a pass failed, or none read it in time).
    assert_eq!(health(&json!({}), &json!({}), true, false), "starting");
    assert_eq!(health(&json!({}), &agent(2, 2), true, true), "unknown");
    assert_eq!(health(&json!({}), &agent(2, 2), false, false), "unknown");
    assert_eq!(health(&json!({ "status": "healthy" }), &agent(2, 2), false, false), "connected");
    assert_eq!(health(&json!({ "status": "healthy" }), &agent(2, 2), true, true), "connected");
    assert_eq!(health(&json!({ "status": "healthy" }), &agent(2, 1), false, false), "degraded");
    assert_eq!(health(&json!({ "status": "degraded" }), &agent(2, 2), false, false), "degraded");
    assert_eq!(health(&json!({ "status": "inactive" }), &agent(2, 0), true, false), "starting");
    assert_eq!(health(&json!({ "status": "down" }), &agent(2, 0), false, false), "down");
    assert_eq!(health(&json!({ "status": "inactive" }), &json!({}), false, false), "down");
}

#[test]
fn a_new_tunnel_shows_starting_until_cloudflare_is_read() {
    let row = |young: bool, error: Value| {
        json!({ "state": "creating", "error": error, "cfStatus": {}, "agentStatus": {}, "young": young })
    };
    // Just turned on: starting, never "can't reach Cloudflare".
    assert_eq!(shown(&row(true, Value::Null))["health"], "starting");
    // Pyo tried and Cloudflare said no, or no read came in 5 minutes.
    assert_eq!(shown(&row(true, json!("Cloudflare refused the token.")))["health"], "unknown");
    assert_eq!(shown(&row(false, Value::Null))["health"], "unknown");
    // Being removed: says so, whatever Cloudflare said.
    let mut r = row(true, Value::Null);
    r["state"] = json!("removing");
    assert_eq!(shown(&r)["health"], "removing");
}

#[test]
fn connectors_say_why_in_plain_words() {
    let pods = json!([
        // An older agent sent Kubernetes' own word.
        { "server": "server-1", "ready": false, "reason": "ImagePullBackOff" },
        { "server": "server-2", "ready": false, "reason": pyo_proto::KEEPS_STOPPING },
        { "server": "server-3", "ready": false, "reason": "OOMKilled" },
        { "server": "server-4", "ready": false, "reason": "ContainerCreating" },
        { "server": "server-5", "ready": true },
    ]);
    let row = json!({ "state": "ready", "error": null, "cfStatus": {}, "agentStatus": { "pods": pods } });
    let reasons: Vec<Value> = shown(&row)["connectors"].as_array().unwrap().iter().map(|c| c["reason"].clone()).collect();
    assert_eq!(
        reasons,
        [
            json!(pyo_proto::CANT_DOWNLOAD_IMAGE),
            json!(pyo_proto::KEEPS_STOPPING),
            json!(pyo_proto::NOT_RUNNING_YET),
            Value::Null,
            Value::Null,
        ]
    );
}

#[test]
fn domains_take_the_tunnel_certificate_and_give_it_back() {
    // Switching with a certificate already issued: kept, both paths answer.
    let mut d = json!({ "id": "dom_1", "hostname": "blog.example.com", "tlsMode": "auto", "tls": "issued", "tunnel": "switching" });
    assert!(!take_certificate(&mut d, "crt_t"));
    assert_eq!(d["tlsMode"], "auto");
    // Switched: the tunnel's, the old one kept.
    d["tunnel"] = json!("on");
    assert!(take_certificate(&mut d, "crt_t"));
    assert_eq!((d["tlsMode"].as_str(), d["certificateId"].as_str()), (Some("custom"), Some("crt_t")));
    assert_eq!(d["tlsModeBefore"], "auto");
    assert!(!take_certificate(&mut d, "crt_t"), "already");
    leave_tunnel(&mut d);
    assert_eq!(d["tlsMode"], "auto");
    assert!(d.get("certificateId").is_none() && d.get("tunnel").is_none() && d.get("tlsModeBefore").is_none());
    // Not issued yet (a new domain): the tunnel's at once, even while switching.
    let mut d = json!({ "id": "dom_2", "hostname": "new.example.com", "tlsMode": "auto", "tls": "pending", "tunnel": "switching" });
    assert!(take_certificate(&mut d, "crt_t"));
    // An uploaded one comes back with its own id.
    let mut d = json!({ "id": "dom_3", "hostname": "up.example.com", "tlsMode": "custom", "certificateId": "crt_mine", "tunnel": "on" });
    assert!(take_certificate(&mut d, "crt_t"));
    leave_tunnel(&mut d);
    assert_eq!((d["tlsMode"].as_str(), d["certificateId"].as_str()), (Some("custom"), Some("crt_mine")));
}

#[test]
fn a_domain_live_through_the_tunnel_drops_its_old_error() {
    // The direct DNS check's error from before the switch.
    let mut d = json!({ "id": "dom_1", "hostname": "blog.example.com", "status": "pending_dns", "tunnel": "on",
                        "error": "blog.example.com doesn't resolve yet. Point it at the cluster's ingress." });
    live(&mut d);
    assert_eq!(d["status"], "active");
    assert!(d.get("error").is_none(), "{d}");
}

#[test]
fn free_names_are_one_label_under_the_default_domain() {
    assert!(under_default("web-shop.example.com", "example.com"));
    assert!(under_default("Web-Shop.Example.com", "example.com"));
    assert!(!under_default("a.web-shop.example.com", "example.com"), "the wildcard covers one level");
    assert!(!under_default("example.com", "example.com"));
    assert!(!under_default("web.notexample.com", "example.com"));
    assert!(!under_default("web.example.com.evil.net", "example.com"));
}

#[test]
fn free_names_get_their_own_route_and_no_wildcard() {
    // A free name under the default domain is routed by name, like one
    // switched by hand. Nothing routes the rest of the default domain.
    let routes = tunnel::ingress(&["web-shop.example.com".into(), "blog.example.com".into()]);
    let names: Vec<&str> = routes["ingress"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["hostname"].as_str())
        .collect();
    assert_eq!(names, ["web-shop.example.com", "blog.example.com"]);
}

// ── Rotating ───────────────────────────────────────────────────────────────

/// A tunnel whose connectors Cloudflare lists, two connections each.
fn listing(clients: &[&str]) -> tunnel::Tunnel {
    tunnel::Tunnel {
        id: "00000000-0000-4000-8000-000000000001".into(),
        connections: clients
            .iter()
            .flat_map(|c| [*c, *c])
            .map(|c| tunnel::Connection {
                client_id: c.into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

/// The agent's report at `at` (ms): `pods` connector pods, `ready` of them ready.
fn report(at: i64, pods: usize, ready: usize) -> Value {
    let list: Vec<Value> = (0..pods)
        .map(|i| json!({ "server": "server-1", "ready": i < ready }))
        .collect();
    json!({ "tunnelId": "t", "replicas": 2, "readyReplicas": ready.min(2), "pods": list, "at": at })
}

fn rotation(old: &[&str]) -> Rotation {
    Rotation {
        tunnel_id: "00000000-0000-4000-8000-000000000001".into(),
        old: old.iter().map(|c| c.to_string()).collect(),
        at: 1_000_000,
        connected_at: None,
    }
}

#[test]
fn the_old_connectors_stay_until_the_new_ones_are_connected() {
    let r = rotation(&["old-a", "old-b"]);
    let t0 = r.at;
    // Just rotated: the new pods aren't up. Nothing is cut.
    let next = rotation_next(&r, &listing(&["old-a", "old-b"]), &report(t0, 3, 2), t0 + 5_000);
    assert_eq!(next, RotationNext::Wait(r.clone()));
    // One new connector of the two the agent runs: still waiting.
    let next = rotation_next(&r, &listing(&["old-a", "old-b", "new-a"]), &report(t0 + 9_000, 3, 2), t0 + 10_000);
    assert_eq!(next, RotationNext::Wait(r.clone()));
    // Both new ones connected: noted, but the report is from before that,
    // when an old pod may still have been serving.
    let RotationNext::Wait(seen) =
        rotation_next(&r, &listing(&["old-b", "new-a", "new-b"]), &report(t0 + 19_000, 2, 2), t0 + 20_000)
    else {
        panic!("cut on a report from before the new connectors")
    };
    assert_eq!(seen.connected_at, Some(t0 + 20_000));
    // A later report with an old pod still stopping: waiting.
    let next = rotation_next(&seen, &listing(&["old-b", "new-a", "new-b"]), &report(t0 + 25_000, 3, 2), t0 + 30_000);
    assert!(matches!(next, RotationNext::Wait(_)), "{next:?}");
    // A later report with only the two new pods, both ready: what's left
    // of the old connectors is cut, only that.
    let next = rotation_next(&seen, &listing(&["old-b", "new-a", "new-b"]), &report(t0 + 35_000, 2, 2), t0 + 40_000);
    assert_eq!(next, RotationNext::Cut(vec!["old-b".into()]));
}

#[test]
fn old_connectors_that_left_by_themselves_end_the_rotation() {
    let r = rotation(&["old-a", "old-b"]);
    let next = rotation_next(&r, &listing(&["new-a", "new-b"]), &report(r.at, 2, 2), r.at + 60_000);
    assert_eq!(next, RotationNext::Cut(vec![]));
    // A tunnel with no connector when it rotated: nothing to wait for.
    let empty = rotation(&[]);
    assert_eq!(rotation_next(&empty, &listing(&[]), &json!({}), empty.at), RotationNext::Cut(vec![]));
}

#[test]
fn the_old_connectors_are_cut_after_the_wait_whatever_runs() {
    let r = rotation(&["old-a", "old-b"]);
    let listed = listing(&["old-a", "old-b"]);
    let just_before = r.at + ROTATE_CUT_SECS * 1000 - 1;
    assert!(matches!(rotation_next(&r, &listed, &json!({}), just_before), RotationNext::Wait(_)));
    let after = r.at + ROTATE_CUT_SECS * 1000;
    assert_eq!(
        rotation_next(&r, &listed, &json!({}), after),
        RotationNext::Cut(vec!["old-a".into(), "old-b".into()])
    );
}

#[test]
fn ready_pods_without_new_connectors_cut_nothing() {
    // The agent shows two ready pods, but Cloudflare lists no new
    // connector (they lost their connections): the old ones are all
    // that serves.
    let mut r = rotation(&["old-a", "old-b"]);
    r.connected_at = Some(r.at + 10_000);
    let next = rotation_next(&r, &listing(&["old-a", "new-a"]), &report(r.at + 30_000, 2, 2), r.at + 40_000);
    assert!(matches!(next, RotationNext::Wait(_)), "{next:?}");
    // No report from the agent at all: only the wait ends it.
    let next = rotation_next(&r, &listing(&["old-a", "new-a", "new-b"]), &json!({}), r.at + 40_000);
    assert!(matches!(next, RotationNext::Wait(_)), "{next:?}");
}

#[test]
fn a_rotation_is_kept_as_json_and_read_back() {
    let mut r = rotation(&["old-a"]);
    r.connected_at = Some(5);
    let v = json!(r);
    assert_eq!(v, json!({ "tunnelId": r.tunnel_id, "old": ["old-a"], "at": 1_000_000, "connectedAt": 5 }));
    let row = Row { rotation: Some(v), ..row() };
    assert_eq!(pending_rotation(&row), Some(r));
    assert_eq!(pending_rotation(&Row { rotation: Some(json!("nonsense")), ..row }), None);
}

#[test]
fn a_rotation_shows_until_it_is_over() {
    let r = json!({ "state": "ready", "error": null, "cfStatus": {}, "agentStatus": {}, "rotating": true });
    assert_eq!(shown(&r)["rotating"], true);
    let r = json!({ "state": "ready", "error": null, "cfStatus": {}, "agentStatus": {} });
    assert_eq!(shown(&r)["rotating"], false);
}

#[tokio::test]
async fn one_connector_is_cut_and_the_others_stay() {
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    let (t, _) = ensure_tunnel(&cf, &row(), "abc123").await.unwrap();
    cf.connectors(&t.id, &["old-a", "new-a", "new-b"]);
    cf.drop_connector("acct1", &t.id, "old-a").await.unwrap();
    assert_eq!(cf.connected(&t.id), ["new-a", "new-b"]);
    assert!(!cf.calls().iter().any(|c| c.starts_with("drop connections")));
}

#[test]
fn both_paths_stay_until_the_edge_and_resolvers_have_the_new_record() {
    let kept = |proxied: bool, ttl: u32, kind: &str| tunnel::Kept {
        id: "r1".into(),
        kind: kind.into(),
        name: "blog.example.com".into(),
        content: "203.0.113.7".into(),
        proxied,
        ttl,
        comment: None,
    };
    // Nothing replaced, or a proxied record: Cloudflare's edge only (it took
    // up to 35 seconds in the traffic test).
    assert_eq!(grace_secs(&[]), 90);
    assert_eq!(grace_secs(&[kept(true, 1, "A")]), 90);
    // A DNS-only record stays in resolvers for its TTL ("auto" is 300).
    assert_eq!(grace_secs(&[kept(false, 1, "A")]), 330);
    assert_eq!(grace_secs(&[kept(false, 3600, "CNAME"), kept(false, 60, "AAAA")]), 3630);
    assert_eq!(grace_secs(&[kept(false, 30, "A")]), 90);
    // Records that don't answer for a website don't count.
    assert_eq!(grace_secs(&[kept(false, 3600, "TXT")]), 90);
}

#[test]
fn a_domain_moved_back_keeps_the_tunnel_until_the_edge_and_resolvers_follow() {
    let put_back = |proxied: bool| tunnel::Kept {
        id: "r1".into(),
        kind: "A".into(),
        name: "blog.example.com".into(),
        content: "203.0.113.7".into(),
        proxied,
        ttl: 1,
        comment: None,
    };
    // A proxied record put back keeps Cloudflare's addresses: its edge only.
    assert_eq!(back_grace_secs(&[put_back(true)]), 90);
    // A DNS-only one (or the cluster's own A record, or none at all):
    // resolvers keep Cloudflare's answer for the proxied CNAME (TTL 300).
    assert_eq!(back_grace_secs(&[put_back(false)]), 330);
    assert_eq!(back_grace_secs(&[put_back(true), put_back(false)]), 330);
    assert_eq!(back_grace_secs(&[]), 330);
    // Never shorter than the move to the tunnel waits for the edge.
    assert!(back_grace_secs(&[put_back(true)]) >= grace_secs(&[]));
}

#[test]
fn a_domain_off_the_tunnel_forgets_it_was_leaving() {
    let mut d = json!({ "id": "d1", "hostname": "blog.example.com", "tunnel": "switching", "tunnelLeaving": 1, "tunnelLate": LATE_OUT, "tlsMode": "custom", "tlsModeBefore": "auto" });
    leave_tunnel(&mut d);
    assert!(d.get("tunnel").is_none() && d.get(LEAVING).is_none() && d.get(LATE).is_none(), "{d}");
    assert_eq!(d["tlsMode"], "auto");
}

#[test]
fn finish_now_only_ends_a_switch_waiting_for_the_edge() {
    let waiting = json!({ "id": "d1", "hostname": HOST, "tunnel": "switching", "tunnelLate": LATE_IN });
    assert!(can_finish(&waiting, "tunnel", "created"));
    // The record hasn't moved yet, or waits for a yes: nothing to finish.
    assert!(!can_finish(&waiting, "direct", "switching"));
    assert!(!can_finish(&waiting, "direct", "conflict"));
    // Already only through the tunnel, or on its way off it.
    assert!(!can_finish(&json!({ "tunnel": "on" }), "tunnel", "created"));
    assert!(!can_finish(&json!({ "tunnel": "switching", "tunnelLeaving": 1 }), "tunnel", "created"));
}

#[test]
fn switch_back_gives_the_domains_own_certificate_back_at_once() {
    // On the tunnel with its Origin CA certificate; Let's Encrypt's before.
    let mut d = json!({ "id": "d1", "hostname": "blog.example.com", "tunnel": "on", "tunnelLate": LATE_IN,
                        "tlsMode": "custom", "certificateId": "crt_tunnel", "tlsModeBefore": "auto" });
    assert!(linger_on_tunnel(&mut d, 42));
    assert_eq!((d["tunnel"].as_str(), d[LEAVING].as_i64()), (Some("switching"), Some(42)), "{d}");
    assert_eq!(d["tlsMode"], "auto", "direct visitors get a public certificate: {d}");
    assert!(d.get("certificateId").is_none() && d.get("tlsModeBefore").is_none() && d.get(LATE).is_none(), "{d}");
    // The loop doesn't take the tunnel's certificate again while it leaves.
    assert!(!take_certificate(&mut d, "crt_tunnel"));
    assert_eq!(d["tlsMode"], "auto");
    // An uploaded certificate comes back as it was.
    let mut d = json!({ "id": "d1", "hostname": "blog.example.com", "tunnel": "switching",
                        "tlsMode": "custom", "certificateId": "crt_tunnel", "tlsModeBefore": "custom", "certificateIdBefore": "crt_own" });
    assert!(linger_on_tunnel(&mut d, 42));
    assert_eq!((d["tlsMode"].as_str(), d["certificateId"].as_str()), (Some("custom"), Some("crt_own")));
    // No HTTPS before: the tunnel's certificate stays until it's released
    // (the connector only speaks HTTPS), then goes as before.
    let mut d = json!({ "id": "d1", "hostname": "blog.example.com", "tunnel": "switching",
                        "tlsMode": "custom", "certificateId": "crt_tunnel", "tlsModeBefore": "off" });
    assert!(!linger_on_tunnel(&mut d, 42), "nothing for the routes: {d}");
    assert_eq!(d["certificateId"], "crt_tunnel");
    leave_tunnel(&mut d);
    assert_eq!(d["tlsMode"], "off");
    assert!(d.get("certificateId").is_none());
}

// ── Cloudflare's edge ──────────────────────────────────────────────────────

const HOST: &str = "app.example.com";
const NONCE: &str = "0123456789abcdef0123456789abcdef";

/// Cloudflare's edge over the fake account. From `follows_at` until
/// `leaves_at` (seconds after the record moved) it sends the name to the
/// tunnel, where the connector goes by the routes the fake account keeps
/// for it: the first rule whose hostname and path match. Before and after,
/// the old way. `now` is the pass's time. `script`, when set, answers in
/// turn instead (an edge whose locations disagree for a while).
struct FakeEdge<'a> {
    cf: &'a Fake,
    tunnel: String,
    follows_at: Option<i64>,
    leaves_at: Option<i64>,
    now: std::cell::Cell<i64>,
    probes: std::cell::Cell<usize>,
    script: std::cell::RefCell<std::collections::VecDeque<bool>>,
}

impl Edge for FakeEdge<'_> {
    async fn through_tunnel(&self, host: &str, nonce: &str) -> bool {
        self.probes.set(self.probes.get() + 1);
        if let Some(a) = self.script.borrow_mut().pop_front() {
            return a;
        }
        let now = self.now.get();
        if !self.follows_at.is_some_and(|t| now >= t) || self.leaves_at.is_some_and(|t| now >= t) {
            return false;
        }
        let config = self.cf.configs.lock().unwrap().get(&self.tunnel).map(|c| c.1.clone()).unwrap_or_default();
        let path = tunnel::probe_path(nonce);
        let rule = config["ingress"].as_array().into_iter().flatten().find(|r| {
            r["hostname"].as_str().is_none_or(|h| h == host)
                && r["path"].as_str().is_none_or(|p| regex::Regex::new(p).unwrap().is_match(&path))
        });
        rule.is_some_and(|r| r["service"] == json!(format!("http_status:{}", tunnel::PROBE_STATUS)))
    }

    fn gap(&self) -> Duration {
        Duration::ZERO
    }
}

/// The fake account with a tunnel routing [`HOST`], its probe rule under `nonce`.
async fn edge_account(nonce: &str) -> (Fake, String) {
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]);
    let (t, _) = ensure_tunnel(&cf, &row(), "abc123").await.unwrap();
    cf.put_config("acct1", &t.id, &tunnel::ingress_with_probe(&[HOST.to_owned()], nonce))
        .await
        .unwrap();
    (cf, t.id)
}

fn fake_edge<'a>(cf: &'a Fake, tunnel: &str, follows_at: Option<i64>, leaves_at: Option<i64>) -> FakeEdge<'a> {
    FakeEdge {
        cf,
        tunnel: tunnel.to_owned(),
        follows_at,
        leaves_at,
        now: 0.into(),
        probes: 0.into(),
        script: Default::default(),
    }
}

/// The loop's passes every 30 s from the record's move up to `until`: what
/// each decided.
async fn passes(edge: &FakeEdge<'_>, through: bool, floor: i64, until: i64) -> Vec<(i64, EdgeNext)> {
    let mut out = vec![];
    for t in (0..=until).step_by(30) {
        edge.now.set(t);
        out.push((t, edge_next(edge, HOST, NONCE, through, t, floor).await));
    }
    out
}

fn first(v: &[(i64, EdgeNext)], what: EdgeNext) -> Option<i64> {
    v.iter().find(|(_, n)| *n == what).map(|(t, _)| *t)
}

#[tokio::test]
async fn a_slow_edge_keeps_both_paths_until_it_answers_through_the_tunnel() {
    // The real test on 2026-11-29: the edge sent visitors through the
    // tunnel 122 s after the record moved. Closing the direct path at the
    // 90 s floor gave 2 s of 404.
    let (cf, tunnel) = edge_account(NONCE).await;
    let edge = fake_edge(&cf, &tunnel, Some(122), None);
    let v = passes(&edge, true, grace_secs(&[]), 300).await;
    assert_eq!(first(&v, EdgeNext::Go), Some(150), "{v:?}");
    assert!(v.iter().filter(|(t, _)| *t < 150).all(|(_, n)| *n == EdgeNext::Wait), "{v:?}");
    assert_eq!(first(&v, EdgeNext::Late), None);
}

#[tokio::test]
async fn a_fast_edge_still_waits_for_the_floor() {
    let (cf, tunnel) = edge_account(NONCE).await;
    let edge = fake_edge(&cf, &tunnel, Some(5), None);
    // Nothing is asked before the floor.
    for t in [0, 30, 60, 89] {
        assert_eq!(edge_next(&edge, HOST, NONCE, true, t, 90).await, EdgeNext::Wait);
    }
    assert_eq!(edge.probes.get(), 0);
    // At the floor: three probes through the tunnel, then the move ends.
    edge.now.set(90);
    assert_eq!(edge_next(&edge, HOST, NONCE, true, 90, 90).await, EdgeNext::Go);
    assert_eq!(edge.probes.get(), PROBES);
    // A DNS-only record replaced: its resolvers' floor, however fast the edge.
    let v = passes(&edge, true, 330, 600).await;
    assert_eq!(first(&v, EdgeNext::Go), Some(330), "{v:?}");
}

#[tokio::test]
async fn an_edge_that_never_follows_is_said_and_never_cut() {
    let (cf, tunnel) = edge_account(NONCE).await;
    let edge = fake_edge(&cf, &tunnel, None, None);
    let v = passes(&edge, true, 90, 1800).await;
    assert_eq!(first(&v, EdgeNext::Go), None, "both paths stay: {v:?}");
    // Said 15 minutes past the floor, and every pass after (once on the domain).
    assert_eq!(first(&v, EdgeNext::Late), Some(990), "{v:?}");
    assert!(v.iter().filter(|(t, _)| *t >= 990).all(|(_, n)| *n == EdgeNext::Late));
    // Following late still ends the move.
    let late = fake_edge(&cf, &tunnel, Some(1200), None);
    let v = passes(&late, true, 90, 1800).await;
    assert_eq!(first(&v, EdgeNext::Go), Some(1200), "{v:?}");
}

#[tokio::test]
async fn only_this_tunnels_connector_answers_the_probe() {
    // The edge sends the name to a tunnel whose routes have another
    // nonce (another Pyo's tunnel, say): that's not this tunnel.
    let (cf, tunnel) = edge_account("fedcba9876543210fedcba9876543210").await;
    let edge = fake_edge(&cf, &tunnel, Some(0), None);
    assert_eq!(first(&passes(&edge, true, 90, 1200).await, EdgeNext::Go), None);
    // The routes without the probe's rule (no nonce): nothing answers it either.
    let (cf, tunnel) = edge_account("").await;
    let edge = fake_edge(&cf, &tunnel, Some(0), None);
    assert!(!edge.through_tunnel(HOST, NONCE).await);
}

#[tokio::test]
async fn one_answer_through_the_tunnel_is_not_enough() {
    let (cf, tunnel) = edge_account(NONCE).await;
    let edge = fake_edge(&cf, &tunnel, Some(0), None);
    // The edge's locations disagree for a moment: the move waits a pass.
    *edge.script.borrow_mut() = [true, true, false].into();
    assert_eq!(edge_next(&edge, HOST, NONCE, true, 120, 90).await, EdgeNext::Wait);
    assert_eq!(edge.probes.get(), 3);
    *edge.script.borrow_mut() = [false].into();
    assert_eq!(edge_next(&edge, HOST, NONCE, true, 150, 90).await, EdgeNext::Wait);
    assert_eq!(edge.probes.get(), 4, "it stops at the first probe that misses");
    assert_eq!(edge_next(&edge, HOST, NONCE, true, 180, 90).await, EdgeNext::Go);
}

#[tokio::test]
async fn without_a_nonce_the_floor_alone_decides() {
    let (cf, tunnel) = edge_account(NONCE).await;
    let edge = fake_edge(&cf, &tunnel, None, None);
    assert_eq!(edge_next(&edge, HOST, "", true, 60, 90).await, EdgeNext::Wait);
    assert_eq!(edge_next(&edge, HOST, "", true, 90, 90).await, EdgeNext::Go);
    assert_eq!(edge.probes.get(), 0);
    assert_eq!(nonce(&Row { probe_nonce: "not hex!".into(), ..row() }), "");
    assert_eq!(nonce(&Row { probe_nonce: NONCE.into(), ..row() }), NONCE);
}

#[tokio::test]
async fn switch_back_keeps_the_tunnel_until_the_edge_has_left() {
    // `waited` is the time past the fixed wait here: that's over already.
    let (cf, tunnel) = edge_account(NONCE).await;
    // The edge still sends the name through the tunnel for 200 s more.
    let edge = fake_edge(&cf, &tunnel, Some(i64::MIN), Some(200));
    let v = passes(&edge, false, 0, 600).await;
    assert_eq!(first(&v, EdgeNext::Go), Some(210), "{v:?}");
    // It left before the wait was over (37 s after the restore in the real
    // test): the first pass releases it.
    let gone = fake_edge(&cf, &tunnel, None, None);
    assert_eq!(first(&passes(&gone, false, 0, 60).await, EdgeNext::Go), Some(0));
    // It never leaves: said after 15 minutes, and the tunnel keeps serving.
    let stuck = fake_edge(&cf, &tunnel, Some(i64::MIN), None);
    let v = passes(&stuck, false, 0, 1500).await;
    assert_eq!(first(&v, EdgeNext::Go), None);
    assert_eq!(first(&v, EdgeNext::Late), Some(900));
}

/// A tunnel in the fake account, by id and name.
fn put_tunnel(cf: &Fake, id: &str, name: &str, deleted: bool) {
    cf.tunnels.lock().unwrap().push((
        "acct1".into(),
        tunnel::Tunnel {
            id: id.into(),
            name: name.into(),
            status: "inactive".into(),
            deleted,
            ..Default::default()
        },
    ));
}

const OLD_TUNNEL: &str = "00000000-0000-4000-8000-0000000000aa";

fn proxied(mut r: Record) -> Record {
    r.proxied = true;
    r
}

#[tokio::test]
async fn pyos_own_stale_wildcard_is_edited_in_place() {
    // This installation's wildcard, left on an older tunnel of the cluster
    // (rotated or made again): repointed, same id, never deleted.
    let old = proxied(rec("w1", "CNAME", "*.example.com", &format!("{OLD_TUNNEL}.cfargotunnel.com"), Some(MARK)));
    let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]).with("z1", old);
    let r = row();
    let made = wildcard_record(&cf, &r, "z1", "*.example.com", TARGET, MARK).await.unwrap();
    assert_eq!(made.map(|m| m.id), Ok("w1".to_owned()));
    let now = cf.at("z1");
    assert_eq!((now.len(), now[0].content.as_str(), now[0].id.as_str()), (1, TARGET, "w1"));
    assert!(cf.emptied().is_empty());
    assert!(!writes(&cf).iter().any(|c| c.starts_with("delete") || c.starts_with("create")), "{:?}", writes(&cf));
}

#[tokio::test]
async fn a_wildcard_another_installation_of_pyo_made_for_this_cluster_is_taken_back() {
    // Made with another installation id (a database set up again) for an
    // older tunnel of this cluster, live or deleted, or for one that's gone.
    for (tunnel_name, deleted, listed) in [
        ("pyo-cl_1-zzz999", false, true),
        ("pyo-cl_1-zzz999", true, true),
        ("", false, false),
    ] {
        let old = proxied(rec("w1", "CNAME", "*.example.com", &format!("{OLD_TUNNEL}.cfargotunnel.com"), Some("Made by Pyo (zzz999)")));
        let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]).with("z1", old);
        if listed {
            put_tunnel(&cf, OLD_TUNNEL, tunnel_name, deleted);
        }
        let made = wildcard_record(&cf, &row(), "z1", "*.example.com", TARGET, MARK).await.unwrap();
        assert_eq!(made.map(|m| m.id), Ok("w1".to_owned()), "{tunnel_name} deleted={deleted} listed={listed}");
        let now = cf.at("z1");
        assert_eq!(now.len(), 1);
        assert_eq!((now[0].content.as_str(), now[0].comment.as_deref()), (TARGET, Some(MARK)));
        assert!(cf.emptied().is_empty());
    }
}

#[tokio::test]
async fn someone_elses_wildcard_is_refused_and_left_alone() {
    let live_other = "00000000-0000-4000-8000-0000000000bb";
    let cases = [
        // By hand, or a tool's.
        rec("w1", "CNAME", "*.example.com", &format!("{OLD_TUNNEL}.cfargotunnel.com"), None),
        rec("w1", "CNAME", "*.example.com", &format!("{OLD_TUNNEL}.cfargotunnel.com"), Some("by hand")),
        rec("w1", "A", "*.example.com", "198.51.100.9", Some("Made by Pyo (zzz999)")),
        // Another installation's, for a live tunnel of another cluster.
        rec("w1", "CNAME", "*.example.com", &format!("{live_other}.cfargotunnel.com"), Some("Made by Pyo (zzz999)")),
        // Not a tunnel.
        rec("w1", "CNAME", "*.example.com", "lb.example.net", Some("Made by Pyo (zzz999)")),
    ];
    for old in cases {
        let cf = Fake::new(&[("z1", "example.com", Dns::Edit)]).with("z1", old.clone());
        put_tunnel(&cf, live_other, "pyo-cl_other-zzz999", false);
        let out = wildcard_record(&cf, &row(), "z1", "*.example.com", TARGET, MARK).await.unwrap();
        let said = out.expect_err("refused");
        assert!(said.starts_with("Cloudflare has a record for *.example.com ("), "{said}");
        assert_eq!(cf.at("z1"), std::slice::from_ref(&old), "untouched");
        assert!(writes(&cf).is_empty(), "{:?}", writes(&cf));
    }
}
