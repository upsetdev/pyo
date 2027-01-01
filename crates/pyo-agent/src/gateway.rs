//! The gateway: Envoy Gateway (pyo-proto's system.rs installs and pins
//! it). How a service's domains become its routes, all in `pyo-gateway`:
//!
//! - **Backends**: one per port its domains use, by the Service's cluster DNS
//!   name. The proxy reaches the service through its Service (as with
//!   `routingType: Service`), so "keep traffic in its region" works as
//!   before: the Service's trafficDistribution picks a replica close by.
//!   The controller only ever reads `pyo-gateway`, never a project's
//!   namespace, so it can't read the project's Secrets.
//! - **HTTPS**: a Gateway of the service's own (`<namespace>-<service>`),
//!   with a listener per domain (its hostname, its certificate). Gateways
//!   are merged onto one proxy fleet, so this costs nothing at runtime, and
//!   the 64-listener limit is per service, not per cluster.
//! - **Certificates**: cert-manager Certificates in `pyo-gateway`
//!   (`pyo-tls-<namespace>-<service>-<hash>`); uploaded ones are written there
//!   from the API.
//! - **HTTP**: routes on the shared Gateway's :80 listener: a redirect to
//!   HTTPS, or the service itself for plain HTTP. Let's Encrypt's challenge
//!   routes (cert-manager's) are more specific, so they still answer.
//!
//! A hostname can't be claimed by two services: listeners and routes are
//! per hostname, but they all live in one namespace, so the Gateway API
//! can't tell projects apart. The API refuses a domain another service has
//! (one per installation), and only the agent writes here.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
};

use k8s_openapi::api::core::v1::Secret;
use kube::{
    Api, Client, ResourceExt,
    api::{DeleteParams, DynamicObject, ListParams, Patch, PatchParams},
    core::{ApiResource, GroupVersionKind},
};
use pyo_proto::{
    DeploySpec, DomainSpec, PortSpec,
    firewall::{Entry, Firewall},
    system::{self, GATEWAY_LABEL, GATEWAY_NS, HTTP_GATEWAY, TLS_SECRET_PREFIX},
};
use serde_json::{Value, json};

use crate::{MANAGER, api::PyoApi, observe::SERVICE_LABEL};

/// The certificate Secrets a service's HTTPS Gateway uses, so stale ones go.
const SECRETS_ANNOTATION: &str = "pyo.dev/tls-secrets";

pub fn resource(group: &str, version: &str, kind: &str, plural: &str) -> ApiResource {
    ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk(group, version, kind), plural)
}

pub fn gateways() -> ApiResource {
    resource("gateway.networking.k8s.io", "v1", "Gateway", "gateways")
}
pub fn routes() -> ApiResource {
    resource("gateway.networking.k8s.io", "v1", "HTTPRoute", "httproutes")
}
pub fn backends() -> ApiResource {
    resource("gateway.envoyproxy.io", "v1alpha1", "Backend", "backends")
}
pub fn client_policies() -> ApiResource {
    resource(
        "gateway.envoyproxy.io",
        "v1alpha1",
        "ClientTrafficPolicy",
        "clienttrafficpolicies",
    )
}
pub fn tcp_routes() -> ApiResource {
    resource("gateway.networking.k8s.io", "v1", "TCPRoute", "tcproutes")
}
pub fn udp_routes() -> ApiResource {
    resource("gateway.networking.k8s.io", "v1", "UDPRoute", "udproutes")
}
pub fn security_policies() -> ApiResource {
    resource(
        "gateway.envoyproxy.io",
        "v1alpha1",
        "SecurityPolicy",
        "securitypolicies",
    )
}
pub fn backend_policies() -> ApiResource {
    resource(
        "gateway.envoyproxy.io",
        "v1alpha1",
        "BackendTrafficPolicy",
        "backendtrafficpolicies",
    )
}
pub fn extension_policies() -> ApiResource {
    resource(
        "gateway.envoyproxy.io",
        "v1alpha1",
        "EnvoyExtensionPolicy",
        "envoyextensionpolicies",
    )
}
pub fn route_filters() -> ApiResource {
    resource("gateway.envoyproxy.io", "v1alpha1", "HTTPRouteFilter", "httproutefilters")
}
fn certificates() -> ApiResource {
    resource("cert-manager.io", "v1", "Certificate", "certificates")
}
fn certificate_requests() -> ApiResource {
    resource(
        "cert-manager.io",
        "v1",
        "CertificateRequest",
        "certificaterequests",
    )
}

fn pp() -> PatchParams {
    PatchParams::apply(MANAGER).force()
}

/// FNV-1a of a hostname: stable names per domain.
pub fn host_hash(hostname: &str) -> String {
    let mut h: u32 = 2166136261;
    for b in hostname.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    format!("{h:08x}")
}

/// What a service's objects are named after.
pub fn base_name(spec: &DeploySpec) -> String {
    format!("{}-{}", spec.service.namespace, spec.service.name)
}

/// A service's client policy for its HTTPS behind a CDN.
pub fn cdn_policy_name(spec: &DeploySpec) -> String {
    format!("{}-cdn", base_name(spec))
}

/// A domain's certificate Secret in `pyo-gateway`.
pub fn tls_secret(spec: &DeploySpec, hostname: &str) -> String {
    format!(
        "{TLS_SECRET_PREFIX}{}-{}",
        base_name(spec),
        host_hash(hostname)
    )
}

/// A service's routes, as objects to apply.
#[derive(Debug, Default)]
pub struct Routes {
    pub objects: Vec<Value>,
    /// Uploaded certificates to write: (Secret, certificate id).
    pub uploaded: Vec<(String, String)>,
    /// Every certificate Secret its HTTPS Gateway uses.
    pub secrets: Vec<String>,
}

/// The service port a domain's port is reached on.
fn service_port(spec: &DeploySpec, port_name: &str) -> Option<i32> {
    spec.ports.iter().find(|p| p.name == port_name).map(|p| {
        if p.exposure == "loadbalancer" {
            p.public_port.unwrap_or(p.container_port)
        } else {
            p.container_port
        }
    })
}

/// A service's Gateway for its public TCP and UDP ports.
pub fn ports_gateway(spec: &DeploySpec) -> String {
    format!("{}-ports", base_name(spec))
}

/// A proxied port's listener on that Gateway: `tcp-5432`, `udp-27015`.
pub fn listener_name(p: &PortSpec) -> String {
    format!("{}-{}", p.transport().to_lowercase(), p.public())
}

/// A proxied port's route (and its policies): `<namespace>-<service>-tcp-5432`.
/// The access log names it (`tcproute/pyo-gateway/<route>/rule/0`), which is
/// how analytics finds the service and port.
pub fn port_route_name(spec: &DeploySpec, p: &PortSpec) -> String {
    format!("{}-{}", base_name(spec), listener_name(p))
}

/// The objects for a service's domains and proxied TCP and UDP ports (none
/// without either).
/// A service's route on the tailnet Gateway, for a port.
pub fn tailnet_route_name(base: &str, port: &str) -> String {
    format!("{}{base}-{port}", system::TAILNET_ROUTE_PREFIX)
}

pub fn route_objects(spec: &DeploySpec) -> Routes {
    let base = base_name(spec);
    let labels = json!({ "app.kubernetes.io/managed-by": MANAGER, SERVICE_LABEL: spec.service.service_id, "pyo/project-namespace": spec.service.namespace });
    let mut out = Routes::default();
    let meta = |name: &str| json!({ "name": name, "namespace": GATEWAY_NS, "labels": labels });
    let backend_name = |port: &str| format!("{base}-{port}");
    let backend_ref = |port: &str| json!({ "group": "gateway.envoyproxy.io", "kind": "Backend", "name": backend_name(port) });
    // A static site's domains go to pyo-static instead, which serves the
    // folder each route names (sites.rs); everything else about its routes
    // (certificates, redirects, firewall, WAF) is a service's.
    let backend = |p: &str| {
        let backend_spec = match &spec.site {
            Some(_) => system::static_backend_spec(),
            None => {
                json!({ "endpoints": [{ "fqdn": { "hostname": format!("{}.{}.svc.cluster.local", spec.service.name, spec.service.namespace), "port": service_port(spec, p) } }] })
            }
        };
        json!({
            "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "Backend", "metadata": meta(&backend_name(p)),
            "spec": backend_spec,
        })
    };
    // Each request may take the service's request timeout (Envoy's own
    // default is 15 seconds); a WebSocket isn't held to it.
    let timeouts = json!({ "request": system::request_timeout(spec.request_timeout) });
    // A traffic split: a rule's requests go to both versions by weight.
    let split_backends = |p: &str| -> Option<Value> {
        let s = spec.split.as_ref()?;
        split_port(s, p)?;
        let version = |name: String, service_id: &str, site: Option<&pyo_proto::site::SiteSpec>, version: &str, weight: u8| {
            // Each version's own filter: without one, Envoy Gateway puts
            // both in one cluster and the weights don't count
            // (envoyproxy/gateway#9775). It also tells the service which
            // version the visitor got.
            let mut set = vec![json!({ "name": system::VERSION_HEADER, "value": version })];
            if let Some(site) = site {
                set.push(json!({ "name": system::STATIC_HEADER, "value": format!("{service_id}/{}", site.deploy) }));
            }
            json!({
                "group": "gateway.envoyproxy.io", "kind": "Backend", "name": name, "weight": weight,
                "filters": [{ "type": "RequestHeaderModifier", "requestHeaderModifier": { "set": set } }],
            })
        };
        // The current one first: the access log tells them apart by place
        // (traffic/clean.rs).
        Some(json!([
            version(backend_name(p), &spec.service.service_id, spec.site.as_ref(), "current", 100 - s.percent.clamp(1, 99)),
            version(new_backend_name(&base, p), &s.service.service_id, s.site.as_ref(), "new", s.percent.clamp(1, 99)),
        ]))
    };
    let web_rule = |p: &str| match &spec.site {
        Some(site) => {
            json!({ "backendRefs": [backend_ref(p)], "filters": [system::static_filter(&spec.service.service_id, &site.deploy)], "timeouts": timeouts })
        }
        None => json!({ "backendRefs": [backend_ref(p)], "timeouts": timeouts }),
    };

    // Public TCP and UDP ports through the proxy: a Gateway with a listener
    // per port, a route per port to the port's Backend, and the port's options.
    // (None for a static site: it only has websites.)
    let proxied: Vec<&PortSpec> = spec
        .ports
        .iter()
        .filter(|p| p.proxied() && spec.site.is_none())
        .collect();
    if !proxied.is_empty() {
        let gw = ports_gateway(spec);
        let mut gw_meta = meta(&gw);
        gw_meta["labels"][GATEWAY_LABEL] = json!(system::L4_GATEWAY);
        let listeners: Vec<Value> = proxied
            .iter()
            .map(|p| json!({ "name": listener_name(p), "port": p.public(), "protocol": p.transport(), "allowedRoutes": { "namespaces": { "from": "Same" } } }))
            .collect();
        out.objects.push(json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway", "metadata": gw_meta,
            "spec": { "gatewayClassName": "pyo", "listeners": listeners },
        }));
        for p in &proxied {
            out.objects.push(backend(&p.name));
            let route = port_route_name(spec, p);
            let kind = if p.transport() == "UDP" {
                "UDPRoute"
            } else {
                "TCPRoute"
            };
            out.objects.push(json!({
                "apiVersion": "gateway.networking.k8s.io/v1", "kind": kind, "metadata": meta(&route),
                "spec": { "parentRefs": [{ "name": gw, "sectionName": listener_name(p) }], "rules": [{ "backendRefs": [backend_ref(&p.name)] }] },
            }));
            // UDP: the firewall's address rules, as a network policy on the
            // proxy's pods (firewall.rs); Envoy Gateway does none of the
            // options for UDP (the API refuses them).
            if kind == "UDPRoute" {
                if let Some(o) = out.objects.last_mut() {
                    o["metadata"]["annotations"] = json!({
                        FIREWALL_ANNOTATION: ip_blocks_json(&fw_layers(spec, None)),
                        LISTEN_ANNOTATION: pyo_proto::proxy_listen_port(p.public()).to_string(),
                    });
                }
                continue;
            }
            let Some(opts) = p.proxy.as_ref() else {
                continue;
            };
            let route_ref = json!([{ "group": "gateway.networking.k8s.io", "kind": "TCPRoute", "name": route }]);
            // The port's own address rule, then the service's.
            let port_level = opts
                .ip_filter
                .as_ref()
                .filter(|f| !f.cidrs.is_empty())
                .map(pyo_proto::firewall::port_level);
            let layers = fw_layers(spec, port_level.as_ref());
            if let Some(authorization) =
                pyo_proto::firewall::authorization(&layers.iter().collect::<Vec<_>>(), false)
            {
                out.objects.push(json!({
                    "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "SecurityPolicy", "metadata": meta(&route),
                    "spec": { "targetRefs": route_ref, "authorization": authorization },
                }));
            }
            if opts.connection_limit.is_some() || opts.accept_proxy_protocol {
                let mut s = json!({ "targetRefs": [{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": gw, "sectionName": listener_name(p) }] });
                if let Some(n) = opts.connection_limit {
                    s["connection"] = json!({ "connectionLimit": { "value": n } });
                }
                if opts.accept_proxy_protocol {
                    s["proxyProtocol"] = json!({ "optional": true });
                }
                out.objects.push(json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy", "metadata": meta(&route), "spec": s }));
            }
            if matches!(opts.send_proxy_protocol.as_str(), "V1" | "V2") {
                out.objects.push(json!({
                    "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "BackendTrafficPolicy", "metadata": meta(&route),
                    "spec": { "targetRefs": route_ref, "proxyProtocol": { "version": opts.send_proxy_protocol } },
                }));
            }
        }
    }
    if spec.domains.is_empty() {
        return out;
    }

    // Backends: the ports the domains reach.
    let mut ports: Vec<&str> = spec.domains.iter().map(|d| d.port_name.as_str()).collect();
    ports.sort();
    ports.dedup();
    let ports: Vec<&str> = ports
        .into_iter()
        .filter(|p| service_port(spec, p).is_some())
        .collect();
    for p in &ports {
        out.objects.push(backend(p));
        if let Some(s) = &spec.split
            && let Some(port) = split_port(s, p)
        {
            let new = match &s.site {
                Some(_) => system::static_backend_spec(),
                None => {
                    json!({ "endpoints": [{ "fqdn": { "hostname": format!("{}.{}.svc.cluster.local", s.service.name, s.service.namespace), "port": port } }] })
                }
            };
            out.objects.push(json!({
                "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "Backend", "metadata": meta(&new_backend_name(&base, p)),
                "spec": new,
            }));
        }
    }
    // A domain that only redirects has no port: it still gets its
    // listener and certificate, and its redirects (below).
    let reachable =
        |d: &&DomainSpec| ports.contains(&d.port_name.as_str()) || d.redirect_only();
    // Tailnet names go on the tailnet Gateway only (below), never on a
    // public listener or the shared :80.
    let public = |d: &&DomainSpec| !system::is_tailnet_host(&d.hostname);

    // HTTPS: a Gateway with a listener per domain, a route per port.
    let secure: Vec<&DomainSpec> = spec
        .domains
        .iter()
        .filter(|d| !d.tls.is_empty())
        .filter(reachable)
        .filter(public)
        .collect();
    // The domains that hold their hostname: its listener and certificate.
    // A path of a hostname another entry holds joins that entry's (its
    // routes name that Gateway).
    let holders: Vec<&DomainSpec> = secure.iter().copied().filter(|d| !d.shares()).collect();
    if !holders.is_empty() {
        let mut listeners = vec![];
        for d in &holders {
            let secret = tls_secret(spec, &d.hostname);
            listeners.push(json!({
                "name": format!("h-{}", host_hash(&d.hostname)), "port": 443, "protocol": "HTTPS", "hostname": d.hostname,
                "tls": { "mode": "Terminate", "certificateRefs": [{ "kind": "Secret", "name": secret }] },
                "allowedRoutes": { "namespaces": { "from": "Same" } },
            }));
            if d.tls == "custom" {
                out.uploaded
                    .push((secret.clone(), d.certificate_id.clone()));
            } else {
                out.objects.push(json!({
                    "apiVersion": "cert-manager.io/v1", "kind": "Certificate", "metadata": meta(&secret),
                    "spec": { "secretName": secret, "dnsNames": [d.hostname], "issuerRef": { "name": format!("pyo-{}", d.tls), "kind": "ClusterIssuer" } },
                }));
            }
            out.secrets.push(secret);
        }
        let mut gw_meta = meta(&base);
        gw_meta["labels"][GATEWAY_LABEL] = json!("https");
        gw_meta["annotations"] = json!({ SECRETS_ANNOTATION: out.secrets.join(",") });
        out.objects.push(json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway", "metadata": gw_meta,
            "spec": { "gatewayClassName": "pyo", "listeners": listeners },
        }));
    }
    // Its own Gateway, or for a path of a hostname another entry holds,
    // that entry's listener.
    let parents = |d: &DomainSpec| {
        if d.shares() {
            json!([{ "name": d.primary_of, "sectionName": format!("h-{}", host_hash(&d.hostname)) }])
        } else {
            json!([{ "name": base }])
        }
    };
    if !secure.is_empty() {
        for p in &ports {
            let direct = secure
                .iter()
                .copied()
                .filter(|d| d.port_name == *p && !d.via_tunnel());
            for (v, d, hosts) in grouped(direct) {
                out.objects.push(json!({
                    "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(&format!("{base}-https-{p}{v}")),
                    "spec": { "parentRefs": parents(d), "hostnames": hosts, "rules": [rule_for(web_rule(p), d)] },
                }));
            }
            // Through the Cloudflare Tunnel: routes of their own, so the
            // gate (once switched) and the cf-visitor redirect apply to
            // those names only. Grouped by switched or not, and by redirect.
            for (only, redirect) in [(true, true), (true, false), (false, true), (false, false)] {
                let tunneled = secure.iter().copied().filter(|d| {
                    d.port_name == *p
                        && d.via_tunnel()
                        && d.tunnel_only() == only
                        && d.redirect_https == redirect
                });
                for (v, d, hosts) in grouped(tunneled) {
                    let mut rules = vec![];
                    if redirect {
                        rules.push(for_path_only(tunnel_redirect_rule(), d));
                    }
                    // X-Forwarded-For is the visitor alone, not the visitor
                    // and then the connector's pod.
                    rules.push(system::tunnel_rule(rule_for(web_rule(p), d)));
                    out.objects.push(json!({
                        "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute",
                        "metadata": meta(&format!("{}{v}", tunnel_route_name(&base, only, redirect, p))),
                        "spec": { "parentRefs": parents(d), "hostnames": hosts, "rules": rules },
                    }));
                }
            }
        }
    }

    // HTTP, on the shared :80 listener: redirects, then plain HTTP.
    let http_parent = json!([{ "name": HTTP_GATEWAY, "sectionName": "http" }]);
    // A domain switched to the tunnel has no plain HTTP route: nothing
    // reaches it directly any more (cloudflared speaks HTTPS).
    // (A domain that redirects as a whole sends plain HTTP straight to
    // where it redirects, below.)
    let redirect: Vec<&str> = holders
        .iter()
        .filter(|d| d.redirect_https && !d.tunnel_only() && !redirects_root(d))
        .map(|d| d.hostname.as_str())
        .collect();
    if !redirect.is_empty() {
        out.objects.push(json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(&format!("{base}-redirect")),
            "spec": { "parentRefs": http_parent, "hostnames": redirect, "rules": [{ "filters": [{ "type": "RequestRedirect", "requestRedirect": { "scheme": "https", "statusCode": 301 } }] }] },
        }));
    }
    for p in &ports {
        let plain = spec
            .domains
            .iter()
            .filter(reachable)
            .filter(public)
            .filter(|d| d.port_name == *p && !(!d.tls.is_empty() && d.redirect_https))
            .filter(|d| !d.tunnel_only());
        for (v, d, hosts) in grouped(plain) {
            out.objects.push(json!({
                "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(&format!("{base}-http-{p}{v}")),
                "spec": { "parentRefs": http_parent, "hostnames": hosts, "rules": [rule_for(web_rule(p), d)] },
            }));
        }
    }

    // Tailnet names: a route per port on the tailnet Gateway's HTTPS
    // listener, with Tailscale's certificate (the Gateway's own).
    for p in &ports {
        let tailnet = spec
            .domains
            .iter()
            .filter(reachable)
            .filter(|d| d.port_name == *p && system::is_tailnet_host(&d.hostname));
        for (v, d, hosts) in grouped(tailnet) {
            let rule = json!({ "backendRefs": [backend_ref(p)], "timeouts": timeouts });
            out.objects.push(json!({
                "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(&format!("{}{v}", tailnet_route_name(&base, p))),
                "spec": { "parentRefs": [{ "name": system::TAILNET_GATEWAY, "sectionName": system::TAILNET_HTTPS_SECTION }], "hostnames": hosts, "rules": [rule_for(rule, d)] },
            }));
        }
    }

    // Redirects: a route per domain that has any, a rule per redirect, on
    // its HTTPS listener (direct and through the tunnel) and, unless only
    // the tunnel reaches it, on :80. Its paths are more specific than the
    // domain's own routes, so they answer first.
    for d in spec
        .domains
        .iter()
        .filter(reachable)
        .filter(|d| !d.redirects.is_empty() && !d.shares())
    {
        let tailnet = system::is_tailnet_host(&d.hostname);
        let mut parents = vec![];
        if tailnet {
            parents.push(json!({ "name": system::TAILNET_GATEWAY, "sectionName": system::TAILNET_HTTPS_SECTION }));
        } else {
            if !d.tls.is_empty() {
                parents.push(json!({ "name": base, "sectionName": format!("h-{}", host_hash(&d.hostname)) }));
            }
            if !d.tunnel_only() {
                parents.push(json!({ "name": HTTP_GATEWAY, "sectionName": "http" }));
            }
        }
        let https = tailnet || !d.tls.is_empty();
        let rules: Vec<Value> = d
            .redirects
            .iter()
            .map(|r| pyo_proto::rules::redirect_rule(r, https))
            .collect();
        out.objects.push(json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(&moved_route_name(&base, &d.hostname)),
            "spec": { "parentRefs": parents, "hostnames": [d.hostname], "rules": rules },
        }));
    }

    // The service's firewall on each of its routes (not the redirect to
    // HTTPS): addresses and countries, and its rate limits. Not on tailnet
    // routes: a route's own SecurityPolicy would replace the tailnet
    // Gateway's, which admits the tailnet only. Let's Encrypt's
    // challenges always get through. Behind a CDN, only the CDN reaches
    // them: on HTTPS the visitor is who the CDN says (its client policy,
    // below), over plain HTTP only the CDN's connections count.
    let fw = spec.firewall.clone().unwrap_or_default();
    let https_auth = pyo_proto::firewall::web_authorization(&fw, Entry::Https);
    let http_auth = pyo_proto::firewall::web_authorization(&fw, Entry::Http);
    let rate = pyo_proto::firewall::rate_limit(&fw);
    let names: Vec<String> = out
        .objects
        .iter()
        .filter(|o| o["kind"] == "HTTPRoute" && reaches_service(o))
        .filter_map(|o| o["metadata"]["name"].as_str())
        .map(str::to_owned)
        .collect();
    // Switched to the tunnel: only its connectors get through.
    let tunnel_auth = Some(pyo_proto::firewall::tunnel_authorization(&fw));
    // Each route has its policies whatever its firewall holds (one that
    // refuses no one, a rate limit no one reaches), so a firewall change
    // changes only the routes, never the listeners' HTTP filters: a
    // listener whose filters change drops its open connections. Envoy
    // Gateway names some filters after their policy (the firewall's
    // message, the WAF), so those policies go by the route's family
    // (`policy_family`): a domain moving to a route of its own (header
    // rules, a path) keeps them. Its SecurityPolicy (one filter for all)
    // goes by the route.
    let mut families: Vec<(String, Vec<String>)> = vec![];
    for name in names {
        let tunnel_on = name.starts_with(&format!("{base}-tunnel-"));
        let https = name.starts_with(&format!("{base}-https-"))
            || name.starts_with(&format!("{base}-switching-"));
        let on_tailnet = name.starts_with(system::TAILNET_ROUTE_PREFIX);
        let authorization = if on_tailnet {
            None
        } else if tunnel_on {
            tunnel_auth.clone()
        } else if https {
            https_auth.clone()
        } else {
            http_auth.clone()
        };
        if !on_tailnet {
            let a = authorization.unwrap_or_else(pyo_proto::firewall::open_web_authorization);
            out.objects.push(json!({
                "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "SecurityPolicy", "metadata": meta(&name),
                "spec": { "targetRefs": route_refs(std::slice::from_ref(&name)), "authorization": a },
            }));
        }
        let family = policy_family(&name);
        match families.iter_mut().find(|(f, _)| *f == family) {
            Some((_, routes)) => routes.push(name),
            None => families.push((family, vec![name])),
        }
    }
    for (family, routes) in &families {
        let on_tailnet = family.starts_with(system::TAILNET_ROUTE_PREFIX);
        // Plain HTTP: the shared :80, whose filters every service's
        // routes make. No message there (a filter per policy), so a
        // service coming or going never changes them. A refused visitor
        // gets the proxy's own 403. Its rate limits only where they count
        // (not behind a CDN).
        let plain = family.starts_with(&format!("{base}-http-"));
        let rate = rate
            .as_ref()
            .filter(|_| !plain || pyo_proto::firewall::http_rate_limits(&fw));
        let mut policy = json!({
            "targetRefs": route_refs(routes),
            "rateLimit": rate.cloned().unwrap_or_else(pyo_proto::firewall::idle_rate_limit),
        });
        if !on_tailnet && !plain {
            policy["responseOverride"] = system::firewall_response_override();
        }
        // The cluster's compression (HTTPS only: the shared :80's filters
        // are every service's) and idle timeout. Routes only: the anchor
        // keeps the compressor filters on every HTTPS chain.
        let mut policy = system::with_route_settings(policy, spec.compression && !plain, spec.idle_timeout);
        // A split picks a visitor's version by their address, not at random
        // for each request.
        if spec.split.is_some() {
            policy["loadBalancer"] = system::by_visitor();
        }
        out.objects.push(json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "BackendTrafficPolicy", "metadata": meta(family), "spec": policy }));
    }
    // The HTTPS Gateway's anchor: a route that always compresses (and
    // carries the idle rate limit) and has a country rule, answering one
    // path with 404. So the compressor, rate limit and geoip filters are on
    // each of its listeners' chains whether or not the service compresses
    // or has country rules, and compression on or off, or a first or last
    // country rule, changes routes only (docs/traffic-and-gateway-design.md
    // §11.2). The shared :80 has its own (`ensure_once`).
    if !holders.is_empty() {
        let name = system::anchor_name(&base);
        out.objects.push(json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta(&name),
            "spec": system::anchor_route_spec(&base, None),
        }));
        out.objects.push(json!({
            "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "BackendTrafficPolicy", "metadata": meta(&name),
            "spec": system::anchor_policy_spec(&base),
        }));
        out.objects.push(json!({
            "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "SecurityPolicy", "metadata": meta(&name),
            "spec": system::anchor_security_spec(&base),
        }));
    }

    // Behind a CDN: its HTTPS listeners read the visitor from what the CDN
    // forwards, only on connections from the CDN's ranges. The websites'
    // settings (origin pull, PROXY protocol) are filled in as the cluster
    // has them when it's applied (`apply`). Without the CDN's ranges
    // nothing is trusted, so the CDN check above refuses everyone.
    let direct: Vec<&&DomainSpec> = holders.iter().filter(|d| !d.via_tunnel()).collect();
    if let Some((cdn, ranges)) = fw.behind_ranges().filter(|(_, r)| !r.is_empty())
        && !direct.is_empty()
    {
        let sections: Vec<String> = direct
            .iter()
            .map(|d| format!("h-{}", host_hash(&d.hostname)))
            .collect();
        let name = cdn_policy_name(spec);
        let mut m = meta(&name);
        m["labels"][system::CDN_LABEL] = json!(cdn);
        out.objects.push(json!({
            "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy", "metadata": m,
            "spec": system::cdn_client_policy_spec(cdn, &base, &sections, system::WebSettings::default(), &ranges),
        }));
    }

    // Through the tunnel: those listeners read the visitor from
    // X-Forwarded-For only on connections from the tunnel's connectors
    // (their pods' addresses, filled in when it's applied). While a domain
    // switches, a service behind a CDN also still trusts the CDN, which
    // reaches it directly until the record moves.
    let tunneled: Vec<&&DomainSpec> = holders.iter().filter(|d| d.via_tunnel()).collect();
    if !tunneled.is_empty() {
        let sections: Vec<String> = tunneled
            .iter()
            .map(|d| format!("h-{}", host_hash(&d.hostname)))
            .collect();
        let switching = tunneled.iter().any(|d| !d.tunnel_only());
        let extra: Vec<String> = fw
            .behind_ranges()
            .filter(|_| switching)
            .map(|(_, r)| r)
            .unwrap_or_default();
        let name = system::tunnel_policy_name(&base);
        let mut m = meta(&name);
        m["labels"][system::CDN_LABEL] = json!(system::TUNNEL_CDN);
        out.objects.push(json!({
            "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy", "metadata": m,
            "spec": system::cdn_client_policy_spec(system::TUNNEL_CDN, &base, &sections, system::WebSettings::default(), &pyo_proto::firewall::trusted_or_nothing(extra)),
        }));
    }

    // The WAF: with the service's WAF on, its routes go through the
    // processor first (its custom rules, then the OWASP rules), failing
    // closed in block mode. The service's WAF rides on the policy, and the
    // processor's settings are rebuilt from every policy's (waf.rs).
    if let Some(waf) = spec.waf.as_ref().filter(|w| w.on()) {
        let routes: Vec<(String, Vec<String>, String)> = out
            .objects
            .iter()
            .filter(|o| o["kind"] == "HTTPRoute" && reaches_service(o))
            .filter_map(|o| {
                Some((
                    o["metadata"]["name"].as_str()?.to_owned(),
                    o["spec"]["hostnames"]
                        .as_array()?
                        .iter()
                        .filter_map(|h| h.as_str().map(str::to_owned))
                        .collect(),
                    route_path(o),
                ))
            })
            .collect();
        let mut families: Vec<(String, Vec<String>, Vec<system::WafRoute>)> = vec![];
        for (name, hosts, path) in routes {
            // A path's route: the WAF tells it from the hostname's other
            // paths by its path.
            let route = system::WafRoute {
                hosts,
                path,
                settings: waf.settings.clone(),
                rules: waf.rules.clone(),
            };
            // By the route's family, as the BackendTrafficPolicy above:
            // Envoy Gateway names the WAF's filter after its policy.
            let family = policy_family(&name);
            match families.iter_mut().find(|(f, _, _)| *f == family) {
                Some((_, names, waf)) => {
                    names.push(name);
                    waf.push(route);
                }
                None => families.push((family, vec![name], vec![route])),
            }
        }
        for (family, names, routes) in families {
            let mut m = meta(&family);
            m["annotations"] =
                json!({ WAF_ANNOTATION: serde_json::to_string(&routes).unwrap_or_default() });
            out.objects.push(json!({
                "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "EnvoyExtensionPolicy", "metadata": m,
                "spec": { "targetRefs": route_refs(&names), "extProc": [system::waf_ext_proc(system::waf_fails_closed(&routes[0]))] },
            }));
        }
    }
    if spec.split.is_some() {
        // Both versions are a rule of their own, after the service's.
        // Envoy drops a rule's cluster a moment before it takes the routes
        // that don't use it any more, and a request in between fails. So
        // the service's own rule stays while the split runs, for no one
        // (`kept`). `begin_split` and `end_split` do the rest.
        for o in out.objects.iter_mut().filter(|o| o["kind"] == "HTTPRoute") {
            let Some(rules) = o["spec"]["rules"].as_array_mut() else {
                continue;
            };
            for i in 0..rules.len() {
                let Some(both) = ports
                    .iter()
                    .find(|p| rules[i]["backendRefs"][0]["name"] == backend_name(p))
                    .and_then(|p| split_backends(p))
                else {
                    continue;
                };
                rules.push(split_rule(rules[i].clone(), both));
                rules[i] = kept(rules[i].take());
            }
        }
    }
    out
}

/// The new version's port behind a domain's port, by name. None: it hasn't
/// got one, so that port isn't split.
fn split_port(s: &pyo_proto::SplitSpec, name: &str) -> Option<i32> {
    s.ports.iter().find(|p| p.name == name).map(|p| p.container_port)
}

/// Asks for a rule that's only kept for its cluster ([`kept`]). A visitor
/// who sends it gets one of the service's two versions, as anyone does.
const KEPT_HEADER: &str = "x-pyo-kept";

/// A rule no visitor's request matches, so its cluster stays while the
/// routes change.
fn kept(mut rule: Value) -> Value {
    if !rule["matches"].as_array().is_some_and(|m| !m.is_empty()) {
        rule["matches"] = json!([{ "path": { "type": "PathPrefix", "value": "/" } }]);
    }
    for m in rule["matches"].as_array_mut().into_iter().flatten() {
        let header = json!({ "type": "Exact", "name": KEPT_HEADER, "value": "1" });
        match m.get_mut("headers").and_then(Value::as_array_mut) {
            Some(hs) if hs.contains(&header) => {}
            Some(hs) => hs.push(header),
            None => m["headers"] = json!([header]),
        }
    }
    rule
}

/// A service's rule with both versions behind it. Which site's files it
/// gets is each version's own (`both`), so the rule doesn't say.
fn split_rule(mut rule: Value, both: Value) -> Value {
    rule["backendRefs"] = both;
    // (`get_mut`, as `[..]` would add what isn't there as null.)
    if let Some(filters) = rule.get_mut("filters").and_then(Value::as_array_mut) {
        for f in filters.iter_mut() {
            if let Some(set) = f.pointer_mut("/requestHeaderModifier/set").and_then(Value::as_array_mut) {
                set.retain(|h| h["name"] != system::STATIC_HEADER);
            }
        }
        filters.retain(|f| {
            f["type"] != "RequestHeaderModifier"
                || f["requestHeaderModifier"].as_object().is_some_and(|m| {
                    m.values().any(|v| v.as_array().is_some_and(|a| !a.is_empty()))
                })
        });
        if filters.is_empty() {
            rule.as_object_mut().map(|r| r.remove("filters"));
        }
    }
    rule
}

/// A route's rule with both versions behind it, if it has one.
fn split_rules(spec: &Value) -> Vec<Value> {
    spec["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["backendRefs"].as_array().is_some_and(|b| b.len() == 2))
        .cloned()
        .collect()
}

/// Before a split's routes: the new version is there for no one
/// ([`kept`]), so Envoy knows its address by the time a visitor is sent to
/// it. The policy that keeps a visitor on one version goes first: when it's
/// refused, everyone stays on the service.
async fn begin_split(client: &Client, spec: &DeploySpec, objects: &[Value]) -> anyhow::Result<()> {
    let api = api_of(client, "HTTPRoute");
    let live = api
        .list(&ListParams::default().labels(&format!("{SERVICE_LABEL}={}", spec.service.service_id)))
        .await?;
    let mut plain = spec.clone();
    plain.split = None;
    let mut steps: Vec<Value> = vec![];
    for mut before in route_objects(&plain).objects.into_iter().filter(|o| o["kind"] == "HTTPRoute") {
        let name = before["metadata"]["name"].as_str().unwrap_or("").to_owned();
        let split: Vec<Value> = objects
            .iter()
            .filter(|o| o["kind"] == "HTTPRoute" && o["metadata"]["name"] == name.as_str())
            .flat_map(|o| split_rules(&o["spec"]))
            .map(kept)
            .collect();
        // Not there yet: no one uses it. Split already: only its share
        // changes.
        let unsplit = live.items.iter().any(|o| o.name_any() == name && split_rules(&o.data["spec"]).is_empty());
        if split.is_empty() || !unsplit {
            continue;
        }
        if let Some(rules) = before["spec"]["rules"].as_array_mut() {
            rules.extend(split);
        }
        steps.push(before);
    }
    if steps.is_empty() {
        return Ok(());
    }
    let of = |kind: &'static str| objects.iter().filter(move |o| o["kind"] == kind);
    for o in of("BackendTrafficPolicy").filter(|o| !is_anchor(o)).chain(of("Backend")).chain(&steps) {
        let (kind, name) = (o["kind"].as_str().unwrap_or(""), o["metadata"]["name"].as_str().unwrap_or(""));
        api_of(client, kind)
            .patch(name, &pp(), &Patch::Apply(o))
            .await
            .map_err(|e| anyhow::anyhow!("{kind} {name}: {e}"))?;
    }
    tokio::time::sleep(ROUTES_SETTLE).await;
    Ok(())
}

/// Before a split's rules go: everyone is on the service's own rule again,
/// and the split's stays a moment for no one ([`kept`]). Nothing to do for
/// routes without one.
async fn end_split(client: &Client, spec: &DeploySpec, objects: &[Value]) {
    let api = api_of(client, "HTTPRoute");
    let Ok(live) = api
        .list(&ListParams::default().labels(&format!("{SERVICE_LABEL}={}", spec.service.service_id)))
        .await
    else {
        return;
    };
    let mut changed = false;
    for o in live.items {
        let name = o.name_any();
        let split: Vec<Value> = split_rules(&o.data["spec"]).into_iter().map(kept).collect();
        let new = objects
            .iter()
            .find(|n| n["kind"] == "HTTPRoute" && n["metadata"]["name"] == name.as_str());
        let (false, Some(new)) = (split.is_empty(), new) else {
            continue;
        };
        let mut new = new.clone();
        if let Some(rules) = new["spec"]["rules"].as_array_mut() {
            rules.extend(split);
        }
        match api.patch(&name, &pp(), &Patch::Apply(&new)).await {
            Ok(_) => changed = true,
            // The routes are written again right after, and say what's wrong.
            Err(e) => tracing::warn!(error = %e, name = %name, "couldn't end the split in two steps"),
        }
    }
    if changed {
        tokio::time::sleep(ROUTES_SETTLE).await;
    }
}

/// The Backend of a split's new version. No port name has a dot, so it's
/// never another port's Backend.
fn new_backend_name(base: &str, port: &str) -> String {
    format!("{base}-{port}.new")
}

/// What a route's BackendTrafficPolicy and WAF policy are named after: its
/// name without the suffix of a route of its own (`-r<hash>`, `grouped`).
/// A domain that gets a route of its own (header rules, a path) stays
/// with the same policies, which target the family's routes; so do the
/// filters Envoy Gateway names after them, and the listener keeps its
/// connections. A route without the suffix is its family's name.
pub fn policy_family(route: &str) -> String {
    match route.rsplit_once("-r") {
        Some((head, hash))
            if hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
        {
            head.to_owned()
        }
        _ => route.to_owned(),
    }
}

/// Policy targets: these routes.
fn route_refs(names: &[String]) -> Value {
    json!(names
        .iter()
        .map(|n| json!({ "group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "name": n }))
        .collect::<Vec<_>>())
}

pub use system::WAF_ANNOTATION;

/// Said in the deploy's log when the install refuses a route policy for
/// being older than this agent ([`older_form`]).
pub const OLDER_INSTALL: &str = "This cluster's install is older than Pyo's. Run the command under Refresh this cluster in the cluster's settings. Until then WebSockets don't open on services with the WAF on, and firewall changes can drop open connections.";

/// A route policy as an install older than this agent's admission policy
/// takes it (before 0.51.1), for when that refuses it: the WAF's one per
/// route, without `allowModeOverride` (WebSockets wait, as before), the
/// idle rate limit left out. Empty: no such object there. `None`: no older
/// form.
fn older_form(o: &Value) -> Option<Vec<Value>> {
    match o["kind"].as_str()? {
        "EnvoyExtensionPolicy" => {
            let refs = o["spec"]["targetRefs"].as_array()?;
            let routes = system::waf_routes(o["metadata"]["annotations"][WAF_ANNOTATION].as_str()?);
            if routes.len() != refs.len() {
                return None;
            }
            let mut out = vec![];
            for (r, route) in refs.iter().zip(routes) {
                let mut e = o.clone();
                e["metadata"]["name"] = r["name"].clone();
                e["metadata"]["annotations"][WAF_ANNOTATION] =
                    json!(serde_json::to_string(&route).unwrap_or_default());
                e["spec"]["targetRefs"] = json!([r]);
                e["spec"]["extProc"][0]["processingMode"]
                    .as_object_mut()?
                    .remove("allowModeOverride");
                out.push(e);
            }
            Some(out)
        }
        // An HTTPS Gateway's anchor (the compressor and geoip filters): not
        // there.
        "HTTPRoute" | "BackendTrafficPolicy" | "SecurityPolicy" if is_anchor(o) => Some(vec![]),
        "BackendTrafficPolicy"
            if o["spec"]["rateLimit"] == pyo_proto::firewall::idle_rate_limit() =>
        {
            let mut o = o.clone();
            let spec = o["spec"].as_object_mut()?;
            spec.remove("rateLimit");
            // The Gateway section's route settings, which it doesn't know.
            spec.remove("compressor");
            spec.remove("timeout");
            // Without it a split's visitors would change version from one
            // request to the next: refused instead.
            if spec.contains_key("loadBalancer") {
                return None;
            }
            Some(o["spec"].get("responseOverride").into_iter().map(|_| o.clone()).collect())
        }
        _ => None,
    }
}

/// Said when the install refuses a country rule behind Cloudflare or
/// through the tunnel ([`country_by_header`]).
pub const COUNTRY_HEADER_REFUSED: &str = "This cluster's install is older than Pyo's, so country rules can't apply to domains behind Cloudflare or through Cloudflare Tunnel yet. Run the command under Refresh this cluster in the cluster's settings, then deploy again.";

/// A SecurityPolicy with a country rule as Cloudflare's header
/// (firewall.rs `COUNTRY_HEADER`).
fn country_by_header(o: &Value) -> bool {
    o["spec"]["authorization"]["rules"]
        .as_array()
        .is_some_and(|rules| rules.iter().any(|r| r["principal"]["headers"].is_array()))
}

/// An HTTPS Gateway's anchor route or its policies (`<gateway>-anchor`).
fn is_anchor(o: &Value) -> bool {
    let Some(gateway) = o["metadata"]["name"].as_str().and_then(|n| n.strip_suffix("-anchor")) else {
        return false;
    };
    match o["kind"].as_str() {
        Some("HTTPRoute") => o["spec"]["rules"][0]["filters"][0]["extensionRef"]["name"] == system::NOT_FOUND_FILTER,
        Some("BackendTrafficPolicy") => o["spec"] == system::anchor_policy_spec(gateway),
        Some("SecurityPolicy") => o["spec"] == system::anchor_security_spec(gateway),
        _ => false,
    }
}

/// Which of Pyo Gateway's rules this agent writes
/// ([`pyo_proto::Capabilities::gateway_rules`]).
pub const RULES: u8 = 3;

/// A domain's routes go with the others of its port, unless it has rules
/// of its own (header rules, a path, another entry's listener): then in a
/// route of its own, named after its hostname and path (`-r<hash>` after
/// the usual name). Groups of hostnames by that suffix, with the first
/// domain of each (the only one, for a route of its own), in the domains'
/// order.
fn grouped<'a>(
    domains: impl Iterator<Item = &'a DomainSpec>,
) -> Vec<(String, &'a DomainSpec, Vec<&'a str>)> {
    let mut out: Vec<(String, &DomainSpec, Vec<&str>)> = vec![];
    for d in domains {
        let own = !d.headers.is_empty() || d.path() != "/" || d.shares();
        let v = match (own, d.path()) {
            (false, _) => String::new(),
            (true, "/") => format!("-r{}", host_hash(&d.hostname)),
            (true, path) => format!("-r{}", host_hash(&format!("{}{path}", d.hostname))),
        };
        match out.iter_mut().find(|(x, _, _)| *x == v) {
            Some((_, _, hosts)) => hosts.push(d.hostname.as_str()),
            None => out.push((v, d, vec![d.hostname.as_str()])),
        }
    }
    out
}

/// A domain's rule: its path (and the prefix stripped), then its header
/// rules.
fn rule_for(rule: Value, d: &DomainSpec) -> Value {
    pyo_proto::rules::for_path(with_headers(rule, &d.headers), d.path(), d.strip_prefix)
}

/// A rule that only redirects (the tunnel's to HTTPS), for a domain's path:
/// its match gets the path too.
fn for_path_only(mut rule: Value, d: &DomainSpec) -> Value {
    if d.path() != "/"
        && let Some(m) = rule["matches"].as_array_mut()
    {
        for x in m {
            x["path"] = json!({ "type": "PathPrefix", "value": d.path() });
        }
    }
    rule
}

/// The route of a domain's redirects.
pub fn moved_route_name(base: &str, hostname: &str) -> String {
    format!("{base}-moved-{}", host_hash(hostname))
}

/// A domain redirects as a whole (its "/").
fn redirects_root(d: &DomainSpec) -> bool {
    d.redirects.iter().any(|r| r.path == "/")
}

/// The path a route's service rule matches: "/" without one.
fn route_path(o: &Value) -> String {
    o["spec"]["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["backendRefs"].is_array())
        .find_map(|r| r["matches"][0]["path"]["value"].as_str())
        .unwrap_or("/")
        .to_owned()
}

/// A route that reaches the service (not only redirects): what the
/// service's firewall, rate limits and WAF go on.
fn reaches_service(o: &Value) -> bool {
    o["spec"]["rules"]
        .as_array()
        .is_some_and(|rules| rules.iter().any(|r| r["backendRefs"].is_array()))
}

use pyo_proto::rules::with_headers;

/// A service's route for its tunnel domains on a port: switched ("tunnel")
/// or switching, with or without the redirect to HTTPS ("-plain").
pub fn tunnel_route_name(base: &str, only: bool, redirect: bool, port: &str) -> String {
    format!(
        "{base}-{}{}-{port}",
        if only { "tunnel" } else { "switching" },
        if redirect { "" } else { "-plain" }
    )
}

/// The value of `cf-visitor` Cloudflare sets on a request a visitor made
/// over plain HTTP.
pub const CF_VISITOR_HTTP: &str = r#"{"scheme":"http"}"#;

/// A tunnel route's first rule with the redirect to HTTPS on: a request
/// Cloudflare took over plain HTTP (its `cf-visitor` says so) goes to
/// HTTPS, whatever the zone's own settings.
pub fn tunnel_redirect_rule() -> Value {
    json!({
        "matches": [{ "headers": [{ "type": "Exact", "name": "cf-visitor", "value": CF_VISITOR_HTTP }] }],
        "filters": [{ "type": "RequestRedirect", "requestRedirect": { "scheme": "https", "statusCode": 301 } }],
    })
}

/// Marks a UDP route with the address ranges its port lets in, for the
/// network policy on the proxy's pods ("" when open), and with where the
/// proxy listens for it.
pub const FIREWALL_ANNOTATION: &str = "pyo.dev/firewall";
pub const LISTEN_ANNOTATION: &str = "pyo.dev/listen-port";

/// The firewall's layers for a service, in the order their rules are
/// checked: a port's own IP rule (block rules only, so it can only narrow),
/// then the service's.
pub fn fw_layers(spec: &DeploySpec, port: Option<&Firewall>) -> Vec<Firewall> {
    port.into_iter()
        .chain(spec.firewall.iter())
        .cloned()
        .collect()
}

pub fn ip_blocks_json(layers: &[Firewall]) -> String {
    pyo_proto::firewall::ip_blocks(&layers.iter().collect::<Vec<_>>())
        .map(|b| serde_json::to_string(&b).unwrap_or_default())
        .unwrap_or_default()
}

pub fn api_of_kind(client: &Client, kind: &str) -> Api<DynamicObject> {
    api_of(client, kind)
}

fn api_of(client: &Client, kind: &str) -> Api<DynamicObject> {
    let ar = match kind {
        "Gateway" => gateways(),
        "HTTPRoute" => routes(),
        "TCPRoute" => tcp_routes(),
        "UDPRoute" => udp_routes(),
        "Backend" => backends(),
        "Certificate" => certificates(),
        "CertificateRequest" => certificate_requests(),
        "SecurityPolicy" => security_policies(),
        "BackendTrafficPolicy" => backend_policies(),
        "EnvoyExtensionPolicy" => extension_policies(),
        "HTTPRouteFilter" => route_filters(),
        _ => client_policies(),
    };
    Api::namespaced_with(client.clone(), GATEWAY_NS, &ar)
}

/// Whether the proxy's APIs are there yet: Envoy Gateway's own and the
/// Gateway API's.
pub async fn installed(client: &Client) -> bool {
    api_of(client, "Backend")
        .list(&ListParams::default().limit(1))
        .await
        .is_ok()
        && api_of(client, "Gateway")
            .list(&ListParams::default().limit(1))
            .await
            .is_ok()
}

/// The Job k3s's helm controller runs to install Envoy Gateway's chart
/// (`system::envoy_gateway_chart`).
const CHART_JOB: &str = "helm-install-envoy-gateway";
/// Failed runs of it before the install counts as failed, not under way.
const CHART_FAILURES: i32 = 3;

/// Why the gateway isn't coming up, once that's clear: its chart's install
/// keeps failing (Helm's error is in its job's log, which the agent can't
/// read), or the chart is in but its APIs aren't. None while it's on its
/// way, or without its chart.
pub async fn install_problem(client: &Client) -> Option<String> {
    use k8s_openapi::api::{batch::v1::Job, core::v1::Pod};
    let job = Api::<Job>::namespaced(client.clone(), "kube-system")
        .get_opt(CHART_JOB)
        .await
        .ok()??;
    let status = job.status.unwrap_or_default();
    let condition = |t: &str| {
        status
            .conditions
            .iter()
            .flatten()
            .any(|c| c.type_ == t && c.status == "True")
    };
    if condition("Complete") {
        let lp = ListParams::default().limit(1);
        return missing_apis(
            api_of(client, "Gateway").list(&lp).await.is_ok(),
            api_of(client, "Backend").list(&lp).await.is_ok(),
        );
    }
    let pods = Api::<Pod>::namespaced(client.clone(), "kube-system")
        .list(&ListParams::default().labels(&format!("job-name={CHART_JOB}")))
        .await
        .map(|l| l.items)
        .unwrap_or_default();
    let restarts: i32 = pods
        .iter()
        .flat_map(|p| {
            p.status
                .iter()
                .flat_map(|s| s.container_statuses.iter().flatten())
        })
        .map(|c| c.restart_count)
        .sum();
    chart_failed(condition("Failed"), restarts + status.failed.unwrap_or(0))
}

/// The chart's install counts as failed once its job says so, or after
/// `CHART_FAILURES` failed runs.
fn chart_failed(failed: bool, failures: i32) -> Option<String> {
    (failed || failures >= CHART_FAILURES).then(|| {
        format!(
            "Gateway failed to install. See `sudo k3s kubectl -n kube-system logs job/{CHART_JOB}`."
        )
    })
}

/// What's missing once the chart is in: the Gateway API (the cluster's,
/// or the copy connect.sh applies) or Envoy Gateway's own CRDs.
fn missing_apis(gateway_api: bool, envoy_api: bool) -> Option<String> {
    if !gateway_api {
        Some("Gateway failed to install: this cluster has no Gateway API. Run the cluster's connect command again.".into())
    } else if !envoy_api {
        Some("Gateway failed to install: Envoy Gateway's CRDs are missing. Run the cluster's connect command again.".into())
    } else {
        None
    }
}

/// [`apply_with`] without progress lines, for tests.
#[cfg(test)]
pub async fn apply(
    client: &Client,
    pyo: &PyoApi,
    spec: &DeploySpec,
) -> anyhow::Result<Vec<String>> {
    apply_with(client, pyo, spec, None).await
}

/// Apply a service's routes and remove what it no longer has. Notes for the
/// deployment log come back. A line goes to `progress` while a write waits
/// for an admission webhook that doesn't answer yet (webhook.rs).
pub async fn apply_with(
    client: &Client,
    pyo: &PyoApi,
    spec: &DeploySpec,
    progress: Option<&crate::webhook::Progress>,
) -> anyhow::Result<Vec<String>> {
    let mut notes = vec![];
    let exposed = !spec.domains.is_empty() || spec.ports.iter().any(|p| p.proxied());
    let problem = if exposed {
        install_problem(client).await
    } else {
        None
    };
    if !installed(client).await {
        if exposed {
            notes.push(match &problem {
                Some(p) => p.clone(),
                None => "The gateway is still being installed on this cluster. Its domains and proxied ports start answering with a later deploy.".into(),
            });
        }
        return Ok(notes);
    }
    if let Some(p) = &problem {
        notes.push(p.clone());
    }
    let mut r = route_objects(spec);
    // The routes the service has now: the ones it gets new below must be
    // taken before these go (`new_routes_taken`).
    let routes_before = route_names(client, &spec.service.service_id).await;
    // Behind a CDN, or through the tunnel: its HTTPS client policy as the
    // cluster's websites have theirs otherwise. The tunnel's gets its
    // connectors' pods as they are when it's written (`write_tunnel_policy`).
    let mut w = None;
    for o in r.objects.iter_mut().filter(|o| {
        o["kind"] == "ClientTrafficPolicy" && o["metadata"]["labels"][system::CDN_LABEL].is_string()
    }) {
        let w = match w {
            Some(w) => w,
            None => *w.insert(web_settings(client).await?),
        };
        rewrite_cdn_policy(o, w);
    }
    // New public TCP and UDP ports wait for the servers to free them (a port
    // that just stopped being published straight from them), and stay off
    // the proxy while something else on the cluster publishes them: one
    // server port can't serve both, and the proxy's websites would stop.
    let gw = ports_gateway(spec);
    if let Some(o) = r
        .objects
        .iter_mut()
        .find(|o| o["kind"] == "Gateway" && o["metadata"]["name"] == gw.as_str())
    {
        let current: Vec<String> = api_of(client, "Gateway")
            .get_opt(&gw)
            .await?
            .map(|g| {
                g.data["spec"]["listeners"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|l| l["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let mut keep = vec![];
        for l in o["spec"]["listeners"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let name = l["name"].as_str().unwrap_or("").to_owned();
            let (proto, port) = (
                l["protocol"].as_str().unwrap_or("TCP").to_owned(),
                l["port"].as_i64().unwrap_or(0) as i32,
            );
            if current.contains(&name) {
                keep.push(l);
                continue;
            }
            match port_free(client, &proto, port).await {
                Ok(()) => keep.push(l),
                Err(why) => notes.push(format!(
                    "Port {port}/{proto} isn't going through the gateway yet: {why}"
                )),
            }
        }
        if keep.is_empty() {
            let gw_name = gw.clone();
            r.objects
                .retain(|o| !(o["kind"] == "Gateway" && o["metadata"]["name"] == gw_name.as_str()));
        } else {
            o["spec"]["listeners"] = json!(keep);
        }
    }
    let secrets: Api<Secret> = Api::namespaced(client.clone(), GATEWAY_NS);
    for (secret, cert_id) in &r.uploaded {
        // A domain that had a cert-manager certificate under this name:
        // that one goes first, with its Secret (which it owns), so neither
        // cert-manager nor the owner's deletion takes the uploaded one.
        retire_certificate(client, secret).await?;
        let host = spec
            .domains
            .iter()
            .find(|d| tls_secret(spec, &d.hostname) == *secret)
            .map(|d| d.hostname.clone())
            .unwrap_or_default();
        let cert = pyo
            .certificate(cert_id)
            .await
            .map_err(|e| anyhow::anyhow!("Couldn't get the certificate for {host}: {e}"))?;
        let obj = json!({
            "apiVersion": "v1", "kind": "Secret", "type": "kubernetes.io/tls",
            "metadata": { "name": secret, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": MANAGER, SERVICE_LABEL: spec.service.service_id, "pyo/tls": "custom" } },
            "stringData": { "tls.crt": cert.certificate, "tls.key": cert.private_key },
        });
        secrets.patch(secret, &pp(), &Patch::Apply(&obj)).await?;
    }
    match spec.split {
        Some(_) => begin_split(client, spec, &r.objects).await?,
        None => end_split(client, spec, &r.objects).await,
    }
    let mut wanted: BTreeMap<(String, String), ()> = BTreeMap::new();
    for o in &r.objects {
        let kind = o["kind"].as_str().unwrap_or("").to_owned();
        let name = o["metadata"]["name"].as_str().unwrap_or("").to_owned();
        let api = api_of(client, &kind);
        let tunnel_policy = kind == "ClientTrafficPolicy"
            && o["metadata"]["labels"][system::CDN_LABEL] == system::TUNNEL_CDN;
        // Right after the cluster's connect command, cert-manager's webhook
        // may not answer yet: the write waits for it (webhook.rs).
        let client_policy = kind == "ClientTrafficPolicy";
        let written = crate::webhook::retrying(&kind, progress, || {
            let (api, name) = (&api, &name);
            async move {
                if tunnel_policy {
                    write_tunnel_policy(client, name, o.clone()).await
                } else if client_policy {
                    write_client_policy(api, name, o).await
                } else {
                    api.patch(name, &pp(), &Patch::Apply(o)).await.map(|_| ())
                }
            }
        })
        .await;
        let older = older_form(o);
        match written {
            Ok(()) => {}
            // An install older than this agent: the object as it had it,
            // and it's said.
            Err(e) if older.is_some() && crate::refused::is_refusal(&e) => {
                tracing::warn!(error = %e, kind = %kind, name = %name, "the install is older than the agent: written as it had it");
                // The anchor changes nothing a visitor sees until compression
                // is on, which the API refuses before the install is current.
                if !is_anchor(o) && !notes.iter().any(|n| n == OLDER_INSTALL) {
                    notes.push(OLDER_INSTALL.into());
                }
                for o in older.into_iter().flatten() {
                    let name = o["metadata"]["name"].as_str().unwrap_or("").to_owned();
                    api.patch(&name, &pp(), &Patch::Apply(&o))
                        .await
                        .map_err(|e| anyhow::anyhow!("{kind} {name}: {e}"))?;
                    wanted.insert((kind.clone(), name), ());
                }
                continue;
            }
            // An install older than this agent refuses a country rule as
            // Cloudflare's header (behind Cloudflare, through the tunnel).
            // Leaving it out would let in whom it blocks: the deploy stops
            // here, its routes as they were, and it says what to run.
            Err(e) if kind == "SecurityPolicy" && country_by_header(o) && crate::refused::is_refusal(&e) => {
                tracing::warn!(error = %e, name = %name, "the install refuses a country rule through Cloudflare");
                return Err(anyhow::anyhow!(COUNTRY_HEADER_REFUSED));
            }
            // An install older than this agent doesn't know the tunnel's
            // policy: the rest of the routes still go on, and it's said.
            Err(e) if tunnel_policy && crate::refused::is_refusal(&e) => {
                crate::tunnel::refused_now(&e);
                notes.push(crate::tunnel::REFUSED.into());
                continue;
            }
            Err(kube::Error::Api(e)) if e.code == 404 && kind == "Certificate" => {
                notes.push("cert-manager is still being installed on this cluster. HTTPS starts with a later deploy.".into());
            }
            // An API not there (yet): routing waits for a later deploy.
            Err(kube::Error::Api(e)) if e.code == 404 => {
                notes.push(format!("The gateway isn't ready on this cluster yet ({kind}). Its domains start answering with a later deploy."));
                return Ok(notes);
            }
            // Its webhook didn't answer within the wait: what to do, in
            // plain words (Kubernetes's own text goes to the agent's log).
            Err(e) if crate::webhook::unavailable(&e) => {
                return Err(anyhow::anyhow!(crate::webhook::gave_up(&kind, &e)));
            }
            Err(e) => return Err(anyhow::anyhow!("{kind} {name}: {e}")),
        }
        wanted.insert((kind, name), ());
    }
    // Its ports on every address of the servers, as its listeners now are.
    crate::visitors::follow(client).await;
    // Secrets the Gateway used before and no longer does.
    let before: Vec<String> = api_of(client, "Gateway")
        .get_opt(&base_name(spec))
        .await
        .ok()
        .flatten()
        .and_then(|g| g.annotations().get(SECRETS_ANNOTATION).cloned())
        .map(|s| {
            s.split(',')
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    for old in before.iter().filter(|s| !r.secrets.contains(s)) {
        let _ = secrets.delete(old, &DeleteParams::default()).await;
    }
    // Make before break: the old routes go once Envoy Gateway serves the
    // new ones. Else they stay for the next sync.
    if new_routes_taken(client, &spec.service.service_id, &wanted, &routes_before).await {
        remove_stale(client, &spec.service.service_id, &wanted, &r.secrets).await;
    } else {
        tracing::warn!(service = %spec.service.service_id, "the gateway hasn't taken the new routes: the old ones stay");
        notes.push(ROUTES_WAITING.into());
    }
    // The firewall on UDP ports: the proxy pods' network policy.
    // (The details go to the agent's log; the deploy's log says it plainly.)
    if let Err(e) = crate::firewall::proxy_policy(client).await {
        tracing::warn!(error = %format!("{e:#}"), "couldn't apply the firewall for UDP ports");
        notes.push(
            "The firewall for UDP ports couldn't be updated. It keeps its previous rules.".into(),
        );
    }
    // The WAF's settings, from every route's: only while it's on in this
    // cluster (the deploy carries its WAF then) and installed.
    if let Err(e) = crate::waf::settings(client, spec.waf.is_some()).await {
        tracing::warn!(error = %format!("{e:#}"), "couldn't update the WAF's settings");
        notes
            .push("The WAF's settings couldn't be updated. It keeps its previous settings.".into());
    }
    Ok(notes)
}

/// The newest domains (and request timeout) this agent has seen per
/// service (by their `routes_revision`), and a lock per service: a deploy, its rollback, a
/// firewall sync and a routes sync each apply a service's routes, one at a
/// time, with the newest domains whichever of them carried those. So a
/// rollback, or a deploy handed out before a domain changed, never brings
/// back a removed domain or drops a new one.
#[derive(Clone, Default)]
pub struct RouteState(std::sync::Arc<RouteStateInner>);

/// A service's newest routes revision, with its domains, request timeout,
/// compression and idle timeout.
type Newest = (i64, Vec<DomainSpec>, Option<u32>, bool, Option<u32>, Option<pyo_proto::SplitSpec>);

#[derive(Default)]
pub struct RouteStateInner {
    newest: std::sync::Mutex<std::collections::HashMap<String, Newest>>,
    locks:
        std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
}

impl RouteState {
    fn lock_for(&self, service_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        self.0
            .locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(service_id.to_owned())
            .or_default()
            .clone()
    }

    /// The spec's domains and request timeout when they're the newest seen
    /// (remembered then), else the newest instead.
    pub fn settle(&self, spec: &mut DeploySpec) {
        let mut newest = self.0.newest.lock().unwrap_or_else(|e| e.into_inner());
        match newest.get(&spec.service.service_id) {
            Some((revision, domains, timeout, compression, idle, split)) if *revision > spec.routes_revision => {
                spec.domains = domains.clone();
                spec.request_timeout = *timeout;
                spec.compression = *compression;
                spec.idle_timeout = *idle;
                spec.split = split.clone();
                spec.routes_revision = *revision;
            }
            _ => {
                newest.insert(
                    spec.service.service_id.clone(),
                    (
                        spec.routes_revision,
                        spec.domains.clone(),
                        spec.request_timeout,
                        spec.compression,
                        spec.idle_timeout,
                        spec.split.clone(),
                    ),
                );
            }
        }
    }
}

/// A service's routes as a spec to apply: only what routes are made of
/// (never its variables). Its WAF only while the cluster runs the WAF's
/// engine (`waf`).
pub fn target_spec(t: &pyo_proto::FirewallTarget, waf: bool) -> anyhow::Result<DeploySpec> {
    Ok(serde_json::from_value(json!({
        "deploymentId": "", "service": t.service, "projectId": t.project_id, "image": "", "replicas": 0, "env": [],
        "ports": t.ports, "domains": t.domains, "routesRevision": t.routes_revision, "requestTimeout": t.request_timeout,
        "compression": t.compression, "idleTimeout": t.idle_timeout, "split": t.split,
        "resources": { "cpuRequest": 0, "cpuLimit": 0, "memoryRequest": 0, "memoryLimit": 0 },
        "healthCheck": { "type": "none", "path": "", "port": 0, "command": "", "initialDelaySeconds": 0, "periodSeconds": 0 },
        "volumes": [], "timeoutSeconds": 0, "networkIsolation": t.network_isolation, "firewall": t.firewall,
        "waf": t.waf.as_ref().filter(|_| waf), "site": t.site,
    }))?)
}

/// How this agent writes a service's routes: a fingerprint of the objects
/// it makes for a few sample services (public and tailnet domains, HTTPS
/// with its redirect, a firewall rule, a static site, a public TCP port).
/// Sent with each heartbeat. When it isn't the one Pyo last saw, Pyo sends
/// every running service's routes again (pyo-api's routes.rs
/// `resend_on_change`), so a new default for routes reaches the services
/// already there after an update, not only those changed since.
pub fn routes_version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| fingerprint(&sample_targets()))
}

/// FNV-1a of the route objects made for these services, in order.
fn fingerprint(targets: &[pyo_proto::FirewallTarget]) -> String {
    let mut objects: Vec<String> = targets
        .iter()
        .filter_map(|t| target_spec(t, true).ok())
        .flat_map(|s| route_objects(&s).objects)
        .map(|o| {
            let mut out = String::new();
            canonical(&o, &mut out);
            out
        })
        .collect();
    objects.sort();
    let hash = objects
        .join("\n")
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        });
    format!("{hash:016x}")
}

/// A JSON value written with its keys in order, so the fingerprint doesn't
/// follow how a build orders them.
fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                canonical(&m[k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(x, out);
            }
            out.push(']');
        }
        _ => out.push_str(&v.to_string()),
    }
}

/// The services [`routes_version`] is made from, as a sync sends them.
fn sample_targets() -> Vec<pyo_proto::FirewallTarget> {
    let target = |name: &str, extra: Value| {
        let mut t = json!({
            "service": { "serviceId": format!("svc_{name}"), "name": name, "namespace": "sample", "workloadKind": "Deployment" },
            "projectId": "prj_sample", "routesRevision": 1, "firewall": {},
            "ports": [{ "name": "http", "containerPort": 8080, "protocol": "HTTP", "exposure": "http", "publicPort": null }],
            "domains": [
                { "hostname": format!("{name}.example.com"), "portName": "http", "tls": "letsencrypt", "redirectHttps": true },
                { "hostname": format!("{name}-plain.example.com"), "portName": "http" },
                { "hostname": format!("{name}.sample.ts.net"), "portName": "http" },
            ],
        });
        if let (Some(t), Value::Object(extra)) = (t.as_object_mut(), extra) {
            t.extend(extra);
        }
        serde_json::from_value(t).ok()
    };
    [
        target("web", json!({})),
        target(
            "guarded",
            json!({ "firewall": { "rules": [{ "id": "fw_1", "action": "block", "sources": ["203.0.113.0/24"] }] } }),
        ),
        target("site", json!({ "site": { "deploy": "dpl_sample" } })),
        target(
            "db",
            json!({ "domains": [], "ports": [{ "name": "pg", "containerPort": 5432, "protocol": "TCP", "exposure": "loadbalancer", "publicPort": 5432, "proxy": {} }] }),
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Apply a service's routes ([`apply`]) with the newest domains seen
/// ([`RouteState`]), one apply per service at a time: what every rollout,
/// rollback, firewall sync and routes sync goes through. With
/// `only_if_running`, a service without its workload here (deleted, or
/// its first rollout not that far yet) only has its domains remembered,
/// and None comes back. Else the notes and the domains applied.
pub async fn apply_routes(
    agent: &crate::Agent,
    spec: &DeploySpec,
    only_if_running: bool,
    progress: Option<&crate::webhook::Progress>,
) -> anyhow::Result<Option<(Vec<String>, Vec<DomainSpec>)>> {
    let lock = agent.routes.lock_for(&spec.service.service_id);
    let _held = lock.lock().await;
    let mut spec = spec.clone();
    agent.routes.settle(&mut spec);
    if only_if_running && !workload_exists(&agent.kube, &spec.service).await? {
        return Ok(None);
    }
    // Before anyone can reach them, so their first visitors are counted.
    crate::traffic::link::before_routes(agent, &spec).await;
    let notes = apply_with(&agent.kube, &agent.api, &spec, progress).await?;
    Ok(Some((notes, spec.domains)))
}

/// `SyncRoutes`: a service's domains changed; its routes follow, in place.
/// Only gateway objects change (in `pyo-gateway`): its pods aren't touched,
/// and the proxies update their routes without dropping connections.
pub async fn sync_routes(
    agent: &crate::Agent,
    target: &pyo_proto::FirewallTarget,
) -> anyhow::Result<String> {
    let spec = target_spec(target, true)?;
    match apply_routes(agent, &spec, true, None).await? {
        // Its first rollout applies them (with these domains, or newer).
        None => Ok(format!(
            "{} isn't running here yet. Its rollout applies its domains",
            target.service.name
        )),
        Some((notes, domains)) if notes.is_empty() => Ok(format!(
            "{} domain(s) of {} in place",
            domains.len(),
            target.service.name
        )),
        Some((notes, _)) => Ok(notes.join(" ")),
    }
}

/// Whether a server port is free for the gateway: no other public
/// Service on the cluster has it, and no ServiceLB pod (other than the
/// proxy's) still holds it on a server. One that's on its way out (a port
/// that just stopped bypassing the proxy) is waited for, up to 90 seconds.
async fn port_free(client: &Client, protocol: &str, port: i32) -> Result<(), String> {
    use k8s_openapi::api::core::v1::{Pod, Service};
    let services = Api::<Service>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(|e| e.to_string())?;
    for svc in services.items {
        let ns = svc.namespace().unwrap_or_default();
        // A public port held while the cluster's public traffic is off too.
        let held = crate::rollout::Published::of(&svc).map(|p| p.kind);
        let Some(spec) = svc.spec.as_ref().filter(|s| {
            s.type_.as_deref() == Some("LoadBalancer") || held.as_deref() == Some("LoadBalancer")
        }) else {
            continue;
        };
        if ns == GATEWAY_NS {
            continue;
        }
        if spec
            .ports
            .iter()
            .flatten()
            .any(|p| p.port == port && p.protocol.as_deref().unwrap_or("TCP") == protocol)
        {
            return Err(format!(
                "{ns}/{} publishes it on the servers. Free the port there, then deploy again.",
                svc.name_any()
            ));
        }
    }
    let pods: Api<Pod> = Api::namespaced(client.clone(), "kube-system");
    for _ in 0..45 {
        let held = pods
            .list(&ListParams::default().labels("svccontroller.k3s.cattle.io/svcnamespace"))
            .await
            .map_err(|e| e.to_string())?
            .items
            .into_iter()
            .filter(|p| {
                p.labels()
                    .get("svccontroller.k3s.cattle.io/svcnamespace")
                    .map(String::as_str)
                    != Some(GATEWAY_NS)
            })
            .filter(|p| {
                p.spec.as_ref().is_some_and(|s| s.node_name.is_some())
                    && !matches!(
                        p.status.as_ref().and_then(|s| s.phase.as_deref()),
                        Some("Succeeded" | "Failed")
                    )
            })
            .any(|p| {
                p.spec
                    .iter()
                    .flat_map(|s| &s.containers)
                    .flat_map(|c| c.ports.iter().flatten())
                    .any(|cp| {
                        cp.host_port == Some(port)
                            && cp.protocol.as_deref().unwrap_or("TCP") == protocol
                    })
            });
        if !held {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    Err("the servers still hold it for a service that published it directly. Deploy again in a minute.".into())
}

/// Before a deploy changes the Services: listeners of ports that no longer
/// go through the gateway come off its servers first, so a port moving
/// to its own public address finds it free. Notes for the log come back.
pub async fn release_ports(client: &Client, spec: &DeploySpec) -> anyhow::Result<Vec<String>> {
    if !installed(client).await {
        return Ok(vec![]);
    }
    let api = api_of(client, "Gateway");
    let gw = ports_gateway(spec);
    let Some(existing) = api.get_opt(&gw).await? else {
        return Ok(vec![]);
    };
    let wanted: Vec<String> = spec
        .ports
        .iter()
        .filter(|p| p.proxied())
        .map(listener_name)
        .collect();
    let listeners = existing.data["spec"]["listeners"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let keep: Vec<Value> = listeners
        .iter()
        .filter(|l| {
            l["name"]
                .as_str()
                .is_some_and(|n| wanted.iter().any(|w| w == n))
        })
        .cloned()
        .collect();
    if keep.len() == listeners.len() {
        return Ok(vec![]);
    }
    let gone: Vec<String> = listeners
        .iter()
        .filter(|l| !keep.contains(l))
        .map(|l| format!("{}/{}", l["port"], l["protocol"].as_str().unwrap_or("")))
        .collect();
    if keep.is_empty() {
        api.delete(&gw, &DeleteParams::default()).await?;
    } else {
        let obj = json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
            "metadata": { "name": gw, "namespace": GATEWAY_NS, "labels": existing.labels() },
            "spec": { "gatewayClassName": "pyo", "listeners": keep },
        });
        api.patch(&gw, &pp(), &Patch::Apply(&obj)).await?;
    }
    crate::visitors::follow(client).await;
    Ok(vec![format!(
        "Port(s) {} no longer go through the gateway",
        gone.join(", ")
    )])
}

/// The kinds of a service's objects in `pyo-gateway` (labelled with its id).
const SERVICE_KINDS: [&str; 10] = [
    "HTTPRoute",
    "TCPRoute",
    "UDPRoute",
    "SecurityPolicy",
    "ClientTrafficPolicy",
    "BackendTrafficPolicy",
    "EnvoyExtensionPolicy",
    "Gateway",
    "Backend",
    "Certificate",
];

/// A cert-manager Certificate whose Secret name is about to hold an
/// uploaded certificate: deleted and waited for, its Secret orphaned. The
/// Secret stays, so the HTTPS listener that names it keeps serving, and the
/// caller writes the uploaded certificate over it at once. Deleting the
/// Secret first left the listener without one for seconds: new HTTPS
/// connections to the domain failed (measured in the traffic test, as a
/// domain moved to Cloudflare Tunnel). Kubernetes takes the Certificate's
/// owner reference off the Secret as it orphans it, so neither cert-manager
/// nor the Certificate's deletion takes the uploaded one. Its requests are
/// orphaned with the Secret: they go next ([`remove_requests`]), also when
/// the Certificate went in an earlier deploy and they're still there.
async fn retire_certificate(client: &Client, name: &str) -> anyhow::Result<()> {
    let certs = api_of(client, "Certificate");
    if certs.get_opt(name).await?.is_none() {
        remove_requests(client, name).await;
        return Ok(());
    }
    match certs.delete(name, &DeleteParams::orphan()).await {
        Ok(_) => {}
        Err(kube::Error::Api(e)) if e.code == 404 => {}
        Err(e) => return Err(e.into()),
    }
    for _ in 0..30 {
        if certs.get_opt(name).await?.is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    remove_requests(client, name).await;
    Ok(())
}

/// On a CertificateRequest, set by cert-manager: the Certificate it's for,
/// and the Secret with the private key it was made with.
const REQUEST_CERTIFICATE: &str = "cert-manager.io/certificate-name";
const REQUEST_KEY_SECRET: &str = "cert-manager.io/private-key-secret-name";

/// What a retired Certificate leaves behind besides its Secret: its
/// CertificateRequests, orphaned like the Secret. One still being issued
/// then went on for good, with its Order, its Challenge and a solver pod
/// (seen on an install: Let's Encrypt's check tried every 75 seconds for
/// 13 days, for a domain that no longer resolved). Each request made for
/// the Certificate goes. Kubernetes then collects the Order, the Challenge
/// and the solver's objects, which the request owns. The Secret with the
/// request's private key goes too, by the name the request gives it
/// (`<certificate>-<suffix>`, so never the Certificate's own Secret, which
/// serves). Nothing here stops the upload: on an install that doesn't
/// allow it yet (until a refresh or the cluster's connect command), or on
/// any other error, the requests stay and it's logged.
async fn remove_requests(client: &Client, cert: &str) {
    let requests = api_of(client, "CertificateRequest");
    let list = match requests.list(&ListParams::default()).await {
        Ok(l) => l.items,
        // cert-manager isn't installed: no requests.
        Err(kube::Error::Api(e)) if e.code == 404 => return,
        Err(e) if crate::refused::is_refusal(&e) => {
            tracing::warn!(certificate = %cert, error = %e, "the cluster's install doesn't allow removing a retired certificate's requests yet (run the cluster's connect command)");
            return;
        }
        Err(e) => {
            tracing::warn!(certificate = %cert, error = %e, "couldn't list a retired certificate's requests");
            return;
        }
    };
    let secrets: Api<Secret> = Api::namespaced(client.clone(), GATEWAY_NS);
    let key_prefix = format!("{cert}-");
    for r in list
        .iter()
        .filter(|r| r.annotations().get(REQUEST_CERTIFICATE).map(String::as_str) == Some(cert))
    {
        let name = r.name_any();
        match requests.delete(&name, &DeleteParams::default()).await {
            Ok(_) => {
                tracing::info!(certificate = %cert, request = %name, "removed a retired certificate's request");
            }
            Err(kube::Error::Api(e)) if e.code == 404 => {}
            Err(e) => {
                tracing::warn!(certificate = %cert, request = %name, error = %e, "couldn't remove a retired certificate's request");
                continue;
            }
        }
        // Gone already once the request was issued: fine.
        if let Some(key) = r
            .annotations()
            .get(REQUEST_KEY_SECRET)
            .filter(|k| k.starts_with(key_prefix.as_str()))
        {
            let _ = secrets.delete(key, &DeleteParams::default()).await;
        }
    }
}

/// Said when the old routes stay because the new ones weren't taken in time.
pub const ROUTES_WAITING: &str = "The gateway hasn't taken this service's new routes yet. Its old routes keep answering until it has.";

/// How long the old routes wait for the new ones to be taken.
#[cfg(not(test))]
const ROUTES_TAKEN_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(test)]
const ROUTES_TAKEN_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// After the new routes are taken, before the old ones go: Envoy Gateway
/// writes a route's status apart from sending it to the proxies, so the
/// proxies may not have it yet (one probe still got a 404 in the traffic
/// test without this).
#[cfg(not(test))]
const ROUTES_SETTLE: std::time::Duration = std::time::Duration::from_secs(3);
#[cfg(test)]
const ROUTES_SETTLE: std::time::Duration = std::time::Duration::from_millis(50);

/// The names of a service's HTTPRoutes.
async fn route_names(client: &Client, service_id: &str) -> std::collections::BTreeSet<String> {
    api_of(client, "HTTPRoute")
        .list(&ListParams::default().labels(&format!("{SERVICE_LABEL}={service_id}")))
        .await
        .map(|l| l.items.iter().map(|o| o.name_any()).collect())
        .unwrap_or_default()
}

/// Whether Envoy Gateway took a route: each of its parents says Accepted
/// and ResolvedRefs.
pub fn route_accepted(o: &Value) -> bool {
    o["status"]["parents"].as_array().is_some_and(|ps| {
        !ps.is_empty()
            && ps.iter().all(|p| {
                let ok = |t: &str| {
                    p["conditions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|c| c["type"] == t && c["status"] == "True")
                };
                ok("Accepted") && ok("ResolvedRefs")
            })
    })
}

/// Make before break: when a service's routes are renamed (a domain going
/// through the tunnel, or only through it), its old routes may go only
/// once Envoy Gateway took the new ones. Deleting them at once let it see
/// the old gone before the new one was in, and the domain answered 404 for
/// about a second (measured in the traffic test). Only while Envoy Gateway
/// runs, which the old routes' own status shows: nothing waits for a
/// status nobody writes. False when the new routes weren't taken in time.
async fn new_routes_taken(
    client: &Client,
    service_id: &str,
    wanted: &BTreeMap<(String, String), ()>,
    before: &std::collections::BTreeSet<String>,
) -> bool {
    let api = api_of(client, "HTTPRoute");
    let Ok(list) = api
        .list(&ListParams::default().labels(&format!("{SERVICE_LABEL}={service_id}")))
        .await
    else {
        return true;
    };
    let wanted_route = |n: &str| wanted.contains_key(&("HTTPRoute".to_owned(), n.to_owned()));
    let serving_stale = list.items.iter().any(|o| {
        !wanted_route(&o.name_any()) && route_accepted(&serde_json::to_value(o).unwrap_or_default())
    });
    let new: Vec<&str> = wanted
        .keys()
        .filter(|(k, n)| k == "HTTPRoute" && !before.contains(n))
        .map(|(_, n)| n.as_str())
        .collect();
    if !serving_stale || new.is_empty() {
        return true;
    }
    let deadline = tokio::time::Instant::now() + ROUTES_TAKEN_WAIT;
    loop {
        let mut all = true;
        for n in &new {
            let taken = match api.get_opt(n).await {
                Ok(Some(o)) => route_accepted(&serde_json::to_value(&o).unwrap_or_default()),
                _ => false,
            };
            all &= taken;
        }
        if all {
            tokio::time::sleep(ROUTES_SETTLE).await;
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// Remove a service's objects that aren't in `wanted` (everything, when
/// empty), and the Secrets of the certificates removed (cert-manager keeps
/// those otherwise), unless one of `keep` (Secrets its Gateway still uses).
async fn remove_stale(
    client: &Client,
    service_id: &str,
    wanted: &BTreeMap<(String, String), ()>,
    keep: &[String],
) {
    let secrets: Api<Secret> = Api::namespaced(client.clone(), GATEWAY_NS);
    for kind in SERVICE_KINDS {
        let api = api_of(client, kind);
        let Ok(list) = api
            .list(&ListParams::default().labels(&format!("{SERVICE_LABEL}={service_id}")))
            .await
        else {
            continue;
        };
        for o in list.items {
            let name = o.name_any();
            if wanted.contains_key(&(kind.to_owned(), name.clone())) {
                continue;
            }
            if kind == "Gateway" {
                for s in o
                    .annotations()
                    .get(SECRETS_ANNOTATION)
                    .map(|s| s.split(',').map(str::to_owned).collect::<Vec<_>>())
                    .unwrap_or_default()
                {
                    if !keep.contains(&s) {
                        let _ = secrets.delete(&s, &DeleteParams::default()).await;
                    }
                }
            }
            let _ = api.delete(&name, &DeleteParams::default()).await;
            // A Certificate's Secret is named after it (the admission policy
            // holds it to that).
            if kind == "Certificate" && !keep.contains(&name) {
                let _ = secrets.delete(&name, &DeleteParams::default()).await;
            }
        }
    }
}

/// Whether a service's workload is on the cluster (and not on its way
/// out): a firewall sync handed out before the service was deleted must not
/// put its routes back.
pub async fn workload_exists(
    client: &Client,
    service: &pyo_proto::ServiceRef,
) -> anyhow::Result<bool> {
    use k8s_openapi::api::{
        apps::v1::{Deployment, StatefulSet},
        batch::v1::CronJob,
    };
    let ns = service.namespace.as_str();
    let meta = match service.workload_kind.as_str() {
        "StatefulSet" => Api::<StatefulSet>::namespaced(client.clone(), ns)
            .get_opt(&service.name)
            .await?
            .map(|w| w.metadata),
        "CronJob" => Api::<CronJob>::namespaced(client.clone(), ns)
            .get_opt(&service.name)
            .await?
            .map(|w| w.metadata),
        _ => Api::<Deployment>::namespaced(client.clone(), ns)
            .get_opt(&service.name)
            .await?
            .map(|w| w.metadata),
    };
    let running = meta.is_some_and(|m| {
        m.deletion_timestamp.is_none()
            && m.labels.as_ref().and_then(|l| l.get(SERVICE_LABEL)) == Some(&service.service_id)
    });
    // A static site has no workload: its marker says it's live.
    Ok(running || crate::sites::marked(client, service).await?)
}

/// How old a service's gateway objects must all be before they're
/// collected without a workload: a first deploy writes its routes before
/// its workload is up.
const ORPHAN_AFTER_SECS: i64 = 10 * 60;

/// Service ids in `pyo-gateway` with nothing behind them: no workload
/// (`live`), no rollout under way (`deploying`), and every object (its
/// newest creation time, in seconds) at least `min_age` old.
pub fn orphans(
    found: &BTreeMap<String, i64>,
    live: &std::collections::BTreeSet<String>,
    deploying: impl Fn(&str) -> bool,
    now: i64,
    min_age: i64,
) -> Vec<String> {
    found
        .iter()
        .filter(|(id, newest)| {
            !live.contains(*id) && now.saturating_sub(**newest) >= min_age && !deploying(id)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Whether a service in this namespace is a static site with its marker
/// (sites.rs).
async fn static_marked(client: &Client, ns: &str, service_id: &str) -> anyhow::Result<bool> {
    let list = match Api::<Secret>::namespaced(client.clone(), ns)
        .list(&ListParams::default().labels(&format!(
            "{SERVICE_LABEL}={service_id},{}",
            crate::sites::MARKER_LABEL
        )))
        .await
    {
        Ok(l) => l,
        // Not a namespace Pyo writes in (any more): no marker.
        Err(kube::Error::Api(e)) if matches!(e.code, 403 | 404) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    Ok(list
        .items
        .iter()
        .any(|s| s.metadata.deletion_timestamp.is_none()))
}

/// Every service id that has a workload on the cluster.
async fn live_services(client: &Client) -> anyhow::Result<std::collections::BTreeSet<String>> {
    use k8s_openapi::api::{
        apps::v1::{Deployment, StatefulSet},
        batch::v1::CronJob,
    };
    let lp = ListParams::default().labels(SERVICE_LABEL);
    let mut live = std::collections::BTreeSet::new();
    let id = |m: &kube::api::ObjectMeta| {
        m.labels
            .as_ref()
            .and_then(|l| l.get(SERVICE_LABEL))
            .cloned()
    };
    live.extend(
        Api::<Deployment>::all(client.clone())
            .list(&lp)
            .await?
            .items
            .iter()
            .filter_map(|w| id(&w.metadata)),
    );
    live.extend(
        Api::<StatefulSet>::all(client.clone())
            .list(&lp)
            .await?
            .items
            .iter()
            .filter_map(|w| id(&w.metadata)),
    );
    live.extend(
        Api::<CronJob>::all(client.clone())
            .list(&lp)
            .await?
            .items
            .iter()
            .filter_map(|w| id(&w.metadata)),
    );
    Ok(live)
}

/// Garbage collection: removes the gateway objects (routes, Gateways,
/// Backends, policies, certificates and their Secrets) of services with no
/// workload on the cluster, such as a deleted service's that a firewall
/// sync put back. Any error stops it before it removes anything. The
/// services removed come back.
pub async fn collect(agent: &crate::Agent) -> anyhow::Result<Vec<String>> {
    collect_older_than(&agent.kube, &agent.deploying, ORPHAN_AFTER_SECS).await
}

async fn collect_older_than(
    client: &Client,
    deploying: &crate::Deploying,
    min_age: i64,
) -> anyhow::Result<Vec<String>> {
    if !installed(client).await {
        return Ok(vec![]);
    }
    // Each service's newest object first, its workloads after: a rollout
    // that starts in between is in `deploying` by the time it's read.
    let mut found: BTreeMap<String, i64> = BTreeMap::new();
    // Each service's namespace, to find a static site's marker there.
    let mut namespaces: BTreeMap<String, String> = BTreeMap::new();
    for kind in SERVICE_KINDS {
        let list = match api_of(client, kind)
            .list(&ListParams::default().labels(SERVICE_LABEL))
            .await
        {
            Ok(l) => l.items,
            // Not installed (cert-manager still coming): none of those.
            Err(kube::Error::Api(e)) if e.code == 404 => vec![],
            Err(e) => return Err(e.into()),
        };
        for o in list {
            let Some(id) = o
                .labels()
                .get(SERVICE_LABEL)
                .filter(|id| !id.is_empty())
                .cloned()
            else {
                continue;
            };
            let created = o
                .metadata
                .creation_timestamp
                .as_ref()
                .map(|t| t.0.as_second())
                .unwrap_or(i64::MAX);
            if let Some(ns) = o.labels().get("pyo/project-namespace") {
                namespaces.insert(id.clone(), ns.clone());
            }
            let newest = found.entry(id).or_insert(i64::MIN);
            *newest = (*newest).max(created);
        }
    }
    if found.is_empty() {
        return Ok(vec![]);
    }
    let mut live = live_services(client).await?;
    // Static sites have no workload, only their marker.
    for (id, ns) in &namespaces {
        if !live.contains(id) && static_marked(client, ns, id).await? {
            live.insert(id.clone());
        }
    }
    let now = k8s_openapi::jiff::Timestamp::now().as_second();
    let gone = orphans(&found, &live, |id| deploying.contains(id), now, min_age);
    for id in &gone {
        tracing::info!(service_id = %id, "removing the gateway objects of a service with no workload");
        remove_stale(client, id, &BTreeMap::new(), &[]).await;
    }
    if !gone.is_empty() {
        let _ = crate::firewall::proxy_policy(client).await;
        crate::visitors::follow(client).await;
    }
    Ok(gone)
}

/// [`collect`] every 10 minutes (the first a few minutes after the agent
/// starts), unless the cluster's policy is read only.
pub async fn collect_loop(agent: crate::Agent) {
    tokio::time::sleep(std::time::Duration::from_secs(3 * 60)).await;
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(10 * 60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if agent
            .policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .read_only
        {
            continue;
        }
        if let Err(e) = collect(&agent).await {
            tracing::warn!(error = %format!("{e:#}"), "couldn't collect the gateway's leftover objects");
        }
    }
}

/// A deleted service: all its routes, Gateway, Backends and certificates.
pub async fn remove(client: &Client, service_id: &str) {
    if installed(client).await {
        remove_stale(client, service_id, &BTreeMap::new(), &[]).await;
        let _ = crate::firewall::proxy_policy(client).await;
        crate::visitors::follow(client).await;
    }
}

/// The fixed objects of the proxy: its settings, class, shared Gateway and
/// client policies (with origin pull as last set). Retried until the APIs
/// exist (Envoy Gateway installs a minute or so after the manifest). Run at
/// each start, so a new GeoIP image (`PYO_GEOIP_IMAGE`, from the install
/// manifest that also allows it) reaches the proxies, which then roll. The
/// tailnet Gateway follows the API's wanted list (tailnet.rs).
/// One the cluster's install refuses (older than Pyo's, until the
/// cluster's connect command runs) waits for that install to change. So do
/// client policies and the proxies' settings written as an older install
/// accepts them ([`headers_kept`], [`priority_left_out`],
/// [`gateway_kept`]): they're written again once it changes.
pub async fn ensure(client: Client) {
    let mut refusals = 0;
    loop {
        match ensure_once(&client).await {
            Ok(()) if headers_kept() || priority_left_out() || gateway_kept() || FILTER_REFUSED.load(Ordering::Relaxed) => {
                refusals += 1;
                crate::refused::wait_for_install(&client, refusals).await;
            }
            Ok(()) => {
                tracing::info!("gateway ready");
                return;
            }
            Err(e) if crate::refused::in_chain(&e) => {
                refusals += 1;
                tracing::warn!(error = %format!("{e:#}"), "the cluster's install refuses the gateway's settings; run the cluster's connect command (tried again once the install changes)");
                crate::refused::wait_for_install(&client, refusals).await;
            }
            Err(e) => {
                tracing::info!(error = %format!("{e:#}"), "gateway not ready yet; retrying");
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
        }
    }
}

/// The servers' own addresses on the pod network, as the tailnet listeners
/// admit them (system.rs `tailnet_server_cidrs`).
pub async fn server_cidrs(client: &Client) -> kube::Result<Vec<String>> {
    let nodes = Api::<k8s_openapi::api::core::v1::Node>::all(client.clone())
        .list(&ListParams::default())
        .await?
        .items;
    let ranges: Vec<String> = nodes
        .into_iter()
        .filter_map(|n| n.spec)
        .flat_map(|s| {
            s.pod_cidrs
                .filter(|c| !c.is_empty())
                .or(s.pod_cidr.map(|c| vec![c]))
                .unwrap_or_default()
        })
        .collect();
    Ok(system::tailnet_server_cidrs(
        ranges.iter().map(String::as_str),
    ))
}

/// The cluster's public traffic as the API last said: 0 not heard yet,
/// 1 on, 2 off.
static PUBLIC: AtomicU8 = AtomicU8::new(0);

fn heard_public() -> Option<bool> {
    match PUBLIC.load(Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// How long a new cluster's gateway waits for the API's first reply, which
/// says whether it takes public traffic.
const FIRST_WORD_SECS: u32 = 60;

/// Whether the proxies are published on the servers: as the API last said,
/// else as they are, else (a new cluster) yes.
pub fn wanted_public(heard: Option<bool>, current: Option<bool>) -> bool {
    heard.or(current).unwrap_or(true)
}

/// Whether the cluster takes public traffic now: as the API last said, else
/// as the proxies are published, else yes.
pub async fn public_now(client: &Client) -> bool {
    let current = envoy_proxies(client)
        .get_opt("pyo")
        .await
        .ok()
        .flatten()
        .map(|p| system::envoy_proxy_public(&p.data["spec"]));
    wanted_public(heard_public(), current)
}

fn envoy_proxies(client: &Client) -> Api<DynamicObject> {
    Api::namespaced_with(
        client.clone(),
        GATEWAY_NS,
        &resource(
            "gateway.envoyproxy.io",
            "v1alpha1",
            "EnvoyProxy",
            "envoyproxies",
        ),
    )
}

/// The proxies are published on the servers or not, as the cluster's
/// public traffic setting says (from each heartbeat's reply; patched only
/// when it differs). Before the gateway is installed it's kept for
/// [`ensure_once`].
pub async fn set_public_traffic(client: &Client, on: bool) {
    PUBLIC.store(if on { 1 } else { 2 }, Ordering::Relaxed);
    let proxies = envoy_proxies(client);
    let Ok(Some(current)) = proxies.get_opt("pyo").await else {
        return;
    };
    if system::envoy_proxy_public(&current.data["spec"]) == on {
        return;
    }
    // Refused by the install it was refused by before: not tried again
    // (each heartbeat) until that changes.
    let stamp = crate::refused::install_stamp(client).await;
    if PUBLIC_REFUSED
        .lock()
        .map(|r| r.as_ref() == Some(&(on, stamp.clone())))
        .unwrap_or(false)
    {
        return;
    }
    match write_envoy_proxy(&proxies, on).await {
        Ok(()) => tracing::info!(on, "public traffic"),
        Err(e) if crate::refused::is_refusal(&e) => {
            tracing::warn!(error = %e, "couldn't change public traffic (run the cluster's connect command)");
            if let Ok(mut r) = PUBLIC_REFUSED.lock() {
                *r = Some((on, stamp));
            }
        }
        Err(e) => tracing::warn!(error = %e, "couldn't change public traffic"),
    }
}

/// The public traffic setting the install refused, and that install's stamp.
static PUBLIC_REFUSED: std::sync::Mutex<Option<(bool, String)>> = std::sync::Mutex::new(None);

/// Said once in the agent's log when the cluster's install refuses the
/// proxies' priority.
pub const PRIORITY_LEFT_OUT: &str = "This cluster needs a refresh. Run the command under Refresh this cluster in the cluster's settings so the proxies keep running on a server short of disk.";

/// Whether the agent last wrote the proxies' settings without their
/// priority because the install refused it.
static LEFT_OUT: AtomicBool = AtomicBool::new(false);

pub fn priority_left_out() -> bool {
    LEFT_OUT.load(Ordering::Relaxed)
}

/// Said once in the agent's log when the cluster's install refuses Pyo
/// Gateway's new version or settings.
pub const GATEWAY_KEPT: &str = "This cluster's install is older than Pyo's, so Pyo Gateway keeps its previous version and settings. Run the command under Refresh this cluster in the cluster's settings to update it.";

/// Whether the agent last wrote the proxies' settings, or a client
/// policy, as the release before did because the install refused this
/// release's, or couldn't write the servers' own addresses (visitors.rs).
/// Sent with each heartbeat (`AgentScope::gateway_kept`).
static PROXY_KEPT: crate::flag::Flag = crate::flag::Flag::new();
static POLICY_KEPT: crate::flag::Flag = crate::flag::Flag::new();

pub fn gateway_kept() -> bool {
    PROXY_KEPT.load(Ordering::Relaxed)
        || POLICY_KEPT.load(Ordering::Relaxed)
        || crate::visitors::refused()
}

/// Write the proxies' settings, published or not. When the cluster's
/// install refuses them (its admission policy is older than this agent's),
/// they're written as that install accepts, so the gateway's other
/// settings still follow and public traffic can still be switched: as the
/// release before wrote them (no network hold, bootstrap and images
/// as the cluster has them now), then also without their
/// pods' priority (0.5.5's). That's said once ([`GATEWAY_KEPT`],
/// [`PRIORITY_LEFT_OUT`]), and [`ensure`] writes them whole once the
/// install changes.
async fn write_envoy_proxy(proxies: &Api<DynamicObject>, public: bool) -> kube::Result<()> {
    let o = system::envoy_proxy(&system::geoip_image_from_env(), public);
    let refused = match proxies.patch("pyo", &pp(), &Patch::Apply(&o)).await {
        Ok(_) => {
            LEFT_OUT.store(false, Ordering::Relaxed);
            PROXY_KEPT.store(false, Ordering::Relaxed);
            return Ok(());
        }
        Err(e) => e,
    };
    if !crate::refused::is_refusal(&refused) {
        return Err(refused);
    }
    let stored = proxies.get_opt("pyo").await.ok().flatten();
    let Some(previous) = stored.and_then(|p| system::envoy_proxy_as_stored(&o, &p.data["spec"])) else {
        return Err(refused);
    };
    let without_priority = system::envoy_proxy_without_priority(&previous);
    let mut last = refused.to_string();
    for (older, left_out) in [(Some(previous), false), (without_priority, true)] {
        let Some(older) = older else { continue };
        match proxies.patch("pyo", &pp(), &Patch::Apply(&older)).await {
            Ok(_) => {
                if !PROXY_KEPT.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %refused, "{GATEWAY_KEPT}");
                }
                if !left_out {
                    LEFT_OUT.store(false, Ordering::Relaxed);
                } else if !LEFT_OUT.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %last, "{PRIORITY_LEFT_OUT}");
                }
                return Ok(());
            }
            Err(e) if crate::refused::is_refusal(&e) => last = e.to_string(),
            Err(e) => return Err(e),
        }
    }
    Err(refused)
}

/// The Tailscale addresses the websites are published on: every server's
/// that runs a proxy (all but build-only ones), from what locate.rs found,
/// else a node address on the tailnet. Sorted, once each.
pub fn tailnet_web_ips(nodes: &[k8s_openapi::api::core::v1::Node]) -> Vec<String> {
    let mut ips: Vec<String> = nodes
        .iter()
        .filter(|n| {
            n.labels()
                .get(pyo_proto::BUILDER_NODE_LABEL)
                .map(String::as_str)
                != Some("true")
        })
        .filter_map(|n| {
            n.annotations()
                .get(pyo_proto::TAILNET_IPV4_ANNOTATION)
                .filter(|ip| crate::locate::tailnet_v4(ip))
                .cloned()
                .or_else(|| {
                    n.status
                        .as_ref()?
                        .addresses
                        .iter()
                        .flatten()
                        .map(|a| a.address.as_str())
                        .find(|a| crate::locate::tailnet_v4(a))
                        .map(str::to_owned)
                })
        })
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

/// What to do about the websites' Service on the Tailscale addresses:
/// None when it's as it should be, Some(None) to remove it, Some(Some(ips))
/// to write it on those addresses. `current`: its addresses and ports now.
pub fn tailnet_web_change(
    on: bool,
    wanted: Vec<String>,
    current: Option<(Vec<String>, Value)>,
) -> Option<Option<Vec<String>>> {
    match (on && !wanted.is_empty(), current) {
        (false, None) => None,
        (false, Some(_)) => Some(None),
        (true, Some((ips, ports))) if ips == wanted && ports == system::tailnet_web_ports() => None,
        (true, _) => Some(Some(wanted)),
    }
}

/// The tailnet websites' Service was refused (said once).
static TAILNET_WEB_REFUSED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Websites on the servers' Tailscale addresses (system.rs), while the
/// cluster's free domains point at its Tailscale IP (from each heartbeat's
/// reply): the Service written or removed when that differs.
pub async fn set_tailnet_web(client: &Client, on: bool) {
    let services: Api<k8s_openapi::api::core::v1::Service> =
        Api::namespaced(client.clone(), GATEWAY_NS);
    let wanted = if on {
        match Api::<k8s_openapi::api::core::v1::Node>::all(client.clone())
            .list(&ListParams::default())
            .await
        {
            Ok(l) => tailnet_web_ips(&l.items),
            Err(e) => {
                tracing::warn!(error = %e, "couldn't list servers for the tailnet websites");
                return;
            }
        }
    } else {
        vec![]
    };
    let current = match services.get_opt(system::TAILNET_WEB_SERVICE).await {
        Ok(s) => s.map(|s| {
            let spec = s.spec.unwrap_or_default();
            let mut ips = spec.external_ips.unwrap_or_default();
            ips.sort();
            let ports = serde_json::to_value(spec.ports.unwrap_or_default()).unwrap_or_default();
            (ips, ports)
        }),
        Err(e) => {
            tracing::warn!(error = %e, "couldn't read the tailnet websites' Service");
            return;
        }
    };
    match tailnet_web_change(on, wanted, current) {
        None => {}
        Some(None) => match services
            .delete(system::TAILNET_WEB_SERVICE, &DeleteParams::default())
            .await
        {
            Ok(_) => tracing::info!("websites off the Tailscale addresses"),
            Err(e) => tracing::warn!(error = %e, "couldn't remove the tailnet websites' Service"),
        },
        Some(Some(ips)) => match services
            .patch(
                system::TAILNET_WEB_SERVICE,
                &pp(),
                &Patch::Apply(system::tailnet_web_service(&ips)),
            )
            .await
        {
            Ok(_) => {
                TAILNET_WEB_REFUSED.store(false, Ordering::Relaxed);
                tracing::info!(?ips, "websites on the Tailscale addresses")
            }
            // Refused (an install from before this Service: its connect
            // command brings it up to date): said once, not every heartbeat.
            Err(kube::Error::Api(e)) if e.code == 403 => {
                if !TAILNET_WEB_REFUSED.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %e, "couldn't publish websites on the Tailscale addresses (run the cluster's connect command)");
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "couldn't publish websites on the Tailscale addresses")
            }
        },
    }
}

/// The public IPs behind the cloud's NAT: every server's that runs a proxy
/// (all but build-only ones) and has one its cloud maps to it (locate.rs),
/// unless it's on a server's own network card too (visitors.rs has those).
/// Sorted, once each.
pub fn public_nat_ips(nodes: &[k8s_openapi::api::core::v1::Node]) -> Vec<String> {
    let mut ips: Vec<String> = nodes
        .iter()
        .filter(|n| {
            n.labels()
                .get(pyo_proto::BUILDER_NODE_LABEL)
                .map(String::as_str)
                != Some("true")
        })
        .filter_map(|n| {
            let a = n.annotations();
            let ip = a.get(pyo_proto::CLOUD_PUBLIC_IPV4_ANNOTATION)?;
            let on_card = nodes.iter().any(|n| {
                [pyo_proto::NIC_PUBLIC_IPV4_ANNOTATION, pyo_proto::OWN_IPV4_ANNOTATION]
                    .iter()
                    .filter_map(|k| n.annotations().get(*k))
                    .any(|v| v.split(',').any(|c| c.trim() == ip))
            });
            (crate::locate::public_v4(ip) && !on_card).then(|| ip.clone())
        })
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

/// The NAT Service was refused (said once).
static PUBLIC_NAT_REFUSED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The gateway's public TCP and UDP ports (its `-ports` Gateways'
/// listeners) as (protocol, port).
pub fn l4_ports(gateways: &[DynamicObject]) -> Vec<(String, i32)> {
    let mut out: Vec<(String, i32)> = gateways
        .iter()
        .filter(|g| g.labels().get(GATEWAY_LABEL).map(String::as_str) == Some(system::L4_GATEWAY))
        .flat_map(|g| {
            g.data["spec"]["listeners"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|l| {
            Some((
                l["protocol"].as_str()?.to_owned(),
                i32::try_from(l["port"].as_i64()?).ok()?,
            ))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

static PUBLIC_PORTS_REFUSED: AtomicBool = AtomicBool::new(false);
/// The public ports Service couldn't be read at the last heartbeat: said
/// once, then again only after a read went through.
static PUBLIC_PORTS_UNREAD: AtomicBool = AtomicBool::new(false);

/// Whether to say that a state holds: only when it starts (`flag` goes on).
/// [`settled`] turns it off again.
pub(crate) fn first_time(flag: &AtomicBool) -> bool {
    !flag.swap(true, Ordering::Relaxed)
}

pub(crate) fn settled(flag: &AtomicBool) {
    flag.store(false, Ordering::Relaxed);
}

/// In tunnel mode with public TCP and UDP ports kept, the proxies' own
/// Service isn't published, so their ports go out through one of their
/// own (system.rs `PUBLIC_PORTS_SERVICE`). Off, or with no such port: none.
/// From each heartbeat's reply.
pub async fn set_public_ports_service(client: &Client, on: bool) {
    let services: Api<k8s_openapi::api::core::v1::Service> =
        Api::namespaced(client.clone(), GATEWAY_NS);
    let ports = if on {
        match api_of(client, "Gateway").list(&ListParams::default()).await {
            Ok(l) => l4_ports(&l.items),
            Err(e) => {
                tracing::warn!(error = %e, "couldn't list the gateway's ports");
                return;
            }
        }
    } else {
        vec![]
    };
    let current = match services.get_opt(system::PUBLIC_PORTS_SERVICE).await {
        Ok(s) => {
            settled(&PUBLIC_PORTS_UNREAD);
            s
        }
        // Every heartbeat asks: an install that refuses the read (one not
        // refreshed yet) is said once, not each time.
        Err(e) => {
            if first_time(&PUBLIC_PORTS_UNREAD) {
                tracing::warn!(error = %e, "couldn't read the public ports Service");
            }
            return;
        }
    };
    match system::public_ports_service(&ports) {
        None if current.is_none() => {}
        None => match services
            .delete(system::PUBLIC_PORTS_SERVICE, &DeleteParams::default())
            .await
        {
            Ok(_) => tracing::info!("no public TCP or UDP ports in tunnel mode"),
            Err(e) => tracing::warn!(error = %e, "couldn't remove the public ports Service"),
        },
        Some(want) => {
            let have = current
                .and_then(|s| s.spec)
                .and_then(|s| s.ports)
                .map(|p| serde_json::to_value(p).unwrap_or_default());
            let same = have.as_ref().is_some_and(|h| {
                let strip = |v: &Value| -> Vec<Value> {
                    v.as_array()
                        .into_iter()
                        .flatten()
                        .map(|p| json!([p["name"], p["port"], p["targetPort"], p["protocol"]]))
                        .collect()
                };
                strip(h) == strip(&want["spec"]["ports"])
            });
            if same {
                return;
            }
            match services
                .patch(system::PUBLIC_PORTS_SERVICE, &pp(), &Patch::Apply(&want))
                .await
            {
                Ok(_) => {
                    PUBLIC_PORTS_REFUSED.store(false, Ordering::Relaxed);
                    tracing::info!(?ports, "public TCP and UDP ports published in tunnel mode");
                }
                Err(e) if crate::refused::is_refusal(&e) => {
                    if !PUBLIC_PORTS_REFUSED.swap(true, Ordering::Relaxed) {
                        tracing::warn!(error = %e, "couldn't publish the public ports in tunnel mode (run the cluster's connect command)");
                    }
                }
                Err(e) => tracing::warn!(error = %e, "couldn't write the public ports Service"),
            }
        }
    }
}

/// The cluster's own requests to the public IPs behind the cloud's NAT go
/// to the proxies (system.rs `PUBLIC_NAT_SERVICE`), while it takes public
/// traffic (from each heartbeat's reply): the Service written or removed
/// when that differs.
pub async fn set_public_nat(client: &Client, on: bool) {
    let services: Api<k8s_openapi::api::core::v1::Service> =
        Api::namespaced(client.clone(), GATEWAY_NS);
    let wanted = if on {
        match Api::<k8s_openapi::api::core::v1::Node>::all(client.clone())
            .list(&ListParams::default())
            .await
        {
            Ok(l) => public_nat_ips(&l.items),
            Err(e) => {
                tracing::warn!(error = %e, "couldn't list servers for the public IPs behind NAT");
                return;
            }
        }
    } else {
        vec![]
    };
    let current = match services.get_opt(system::PUBLIC_NAT_SERVICE).await {
        Ok(s) => s.map(|s| {
            let spec = s.spec.unwrap_or_default();
            let mut ips = spec.external_ips.unwrap_or_default();
            ips.sort();
            let ports = serde_json::to_value(spec.ports.unwrap_or_default()).unwrap_or_default();
            (ips, ports)
        }),
        Err(e) => {
            tracing::warn!(error = %e, "couldn't read the public NAT Service");
            return;
        }
    };
    // The same rule as the tailnet websites' Service: on, with addresses.
    match tailnet_web_change(on, wanted, current) {
        None => {}
        Some(None) => match services
            .delete(system::PUBLIC_NAT_SERVICE, &DeleteParams::default())
            .await
        {
            Ok(_) => tracing::info!("no public IPs behind NAT"),
            Err(e) => tracing::warn!(error = %e, "couldn't remove the public NAT Service"),
        },
        Some(Some(ips)) => match services
            .patch(
                system::PUBLIC_NAT_SERVICE,
                &pp(),
                &Patch::Apply(system::public_nat_service(&ips)),
            )
            .await
        {
            Ok(_) => {
                PUBLIC_NAT_REFUSED.store(false, Ordering::Relaxed);
                tracing::info!(
                    ?ips,
                    "public IPs behind NAT reach the proxies from within the cluster"
                )
            }
            Err(kube::Error::Api(e)) if e.code == 403 => {
                if !PUBLIC_NAT_REFUSED.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %e, "couldn't write the public NAT Service (run the cluster's connect command)");
                }
            }
            Err(e) => tracing::warn!(error = %e, "couldn't write the public NAT Service"),
        },
    }
}

async fn ensure_once(client: &Client) -> anyhow::Result<()> {
    let proxies = envoy_proxies(client);
    let current = proxies
        .get_opt("pyo")
        .await?
        .map(|p| system::envoy_proxy_public(&p.data["spec"]));
    // A new cluster: what the API says first. It may take no public
    // traffic (ports 80 and 443 in use where it was connected, install.rs),
    // and publishing the proxies for a moment would put pods on those ports.
    if current.is_none() && heard_public().is_none() {
        for _ in 0..FIRST_WORD_SECS {
            if heard_public().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }
    let public = wanted_public(heard_public(), current);
    write_envoy_proxy(&proxies, public).await?;
    let classes = Api::<DynamicObject>::all_with(
        client.clone(),
        &resource(
            "gateway.networking.k8s.io",
            "v1",
            "GatewayClass",
            "gatewayclasses",
        ),
    );
    classes
        .patch("pyo", &pp(), &Patch::Apply(system::gateway_class()))
        .await?;
    api_of(client, "Gateway")
        .patch(HTTP_GATEWAY, &pp(), &Patch::Apply(system::http_gateway()))
        .await?;
    // Where the routes' WAF policies send (whether or not the WAF is on).
    api_of(client, "Backend")
        .patch(
            system::WAF_NAME,
            &pp(),
            &Patch::Apply(system::waf_backend()),
        )
        .await?;
    // The anchor routes' 404, then the shared :80's anchor (an install
    // older than this agent refuses them: the anchors then wait, and
    // nothing else does).
    if let Err(e) = write_anchors(client).await {
        if !crate::refused::is_refusal(&e) {
            return Err(e.into());
        }
        if first_time(&FILTER_REFUSED) {
            tracing::warn!(error = %e, "the cluster's install refuses the anchor routes or their filter (run the cluster's connect command)");
        }
    } else {
        settled(&FILTER_REFUSED);
    }
    // Origin pull, PROXY protocol, HTTP/3 and the TLS minimum stay as set;
    // visitors are placed by their connection (an older install's
    // X-Forwarded-For goes).
    write_web(client, web_settings(client).await?).await
}

/// The anchor routes' 404 filter, and the shared :80 listener's anchor
/// (system.rs `http_anchor_objects`): its country rule keeps the geoip
/// filter on the :80 chain, so no service's first or last country rule
/// drops every plain HTTP connection there. The anchor goes only once
/// its filter is there.
async fn write_anchors(client: &Client) -> kube::Result<()> {
    api_of(client, "HTTPRouteFilter")
        .patch(system::NOT_FOUND_FILTER, &pp(), &Patch::Apply(system::not_found_filter()))
        .await?;
    for o in system::http_anchor_objects() {
        let kind = o["kind"].as_str().unwrap_or_default();
        api_of(client, kind)
            .patch(system::HTTP_ANCHOR, &pp(), &Patch::Apply(&o))
            .await?;
    }
    Ok(())
}

/// The anchor routes' filter or the shared :80's anchor was refused (said
/// once, and tried again once the install changes, [`ensure`]).
static FILTER_REFUSED: AtomicBool = AtomicBool::new(false);

/// The websites' settings as they are.
pub async fn web_settings(client: &Client) -> anyhow::Result<system::WebSettings> {
    let https = api_of(client, "ClientTrafficPolicy")
        .get_opt("pyo-https")
        .await?;
    let spec = https
        .as_ref()
        .map(|p| p.data["spec"].clone())
        .unwrap_or_default();
    Ok(web_settings_of(&spec))
}

/// The websites' settings in `pyo-https`'s spec.
pub fn web_settings_of(spec: &Value) -> system::WebSettings {
    system::WebSettings {
        origin_pull: spec["tls"]["clientValidation"].is_object(),
        proxy_protocol: spec["proxyProtocol"].is_object(),
        http3: spec["http3"].is_object(),
        tls13: spec["tls"]["minVersion"] == "1.3",
    }
}

async fn write_web(client: &Client, w: system::WebSettings) -> anyhow::Result<()> {
    let policies = api_of(client, "ClientTrafficPolicy");
    write_client_policy(
        &policies,
        "pyo-http",
        &system::client_policy(
            false,
            system::WebSettings {
                origin_pull: false,
                ..w
            },
        ),
    )
    .await?;
    write_client_policy(&policies, "pyo-https", &system::client_policy(true, w)).await?;
    // Services behind a CDN: their HTTPS policies follow.
    let cdn = policies
        .list(&ListParams::default().labels(system::CDN_LABEL))
        .await?;
    for p in cdn.items {
        let name = p.name_any();
        // The tunnel's: read again and written while the tunnel's watch
        // waits, so a connector it added since the list stays.
        if p.labels().get(system::CDN_LABEL).map(String::as_str) == Some(system::TUNNEL_CDN) {
            rewrite_tunnel_settings(client, &name, w).await?;
            continue;
        }
        let mut o = json!({
            "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy",
            "metadata": { "name": name, "namespace": GATEWAY_NS, "labels": p.labels() },
            "spec": p.data["spec"].clone(),
        });
        rewrite_cdn_policy(&mut o, w);
        write_client_policy(&policies, &name, &o).await?;
    }
    // The tailnet listeners' TLS minimum, while they're there (tailnet.rs
    // writes them with the same).
    if policies.get_opt(system::TAILNET_GATEWAY).await?.is_some() {
        let o = json!({
            "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy",
            "metadata": { "name": system::TAILNET_GATEWAY, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": "pyo" } },
            "spec": system::tailnet_client_policy_for(w.tls13),
        });
        write_client_policy(&policies, system::TAILNET_GATEWAY, &o).await?;
    }
    Ok(())
}

/// Said once in the agent's log when the cluster's install refuses the
/// client policies that remove client-sent visitor headers.
pub const HEADERS_KEPT: &str = "This cluster's install is older than Pyo's. Run the connect command in the cluster's settings so client-sent visitor headers are removed.";

/// Whether the agent last wrote a client policy without its `headers`
/// because the install refused them. Sent with each heartbeat
/// (`AgentScope::headers_kept`).
static KEPT: crate::flag::Flag = crate::flag::Flag::new();

pub fn headers_kept() -> bool {
    KEPT.load(Ordering::Relaxed)
}

/// A client policy without its `headers`: the shape an install whose
/// admission policy is older than this agent's accepts (it lists the
/// policies as they were before they removed visitor headers).
pub fn without_headers(o: &Value) -> Option<Value> {
    o["spec"].get("headers")?;
    let mut older = o.clone();
    older["spec"].as_object_mut()?.remove("headers");
    Some(older)
}

/// A client policy that removes visitor headers but not Envoy Gateway's
/// own (`x-eg-internal-*`, system.rs `INTERNAL_HEADER_PREFIX`): the shape
/// an install from before that accepts.
pub fn without_internal(o: &Value) -> Option<Value> {
    o["spec"]["headers"]["earlyRequestHeaders"].get("removeOnMatch")?;
    let mut older = o.clone();
    older["spec"]["headers"]["earlyRequestHeaders"]
        .as_object_mut()?
        .remove("removeOnMatch");
    Some(older)
}

/// A client policy as the release before wrote it: without the key
/// exchange groups, HTTP/2 limits, path handling and underscore rule
/// (system.rs `client_policy_before_hardening`).
pub fn before_hardening(o: &Value) -> Option<Value> {
    let mut older = o.clone();
    older["spec"] = system::client_policy_before_hardening(&o["spec"])?;
    Some(older)
}

/// Write a ClientTrafficPolicy. When the cluster's install refuses it
/// (its admission policy is older than this agent's, until the cluster is
/// refreshed), it's written as that install accepts: as the release
/// before wrote it ([`before_hardening`]), and from that, for an older
/// install still, without removing Envoy Gateway's own headers, else
/// without its `headers` at all. So routes, certificates and the rest
/// still go on, and nothing changes on a cluster not refreshed. That's
/// said once ([`GATEWAY_KEPT`], [`HEADERS_KEPT`]) and reported until such
/// a write goes through.
pub(crate) async fn write_client_policy(api: &Api<DynamicObject>, name: &str, o: &Value) -> kube::Result<()> {
    let first = match api.patch(name, &pp(), &Patch::Apply(o)).await {
        Ok(_) => {
            if o["spec"].get("headers").is_some() {
                KEPT.store(false, Ordering::Relaxed);
            }
            if before_hardening(o).is_some() {
                POLICY_KEPT.store(false, Ordering::Relaxed);
            }
            return Ok(());
        }
        Err(e) => e,
    };
    let previous = before_hardening(o);
    let base = previous.as_ref().unwrap_or(o);
    let older = [
        previous.clone().map(|p| (p, false)),
        without_internal(base).map(|p| (p, true)),
        without_headers(base).map(|p| (p, true)),
    ];
    let mut refused = first.to_string();
    let mut last = first;
    for (older, without_some_headers) in older.into_iter().flatten() {
        if !crate::refused::is_refusal(&last) {
            break;
        }
        match api.patch(name, &pp(), &Patch::Apply(&older)).await {
            Ok(_) => {
                if previous.is_some() && !POLICY_KEPT.swap(true, Ordering::Relaxed) {
                    tracing::warn!(policy = name, error = %refused, "{GATEWAY_KEPT}");
                }
                if !without_some_headers {
                    KEPT.store(false, Ordering::Relaxed);
                } else if !KEPT.swap(true, Ordering::Relaxed) {
                    tracing::warn!(policy = name, error = %refused, "{HEADERS_KEPT}");
                }
                return Ok(());
            }
            Err(e) => {
                refused = e.to_string();
                last = e;
            }
        }
    }
    Err(last)
}

/// A service's CDN client policy with these websites' settings, its CDN,
/// listeners and trusted ranges as they are.
/// A client policy's trusted ranges, changed by `f`.
fn set_trusted(o: &mut Value, f: impl FnOnce(Vec<String>) -> Vec<String>) {
    let have: Vec<String> = o["spec"]["clientIPDetection"]["xForwardedFor"]["trustedCIDRs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_str().map(str::to_owned))
        .collect();
    o["spec"]["clientIPDetection"]["xForwardedFor"]["trustedCIDRs"] = json!(f(have));
}

/// A tunnel policy's trusted ranges with the connectors' pods now `pods`
/// instead of `old`: the rest (a CDN's ranges while a domain switches)
/// stays. Never empty.
pub fn with_pods(have: Vec<String>, old: &[String], pods: &[String]) -> Vec<String> {
    let nothing = pyo_proto::firewall::trusted_or_nothing(vec![]);
    let mut out: Vec<String> = have
        .into_iter()
        .filter(|c| !old.contains(c) && !nothing.contains(c))
        .chain(pods.iter().cloned())
        .collect();
    out.truncate(system::MAX_TRUSTED_CIDRS);
    pyo_proto::firewall::trusted_or_nothing(out)
}

/// Every service's tunnel policy, as the cluster has it (its status too).
pub async fn tunnel_policies(client: &Client) -> kube::Result<Vec<DynamicObject>> {
    Ok(api_of(client, "ClientTrafficPolicy")
        .list(&ListParams::default().labels(&format!("{}={}", system::CDN_LABEL, system::TUNNEL_CDN)))
        .await?
        .items)
}

/// A service's tunnel policy, written as `o` has it (its CDN's ranges
/// while a domain switches) plus every connector's address right then
/// (tunnel.rs `connectors_now`), while the tunnel's watch waits. Never
/// with the addresses as they were a moment before: a connector the
/// watch just added may already be serving.
async fn write_tunnel_policy(client: &Client, name: &str, mut o: Value) -> kube::Result<()> {
    let written = {
        let _watch_waits = crate::tunnel::writing().await;
        let pods = crate::tunnel::connectors_now(client).await?;
        set_trusted(&mut o, |have| with_pods(have, &[], &pods));
        write_client_policy(&api_of(client, "ClientTrafficPolicy"), name, &o).await
    };
    crate::tunnel::look_again();
    written
}

/// A tunnel policy with these websites' settings: read and written while
/// the tunnel's watch waits, its trusted addresses kept, every
/// connector's added. Gone already: nothing to do.
async fn rewrite_tunnel_settings(client: &Client, name: &str, w: system::WebSettings) -> kube::Result<()> {
    let policies = api_of(client, "ClientTrafficPolicy");
    let written = {
        let _watch_waits = crate::tunnel::writing().await;
        let Some(p) = policies.get_opt(name).await? else {
            return Ok(());
        };
        let pods = crate::tunnel::connectors_now(client).await?;
        let mut o = json!({
            "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy",
            "metadata": { "name": name, "namespace": GATEWAY_NS, "labels": p.labels() },
            "spec": p.data["spec"].clone(),
        });
        rewrite_cdn_policy(&mut o, w);
        set_trusted(&mut o, |have| with_pods(have, &[], &pods));
        write_client_policy(&policies, name, &o).await
    };
    crate::tunnel::look_again();
    written
}

/// Every listener a tunnel route is on, as (Gateway, section): each must
/// have a tunnel policy, or it trusts no connector.
pub async fn tunnel_listeners(client: &Client) -> kube::Result<Vec<(String, String)>> {
    let routes = api_of(client, "HTTPRoute").list(&ListParams::default()).await?.items;
    Ok(tunnel_listeners_of(&routes))
}

/// The listeners of these routes that are tunnel routes (their rules set
/// X-Forwarded-For to the visitor, `system::tunnel_rule`). A route on a
/// whole Gateway is on its hostnames' listeners (`h-<hash>`).
pub fn tunnel_listeners_of(routes: &[DynamicObject]) -> Vec<(String, String)> {
    let header = system::forwarded_for_visitor();
    let mut out = vec![];
    for r in routes {
        let tunneled = r.data["spec"]["rules"].as_array().into_iter().flatten().any(|rule| {
            rule["filters"].as_array().into_iter().flatten().any(|f| {
                f["type"] == "RequestHeaderModifier"
                    && f["requestHeaderModifier"]["set"]
                        .as_array()
                        .is_some_and(|set| set.contains(&header))
            })
        });
        if !tunneled {
            continue;
        }
        let hosts: Vec<&str> = r.data["spec"]["hostnames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for parent in r.data["spec"]["parentRefs"].as_array().into_iter().flatten() {
            let Some(gw) = parent["name"].as_str() else {
                continue;
            };
            match parent["sectionName"].as_str() {
                Some(s) => out.push((gw.to_owned(), s.to_owned())),
                None => out.extend(hosts.iter().map(|h| (gw.to_owned(), format!("h-{}", host_hash(h))))),
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Whether a client policy is for this listener.
pub fn policy_covers(p: &DynamicObject, gateway: &str, section: &str) -> bool {
    p.data["spec"]["targetRefs"].as_array().into_iter().flatten().any(|t| {
        t["kind"] == "Gateway" && t["name"] == gateway && t["sectionName"] == section
    })
}

/// The connectors' pods moved (`old` → `pods`): every tunnel policy
/// trusts the new ones. Each is written in this release's form (its
/// listeners and trusted ranges kept, the websites' settings as they
/// are): one an older agent wrote is refused as it is by this release's
/// admission policy, and the update from 0.51.0 left a new connector
/// untrusted that way. Refused by an older install: said, and kept.
pub async fn set_tunnel_pods(client: &Client, old: &[String], pods: &[String]) -> anyhow::Result<()> {
    let policies = api_of(client, "ClientTrafficPolicy");
    let found = tunnel_policies(client).await?;
    let w = web_settings(client).await?;
    for p in found {
        let name = p.name_any();
        let mut o = json!({
            "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy",
            "metadata": { "name": name, "namespace": GATEWAY_NS, "labels": p.labels() },
            "spec": p.data["spec"].clone(),
        });
        rewrite_cdn_policy(&mut o, w);
        set_trusted(&mut o, |have| with_pods(have, old, pods));
        if let Err(e) = write_client_policy(&policies, &name, &o).await {
            if crate::refused::is_refusal(&e) {
                crate::tunnel::refused_now(&e);
                continue;
            }
            return Err(e.into());
        }
    }
    Ok(())
}

fn rewrite_cdn_policy(o: &mut Value, mut w: system::WebSettings) {
    let cdn = o["metadata"]["labels"][system::CDN_LABEL]
        .as_str()
        .unwrap_or("")
        .to_owned();
    // cloudflared has no origin pull certificate: the tunnel's listeners
    // never ask for one (only its connectors reach them anyway).
    if cdn == system::TUNNEL_CDN {
        w.origin_pull = false;
    }
    let spec = &o["spec"];
    let gateway = spec["targetRefs"][0]["name"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let sections: Vec<String> = spec["targetRefs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["sectionName"].as_str().map(str::to_owned))
        .collect();
    let trusted: Vec<String> = spec["clientIPDetection"]["xForwardedFor"]["trustedCIDRs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_str().map(str::to_owned))
        .collect();
    o["spec"] = system::cdn_client_policy_spec(&cdn, &gateway, &sections, w, &trusted);
}

/// Read the visitor's address from a PROXY protocol header on ports 80 and
/// 443 (optional: plain connections still work), or stop.
pub async fn set_web_proxy_protocol(client: &Client, on: bool) -> anyhow::Result<String> {
    if !installed(client).await {
        anyhow::bail!("The gateway isn't installed on this cluster yet. Try again in a minute.");
    }
    let w = web_settings(client).await?;
    write_web(
        client,
        system::WebSettings {
            proxy_protocol: on,
            ..w
        },
    )
    .await?;
    Ok(if on {
        "Websites now accept PROXY protocol from a load balancer in front".into()
    } else {
        "Websites no longer read PROXY protocol".into()
    })
}

/// The Gateway section's listener settings: HTTP/3 next to HTTPS, and TLS
/// 1.3 only. Unset ones stay. HTTP/3 needs UDP port 443 free of every
/// other Service on the servers.
pub async fn set_web_settings(
    client: &Client,
    http3: Option<bool>,
    tls13: Option<bool>,
) -> anyhow::Result<String> {
    if !installed(client).await {
        anyhow::bail!("The gateway isn't installed on this cluster yet. Try again in a minute.");
    }
    let w = web_settings(client).await?;
    let want = system::WebSettings {
        http3: http3.unwrap_or(w.http3),
        tls13: tls13.unwrap_or(w.tls13),
        ..w
    };
    if want.http3 && !w.http3 {
        port_free(client, "UDP", 443)
            .await
            .map_err(|why| anyhow::anyhow!("HTTP/3 needs UDP port 443: {why}"))?;
    }
    write_web(client, want).await?;
    Ok(web_settings_said(w, want))
}

/// What a change of the listener settings did, in a line.
pub fn web_settings_said(was: system::WebSettings, now: system::WebSettings) -> String {
    let mut said = vec![];
    if was.http3 != now.http3 {
        said.push(if now.http3 { "HTTP/3 is on" } else { "HTTP/3 is off" });
    }
    if was.tls13 != now.tls13 {
        said.push(if now.tls13 { "HTTPS takes TLS 1.3 only" } else { "HTTPS takes TLS 1.2 and 1.3" });
    }
    if said.is_empty() {
        "The websites' settings were already so".into()
    } else {
        said.join(". ")
    }
}

/// Require a client certificate from these CAs on this cluster's HTTPS, or
/// stop requiring one when there are none. The CAs go in first and leave
/// last, so the policy never points at nothing.
pub async fn set_origin_pull(client: &Client, ca_pem: &str) -> anyhow::Result<String> {
    if !installed(client).await {
        anyhow::bail!("The gateway isn't installed on this cluster yet. Try again in a minute.");
    }
    let maps: Api<k8s_openapi::api::core::v1::ConfigMap> =
        Api::namespaced(client.clone(), GATEWAY_NS);
    let policies = api_of(client, "ClientTrafficPolicy");
    let w = web_settings(client).await?;
    if ca_pem.is_empty() {
        write_client_policy(
            &policies,
            "pyo-https",
            &system::client_policy(
                true,
                system::WebSettings {
                    origin_pull: false,
                    ..w
                },
            ),
        )
        .await?;
        match maps
            .delete(system::ORIGIN_PULL_SECRET, &DeleteParams::default())
            .await
        {
            Err(kube::Error::Api(e)) if e.code != 404 => return Err(kube::Error::Api(e).into()),
            Err(e) if !matches!(e, kube::Error::Api(_)) => return Err(e.into()),
            _ => {}
        }
        return Ok("HTTPS no longer requires a client certificate".into());
    }
    let map = json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": { "name": system::ORIGIN_PULL_SECRET, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": MANAGER } },
        "data": { "ca.crt": ca_pem },
    });
    maps.patch(system::ORIGIN_PULL_SECRET, &pp(), &Patch::Apply(&map))
        .await?;
    write_client_policy(
        &policies,
        "pyo-https",
        &system::client_policy(
            true,
            system::WebSettings {
                origin_pull: true,
                ..w
            },
        ),
    )
    .await?;
    Ok("HTTPS now requires your CDN's client certificate".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo_proto::{PortSpec, ServiceRef};

    /// Websites on the Tailscale addresses: every server's that runs a
    /// proxy (not build-only ones), what locate.rs found first, else a node
    /// address on the tailnet; written only when it differs, removed when
    /// the free domains don't point there (or no server has one).
    #[test]
    fn tailnet_websites_follow_the_servers_and_the_mode() {
        let node = |name: &str, labels: Value, annotations: Value, addresses: Value| {
            serde_json::from_value::<k8s_openapi::api::core::v1::Node>(json!({
                "metadata": { "name": name, "labels": labels, "annotations": annotations },
                "status": { "addresses": addresses },
            }))
            .unwrap()
        };
        let nodes = [
            node(
                "a",
                json!({}),
                json!({ "pyo/tailnet-ipv4": "100.64.0.2" }),
                json!([{ "type": "InternalIP", "address": "10.3.8.13" }]),
            ),
            // Joined over Tailscale, not located yet.
            node(
                "b",
                json!({}),
                json!({}),
                json!([{ "type": "InternalIP", "address": "100.64.0.7" }]),
            ),
            // Build-only: no proxy there.
            node(
                "c",
                json!({ "pyo/builder": "true" }),
                json!({ "pyo/tailnet-ipv4": "100.64.0.8" }),
                json!([]),
            ),
            // Not on a tailnet; an annotation that isn't a tailnet address.
            node(
                "d",
                json!({}),
                json!({ "pyo/tailnet-ipv4": "" }),
                json!([{ "type": "InternalIP", "address": "192.168.1.4" }]),
            ),
            node(
                "e",
                json!({}),
                json!({ "pyo/tailnet-ipv4": "8.8.8.8" }),
                json!([]),
            ),
            node(
                "f",
                json!({}),
                json!({ "pyo/tailnet-ipv4": "100.64.0.2" }),
                json!([]),
            ),
        ];
        let ips = tailnet_web_ips(&nodes);
        assert_eq!(ips, ["100.64.0.2", "100.64.0.7"]);
        let current = |ips: &[&str]| {
            Some((
                ips.iter().map(|s| s.to_string()).collect(),
                system::tailnet_web_ports(),
            ))
        };
        // Tailscale: written, then left alone.
        assert_eq!(
            tailnet_web_change(true, ips.clone(), None),
            Some(Some(ips.clone()))
        );
        assert_eq!(
            tailnet_web_change(true, ips.clone(), current(&["100.64.0.2", "100.64.0.7"])),
            None
        );
        // A server more, or its ports changed by hand: written again.
        assert_eq!(
            tailnet_web_change(true, ips.clone(), current(&["100.64.0.2"])),
            Some(Some(ips.clone()))
        );
        assert_eq!(
            tailnet_web_change(
                true,
                ips.clone(),
                Some((ips.clone(), json!([{ "port": 80 }])))
            ),
            Some(Some(ips.clone()))
        );
        // Public IP, or no Tailscale address at all: removed (if there).
        assert_eq!(
            tailnet_web_change(false, vec![], current(&["100.64.0.2"])),
            Some(None)
        );
        assert_eq!(
            tailnet_web_change(true, vec![], current(&["100.64.0.2"])),
            Some(None)
        );
        assert_eq!(tailnet_web_change(false, vec![], None), None);
        assert_eq!(tailnet_web_change(true, vec![], None), None);
    }

    /// The public IPs behind the cloud's NAT: those the cloud maps to the
    /// servers that run a proxy, not ones on their own cards, nor anything
    /// that isn't a public IPv4 address.
    #[test]
    fn public_ips_behind_nat() {
        let node = |name: &str, labels: Value, annotations: Value| {
            serde_json::from_value::<k8s_openapi::api::core::v1::Node>(json!({
                "metadata": { "name": name, "labels": labels, "annotations": annotations },
            }))
            .unwrap()
        };
        let nodes = [
            node(
                "a",
                json!({}),
                json!({ "pyo/cloud-public-ipv4": "43.156.1.2", "pyo/nic-public-ipv4": "" }),
            ),
            node(
                "b",
                json!({}),
                json!({ "pyo/cloud-public-ipv4": "3.120.1.2" }),
            ),
            // On its card: the internet and the cluster reach it directly.
            node(
                "c",
                json!({}),
                json!({ "pyo/cloud-public-ipv4": "203.0.113.7", "pyo/nic-public-ipv4": "203.0.113.7" }),
            ),
            // Build-only: no proxy there.
            node(
                "d",
                json!({ "pyo/builder": "true" }),
                json!({ "pyo/cloud-public-ipv4": "34.72.1.2" }),
            ),
            // None, or not a public address.
            node("e", json!({}), json!({ "pyo/cloud-public-ipv4": "" })),
            node(
                "f",
                json!({}),
                json!({ "pyo/cloud-public-ipv4": "10.3.8.13" }),
            ),
            node("g", json!({}), json!({})),
            node(
                "h",
                json!({}),
                json!({ "pyo/cloud-public-ipv4": "43.156.1.2" }),
            ),
        ];
        assert_eq!(public_nat_ips(&nodes), ["3.120.1.2", "43.156.1.2"]);
        // One that's on any server's own card now has the other Service
        // (visitors.rs): never both.
        let mut moved = nodes.to_vec();
        moved.push(node("i", json!({}), json!({ "pyo/own-ipv4": "10.0.0.2,3.120.1.2" })));
        assert_eq!(public_nat_ips(&moved), ["43.156.1.2"]);
        let svc = system::public_nat_service(&public_nat_ips(&nodes));
        assert_eq!(svc["spec"]["ports"], system::tailnet_web_ports());
        assert_eq!(svc["spec"]["externalTrafficPolicy"], "Local");
        assert_eq!(
            svc["spec"]["externalIPs"],
            json!(["3.120.1.2", "43.156.1.2"])
        );
    }

    #[test]
    fn a_failed_chart_points_at_its_log() {
        assert_eq!(chart_failed(false, 2), None);
        let e = chart_failed(false, 3).unwrap();
        assert_eq!(
            e,
            "Gateway failed to install. See `sudo k3s kubectl -n kube-system logs job/helm-install-envoy-gateway`."
        );
        assert_eq!(chart_failed(true, 0), Some(e));
    }

    #[test]
    fn an_installed_chart_without_its_apis_says_which() {
        assert_eq!(missing_apis(true, true), None);
        assert!(
            missing_apis(false, true)
                .unwrap()
                .contains("no Gateway API")
        );
        assert!(
            missing_apis(true, false)
                .unwrap()
                .contains("Envoy Gateway's CRDs")
        );
    }

    fn spec(domains: Vec<DomainSpec>) -> DeploySpec {
        let mut s: DeploySpec = serde_json::from_value(json!({
            "deploymentId": "dpl_1", "service": { "serviceId": "svc_web", "name": "web", "namespace": "shop", "workloadKind": "Deployment" },
            "projectId": "prj_1", "image": "nginx", "replicas": 1, "env": [], "ports": [], "domains": [],
            "resources": { "cpuRequest": 100, "cpuLimit": 500, "memoryRequest": 128, "memoryLimit": 256 },
            "healthCheck": { "type": "none", "path": "", "port": 0, "command": "", "initialDelaySeconds": 1, "periodSeconds": 1 },
            "volumes": [], "timeoutSeconds": 60,
        }))
        .unwrap();
        s.service = ServiceRef {
            service_id: "svc_web".into(),
            name: "web".into(),
            namespace: "shop".into(),
            workload_kind: "Deployment".into(),
        };
        s.ports = vec![
            PortSpec {
                name: "http".into(),
                container_port: 8080,
                protocol: "HTTP".into(),
                exposure: "http".into(),
                public_port: None,
                proxy: None,
            },
            PortSpec {
                name: "admin".into(),
                container_port: 9000,
                protocol: "HTTP".into(),
                exposure: "http".into(),
                public_port: None,
                proxy: None,
            },
        ];
        s.domains = domains;
        s
    }

    /// A tailnet name is only on the tailnet Gateway: never a public
    /// listener or the shared :80 (a public request with that Host or SNI
    /// finds no route), and no firewall SecurityPolicy replaces the tailnet
    /// Gateway's (which admits only the tailnet); rate limits still apply.
    #[test]
    fn tailnet_names_stay_on_the_tailnet_gateway() {
        let mut s = spec(vec![
            domain("blog.tail1234.ts.net", "http", "", false),
            domain("Docs.Tail1234.TS.NET", "http", "letsencrypt", true),
            domain("shop.example.com", "http", "letsencrypt", true),
        ]);
        s.firewall = Some(Firewall {
            rules: vec![
                pyo_proto::firewall::FirewallRule {
                    id: "fwr_1".into(),
                    action: "rateLimit".into(),
                    operator: "in".into(),
                    sources: vec![],
                    limit: Some(pyo_proto::firewall::RateLimit {
                        requests: 60,
                        per: "minute".into(),
                    }),
                },
                pyo_proto::firewall::FirewallRule {
                    id: "fwr_2".into(),
                    action: "block".into(),
                    operator: "in".into(),
                    sources: vec!["203.0.113.0/24".into()],
                    limit: None,
                },
            ],
            ..Default::default()
        });
        let r = route_objects(&s);
        let tn = find(&r, "HTTPRoute", "tn--shop-web-http");
        assert_eq!(
            tn["spec"]["parentRefs"],
            json!([{ "name": system::TAILNET_GATEWAY, "sectionName": system::TAILNET_HTTPS_SECTION }])
        );
        assert_eq!(
            tn["spec"]["hostnames"],
            json!(["blog.tail1234.ts.net", "Docs.Tail1234.TS.NET"])
        );
        for o in &r.objects {
            let hosts = o["spec"]["hostnames"].to_string() + &o["spec"]["listeners"].to_string();
            if o["metadata"]["name"] != "tn--shop-web-http" {
                assert!(!hosts.to_ascii_lowercase().contains(".ts.net"), "{o}");
            }
        }
        assert!(
            !r.objects
                .iter()
                .any(|o| o["kind"] == "Certificate" && o.to_string().contains("ts.net"))
        );
        assert!(
            !r.objects
                .iter()
                .any(|o| o["kind"] == "SecurityPolicy"
                    && o["metadata"]["name"] == "tn--shop-web-http")
        );
        assert!(r.objects.iter().any(
            |o| o["kind"] == "SecurityPolicy" && o["metadata"]["name"] == "shop-web-https-http"
        ));
        assert!(
            r.objects.iter().any(|o| o["kind"] == "BackendTrafficPolicy"
                && o["metadata"]["name"] == "tn--shop-web-http")
        );
        // Without a firewall: the idle rate limit, so a first one changes
        // only the route; no message (no access rules there).
        s.firewall = None;
        let r = route_objects(&s);
        let btp = &find(&r, "BackendTrafficPolicy", "tn--shop-web-http")["spec"];
        assert_eq!(btp["rateLimit"], pyo_proto::firewall::idle_rate_limit());
        assert!(btp.get("responseOverride").is_none());
        assert!(
            !r.objects
                .iter()
                .any(|o| o["kind"] == "SecurityPolicy"
                    && o["metadata"]["name"] == "tn--shop-web-http")
        );
    }

    fn domain(host: &str, port: &str, tls: &str, redirect: bool) -> DomainSpec {
        DomainSpec {
            hostname: host.into(),
            port_name: port.into(),
            tls: tls.into(),
            certificate_id: if tls == "custom" {
                "crt_1".into()
            } else {
                String::new()
            },
            redirect_https: redirect,
            tunnel: String::new(),
            ..Default::default()
        }
    }

    /// Redirects: a `www` domain that only redirects gets its listener,
    /// its certificate and one route of redirects, on HTTPS and :80, and
    /// no firewall, rate limit or WAF. A path redirect on a domain that
    /// routes to a port joins it there, its own route beside the port's.
    #[test]
    fn redirects_get_a_route_of_their_own() {
        use pyo_proto::rules::Redirect;
        let www = DomainSpec {
            redirects: vec![Redirect { to_host: "example.com".into(), ..Default::default() }],
            ..domain("www.example.com", "", "letsencrypt", true)
        };
        let apex = DomainSpec {
            redirects: vec![Redirect { path: "/old".into(), to_path: "/new".into(), status: 302, ..Default::default() }],
            ..domain("example.com", "http", "letsencrypt", true)
        };
        let mut s = spec(vec![www, apex]);
        s.firewall = Some(Firewall {
            rules: vec![pyo_proto::firewall::FirewallRule {
                id: "fwr_1".into(),
                action: "block".into(),
                operator: "in".into(),
                sources: vec!["203.0.113.0/24".into()],
                limit: None,
            }],
            ..Default::default()
        });
        s.waf = Some(pyo_proto::Waf { settings: pyo_proto::WafSettings { mode: "block".into(), level: 1, ..Default::default() }, ..Default::default() });
        let r = route_objects(&s);
        // Both have a listener and a certificate.
        let gw = find(&r, "Gateway", "shop-web");
        assert_eq!(gw["spec"]["listeners"].as_array().unwrap().len(), 2);
        assert!(r.objects.iter().any(|o| o["kind"] == "Certificate" && o["spec"]["dnsNames"] == json!(["www.example.com"])));
        let moved = find(&r, "HTTPRoute", &moved_route_name("shop-web", "www.example.com"));
        assert_eq!(
            moved["spec"]["parentRefs"],
            json!([
                { "name": "shop-web", "sectionName": format!("h-{}", host_hash("www.example.com")) },
                { "name": HTTP_GATEWAY, "sectionName": "http" },
            ])
        );
        assert_eq!(moved["spec"]["rules"], json!([pyo_proto::rules::redirect_rule(&s.domains[0].redirects[0], true)]));
        // Plain HTTP to www goes straight to the apex over HTTPS: not to
        // www's HTTPS first.
        assert_eq!(find(&r, "HTTPRoute", "shop-web-redirect")["spec"]["hostnames"], json!(["example.com"]));
        // The apex still routes to its port, with /old beside it.
        assert_eq!(find(&r, "HTTPRoute", "shop-web-https-http")["spec"]["hostnames"], json!(["example.com"]));
        let old = find(&r, "HTTPRoute", &moved_route_name("shop-web", "example.com"));
        assert_eq!(old["spec"]["rules"][0]["matches"], json!([{ "path": { "type": "PathPrefix", "value": "/old" } }]));
        // No policies on redirects.
        for o in &r.objects {
            let target = o["spec"]["targetRefs"][0]["name"].as_str().unwrap_or("");
            assert!(!target.contains("-moved-"), "{o}");
        }
        assert!(r.objects.iter().any(|o| o["kind"] == "EnvoyExtensionPolicy" && o["metadata"]["name"] == "shop-web-https-http"));
    }

    /// Only through the tunnel: a redirect isn't on :80. On a tailnet name:
    /// on the tailnet Gateway only. Without a certificate: :80 only, and
    /// the visitor's scheme is kept.
    #[test]
    fn redirects_go_where_the_domain_is_reached() {
        use pyo_proto::rules::Redirect;
        let away = || vec![Redirect { to_host: "example.org".into(), ..Default::default() }];
        let tunneled = DomainSpec { redirects: away(), tunnel: pyo_proto::TUNNEL_ON.into(), ..domain("t.example.com", "", "custom", true) };
        let tailnet = DomainSpec { redirects: away(), ..domain("blog.tail1234.ts.net", "", "", false) };
        let plain = DomainSpec { redirects: away(), ..domain("plain.example.com", "", "", false) };
        let r = route_objects(&spec(vec![tunneled, tailnet, plain]));
        let parents = |host: &str| find(&r, "HTTPRoute", &moved_route_name("shop-web", host))["spec"]["parentRefs"].clone();
        assert_eq!(parents("t.example.com"), json!([{ "name": "shop-web", "sectionName": format!("h-{}", host_hash("t.example.com")) }]));
        assert_eq!(parents("blog.tail1234.ts.net"), json!([{ "name": system::TAILNET_GATEWAY, "sectionName": system::TAILNET_HTTPS_SECTION }]));
        assert_eq!(parents("plain.example.com"), json!([{ "name": HTTP_GATEWAY, "sectionName": "http" }]));
        let scheme = |host: &str| find(&r, "HTTPRoute", &moved_route_name("shop-web", host))["spec"]["rules"][0]["filters"][0]["requestRedirect"]["scheme"].clone();
        assert_eq!(scheme("blog.tail1234.ts.net"), "https");
        assert!(scheme("plain.example.com").is_null());
        // No port: no backend, no route to one.
        assert!(!r.objects.iter().any(|o| o["kind"] == "Backend"));
        assert!(!r.objects.iter().any(|o| o["kind"] == "HTTPRoute" && reaches_service(o)));
    }

    /// Paths: a path of a hostname another service holds joins that
    /// service's listener with routes of its own (its path, the prefix
    /// stripped), and gets no listener, certificate or client policy of
    /// its own. Its firewall and WAF are its own service's. The entry that
    /// holds a hostname at a path other than "/" matches that path.
    #[test]
    fn paths_join_the_listener_of_the_service_that_holds_the_hostname() {
        let api = DomainSpec {
            path: "/api".into(),
            strip_prefix: true,
            primary_of: "shop-web".into(),
            ..domain("example.com", "http", "letsencrypt", true)
        };
        let docs = DomainSpec {
            path: "/docs".into(),
            primary_of: "shop-web".into(),
            tunnel: pyo_proto::TUNNEL_ON.into(),
            ..domain("t.example.com", "http", "custom", true)
        };
        let tn = DomainSpec {
            path: "/v1".into(),
            ..domain("blog.tail1234.ts.net", "http", "", false)
        };
        let plain = DomainSpec {
            path: "/p".into(),
            primary_of: "shop-web".into(),
            ..domain("plain.example.com", "http", "", false)
        };
        let mut s = spec(vec![api, docs, tn, plain]);
        s.service.name = "api".into();
        s.firewall = Some(Firewall {
            rules: vec![pyo_proto::firewall::FirewallRule {
                id: "fwr_1".into(),
                action: "block".into(),
                operator: "in".into(),
                sources: vec!["203.0.113.0/24".into()],
                limit: None,
            }],
            ..Default::default()
        });
        s.waf = Some(pyo_proto::Waf { settings: pyo_proto::WafSettings { mode: "block".into(), level: 1, ..Default::default() }, ..Default::default() });
        let r = route_objects(&s);
        // No listener, certificate, redirect to HTTPS or client policy.
        for kind in ["Gateway", "Certificate", "ClientTrafficPolicy"] {
            assert!(!r.objects.iter().any(|o| o["kind"] == kind), "{kind}");
        }
        assert!(r.uploaded.is_empty());
        assert!(!r.objects.iter().any(|o| o["metadata"]["name"] == "shop-api-redirect"));
        let v = |h: &str| format!("-r{}", host_hash(h));
        let route = |name: String| find(&r, "HTTPRoute", &name).clone();
        let a = route(format!("shop-api-https-http{}", v("example.com/api")));
        assert_eq!(a["spec"]["parentRefs"], json!([{ "name": "shop-web", "sectionName": format!("h-{}", host_hash("example.com")) }]));
        assert_eq!(a["spec"]["rules"][0]["matches"], json!([{ "path": { "type": "PathPrefix", "value": "/api" } }]));
        assert_eq!(a["spec"]["rules"][0]["filters"][0]["type"], "URLRewrite");
        // Through the tunnel: the tunnel's redirect and its rule, on the path.
        let t = route(format!("shop-api-tunnel-http{}", v("t.example.com/docs")));
        assert_eq!(t["spec"]["parentRefs"][0]["name"], "shop-web");
        assert_eq!(t["spec"]["rules"][0]["matches"][0]["path"]["value"], "/docs");
        assert_eq!(t["spec"]["rules"][0]["matches"][0]["headers"][0]["name"], "cf-visitor");
        assert_eq!(t["spec"]["rules"][1]["matches"][0]["path"]["value"], "/docs");
        // Plain HTTP and the tailnet: on the shared listeners, with the path.
        let p = route(format!("shop-api-http-http{}", v("plain.example.com/p")));
        assert_eq!(p["spec"]["rules"][0]["matches"][0]["path"]["value"], "/p");
        let n = route(format!("tn--shop-api-http{}", v("blog.tail1234.ts.net/v1")));
        assert_eq!(n["spec"]["rules"][0]["matches"][0]["path"]["value"], "/v1");
        // Its own firewall and WAF on its routes (not on the tailnet's).
        assert!(r.objects.iter().any(|o| o["kind"] == "SecurityPolicy" && o["metadata"]["name"] == a["metadata"]["name"]));
        // The WAF's by the route's family (`policy_family`), aimed at it.
        let eep = find(&r, "EnvoyExtensionPolicy", "shop-api-https-http");
        assert!(eep["spec"]["targetRefs"].as_array().unwrap().iter().any(|t| t["name"] == a["metadata"]["name"]));

        // The holder at a path: its listener, and a match.
        let held = spec(vec![DomainSpec { path: "/app".into(), ..domain("example.com", "http", "letsencrypt", true) }]);
        let r = route_objects(&held);
        assert_eq!(find(&r, "Gateway", "shop-web")["spec"]["listeners"].as_array().unwrap().len(), 1);
        let app = find(&r, "HTTPRoute", &format!("shop-web-https-http{}", v("example.com/app")));
        assert_eq!(app["spec"]["parentRefs"], json!([{ "name": "shop-web" }]));
        assert_eq!(app["spec"]["rules"][0]["matches"][0]["path"]["value"], "/app");
        assert!(app["spec"]["rules"][0]["filters"].is_null());
        // Its redirect to HTTPS covers every path.
        assert_eq!(find(&r, "HTTPRoute", "shop-web-redirect")["spec"]["hostnames"], json!(["example.com"]));
    }

    /// A hostname on two services (web holds it at "/", go routes paths of
    /// it) moving to the Cloudflare Tunnel and back: at every step go's
    /// paths are on each way web's "/" is (the tunnel's and the direct
    /// HTTPS listener, plain HTTP), with the same gate. A path missing on a
    /// way would fall through to web's "/" there and answer from the wrong
    /// service (404, as seen on 0.52.0).
    #[test]
    fn a_hostnames_paths_go_every_way_its_holder_goes() {
        // What a path takes from the entry that holds its hostname
        // (pyo-api's `paths::specs`).
        let path_of = |holder: &DomainSpec, path: &str| DomainSpec {
            path: path.into(),
            primary_of: "shop-web".into(),
            tls: holder.tls.clone(),
            certificate_id: holder.certificate_id.clone(),
            redirect_https: holder.redirect_https,
            tunnel: holder.tunnel.clone(),
            ..domain(&holder.hostname, "http", "", false)
        };
        // The ways a service's routes answer: (listener, kind), with the
        // policy each route gets.
        let ways = |r: &Routes, base: &str| -> std::collections::BTreeSet<(String, String, String)> {
            r.objects
                .iter()
                .filter(|o| o["kind"] == "HTTPRoute" && reaches_service(o))
                .map(|o| {
                    let name = o["metadata"]["name"].as_str().unwrap();
                    let kind = ["https", "switching", "tunnel", "http"]
                        .into_iter()
                        .find(|k| name.starts_with(&format!("{base}-{k}-")))
                        .unwrap_or_else(|| panic!("{name}"));
                    let p = &o["spec"]["parentRefs"][0];
                    let section = p["sectionName"].as_str().map_or_else(|| format!("h-{}", host_hash("app.example.com")), str::to_owned);
                    let policy = find(r, "SecurityPolicy", name)["spec"]["authorization"].to_string();
                    (format!("{}/{section}", p["name"].as_str().unwrap()), kind.to_owned(), policy)
                })
                .collect()
        };
        let go_spec = |domains: Vec<DomainSpec>| {
            let mut s = spec(domains);
            s.service.service_id = "svc_go".into();
            s.service.name = "go".into();
            s
        };
        let fw = Firewall::default();
        let gate = json!(pyo_proto::firewall::tunnel_authorization(&fw)).to_string();
        let open = json!(pyo_proto::firewall::web_authorization(&fw, Entry::Https).unwrap_or_else(pyo_proto::firewall::open_web_authorization)).to_string();
        // Direct, switching to the tunnel, only through it, switching back, direct.
        let steps = [
            ("", "letsencrypt"),
            (pyo_proto::TUNNEL_SWITCHING, "custom"),
            (pyo_proto::TUNNEL_ON, "custom"),
            (pyo_proto::TUNNEL_SWITCHING, "custom"),
            ("", "letsencrypt"),
        ];
        for (state, tls) in steps {
            let web = DomainSpec { tunnel: state.into(), ..domain("app.example.com", "http", tls, false) };
            let paths = vec![path_of(&web, "/api/check"), path_of(&web, "/api/ip"), path_of(&web, "/api")];
            let a = route_objects(&spec(vec![web.clone()]));
            let b = route_objects(&go_spec(paths));
            let (wa, wb) = (ways(&a, "shop-web"), ways(&b, "shop-go"));
            let kinds = |w: &std::collections::BTreeSet<(String, String, String)>| w.iter().map(|(l, k, _)| (l.clone(), k.clone())).collect::<std::collections::BTreeSet<_>>();
            assert_eq!(kinds(&wb), kinds(&wa), "go's paths go every way web's / goes, in state {state:?}");
            // The same gate on each way: open while both paths answer, only
            // the tunnel's connectors once it's on.
            for (_, kind, policy) in wa.iter().chain(&wb) {
                let want = if kind == "tunnel" { &gate } else if kind == "http" { policy } else { &open };
                assert_eq!(policy, want, "{kind} in state {state:?}");
            }
            // On HTTPS, through the tunnel while it's moving or on, and the
            // service sees the visitor, on every path.
            for o in b.objects.iter().filter(|o| o["kind"] == "HTTPRoute" && reaches_service(o)) {
                let name = o["metadata"]["name"].as_str().unwrap();
                assert!(o["spec"]["rules"].to_string().contains("/api"), "{o}");
                if name.starts_with("shop-go-http-") {
                    continue;
                }
                let through = name.starts_with("shop-go-switching-") || name.starts_with("shop-go-tunnel-");
                assert_eq!(through, !state.is_empty(), "{name} in state {state:?}");
                if through {
                    assert!(o["spec"]["rules"].to_string().contains("%DOWNSTREAM_REMOTE_ADDRESS_WITHOUT_PORT%"), "{o}");
                }
            }
            // Plain HTTP while both paths answer, none once only the tunnel does.
            let plain = |w: &std::collections::BTreeSet<(String, String, String)>| w.iter().any(|(_, k, _)| k == "http");
            assert_eq!((plain(&wa), plain(&wb)), (state != pyo_proto::TUNNEL_ON, state != pyo_proto::TUNNEL_ON), "{state:?}");
        }
    }

    /// Header rules: the domain gets routes of its own (`-r<hash>`), with
    /// its filters, everywhere it's reached; the others stay as they were.
    #[test]
    fn header_rules_give_a_domain_routes_of_its_own() {
        use pyo_proto::rules::{Header, HeaderRules, HeaderSet};
        let rules = HeaderRules {
            response: HeaderSet { set: vec![Header { name: "Strict-Transport-Security".into(), value: "max-age=31536000".into() }], remove: vec!["X-Powered-By".into()] },
            request: HeaderSet::default(),
        };
        let with = |d: DomainSpec| DomainSpec { headers: rules.clone(), ..d };
        let plain_before = route_objects(&spec(vec![
            domain("a.example.com", "http", "letsencrypt", true),
            domain("c.example.com", "http", "", false),
        ]));
        let s = spec(vec![
            domain("a.example.com", "http", "letsencrypt", true),
            with(domain("b.example.com", "http", "letsencrypt", true)),
            domain("c.example.com", "http", "", false),
            with(domain("d.example.com", "http", "", false)),
            with(domain("e.tail1234.ts.net", "http", "", false)),
            with(DomainSpec { tunnel: pyo_proto::TUNNEL_ON.into(), ..domain("f.example.com", "http", "custom", true) }),
        ]);
        let r = route_objects(&s);
        let route = |name: &str| find(&r, "HTTPRoute", name).clone();
        let v = |h: &str| format!("-r{}", host_hash(h));
        // The others' routes are exactly as without header rules.
        for name in ["shop-web-https-http", "shop-web-http-http"] {
            assert_eq!(route(name), *find(&plain_before, "HTTPRoute", name), "{name}");
        }
        let b = route(&format!("shop-web-https-http{}", v("b.example.com")));
        assert_eq!(b["spec"]["hostnames"], json!(["b.example.com"]));
        assert_eq!(b["spec"]["rules"][0]["filters"][0]["type"], "ResponseHeaderModifier");
        let d = route(&format!("shop-web-http-http{}", v("d.example.com")));
        assert_eq!(d["spec"]["rules"][0]["filters"][0]["responseHeaderModifier"]["remove"], json!(["X-Powered-By"]));
        let e = route(&format!("tn--shop-web-http{}", v("e.tail1234.ts.net")));
        assert_eq!(e["spec"]["rules"][0]["filters"][0]["type"], "ResponseHeaderModifier");
        // Through the tunnel: its header rules and the visitor's address.
        let f = route(&format!("shop-web-tunnel-http{}", v("f.example.com")));
        let types: Vec<&str> = f["spec"]["rules"][1]["filters"].as_array().unwrap().iter().filter_map(|x| x["type"].as_str()).collect();
        assert_eq!(types, ["ResponseHeaderModifier", "RequestHeaderModifier"]);
        // Its own routes get the service's firewall and WAF like the others.
        let names: Vec<&str> = r.objects.iter().filter(|o| o["kind"] == "HTTPRoute" && !is_anchor(o)).filter_map(|o| o["metadata"]["name"].as_str()).collect();
        assert_eq!(names.len(), 7, "{names:?}");
    }

    #[test]
    fn the_newest_domains_win_whoever_applies_last() {
        let state = RouteState::default();
        let hosts = |s: &DeploySpec| {
            s.domains
                .iter()
                .map(|d| d.hostname.clone())
                .collect::<Vec<_>>()
        };
        // A deploy handed out with revision 3.
        let mut deploy = spec(vec![domain("a.example.com", "http", "", false)]);
        deploy.routes_revision = 3;
        // A domain added since (revision 4) is synced first.
        let mut sync = spec(vec![
            domain("a.example.com", "http", "", false),
            domain("b.example.com", "http", "", false),
        ]);
        sync.routes_revision = 4;
        state.settle(&mut sync);
        assert_eq!(hosts(&sync), ["a.example.com", "b.example.com"]);
        // The deploy (or its rollback) applying after it keeps b.
        state.settle(&mut deploy);
        assert_eq!(
            (hosts(&deploy), deploy.routes_revision),
            (
                vec!["a.example.com".to_owned(), "b.example.com".to_owned()],
                4
            )
        );
        // Removing both (revision 5) wins over anything older.
        let mut removed = spec(vec![]);
        removed.routes_revision = 5;
        state.settle(&mut removed);
        let mut stale = spec(vec![domain("a.example.com", "http", "", false)]);
        stale.routes_revision = 4;
        state.settle(&mut stale);
        assert!(stale.domains.is_empty());
        // The request timeout goes with the domains: the newest wins.
        let mut timed = spec(vec![]);
        timed.routes_revision = 6;
        timed.request_timeout = Some(90);
        state.settle(&mut timed);
        let mut older = spec(vec![domain("a.example.com", "http", "", false)]);
        older.routes_revision = 5;
        state.settle(&mut older);
        assert_eq!(
            (older.request_timeout, older.routes_revision),
            (Some(90), 6)
        );
        // Another service's are its own.
        let mut other = spec(vec![domain("c.example.com", "http", "", false)]);
        other.service.service_id = "svc_api".into();
        state.settle(&mut other);
        assert_eq!(hosts(&other), ["c.example.com"]);
    }

    fn find<'a>(r: &'a Routes, kind: &str, name: &str) -> &'a Value {
        r.objects
            .iter()
            .find(|o| o["kind"] == kind && o["metadata"]["name"] == name)
            .unwrap_or_else(|| {
                panic!(
                    "no {kind} {name}: {:?}",
                    r.objects
                        .iter()
                        .map(|o| format!("{} {}", o["kind"], o["metadata"]["name"]))
                        .collect::<Vec<_>>()
                )
            })
    }

    #[test]
    fn a_static_sites_routes_go_to_pyo_static_with_its_folder() {
        let mut s = spec(vec![
            domain("site.example.com", "http", "letsencrypt", true),
            domain("plain.example.com", "http", "", false),
        ]);
        s.site = Some(pyo_proto::site::SiteSpec {
            deploy: "dpl_7".into(),
            index_fallback: false,
        });
        let r = route_objects(&s);
        // The same objects as a service's, by the same names.
        let backend = find(&r, "Backend", "shop-web-http");
        assert_eq!(backend["spec"], system::static_backend_spec());
        let filter = system::static_filter("svc_web", "dpl_7");
        for route in ["shop-web-https-http", "shop-web-http-http"] {
            let rule = &find(&r, "HTTPRoute", route)["spec"]["rules"][0];
            assert_eq!(rule["filters"], json!([filter]), "{route}");
            assert_eq!(rule["backendRefs"][0]["name"], "shop-web-http");
        }
        assert_eq!(
            filter["requestHeaderModifier"]["set"][0]["value"],
            "svc_web/dpl_7"
        );
        // The redirect to HTTPS stays as it is.
        assert!(
            find(&r, "HTTPRoute", "shop-web-redirect")["spec"]["rules"][0]["backendRefs"].is_null()
        );
        // A service's routes have no filter.
        s.site = None;
        let r = route_objects(&s);
        assert!(
            find(&r, "HTTPRoute", "shop-web-http-http")["spec"]["rules"][0]["filters"].is_null()
        );
    }

    /// Both versions by weight, each with its own filter (without one Envoy
    /// Gateway ignores the weights), a visitor's version picked by their
    /// address, and everything else about the routes as it was.
    #[test]
    fn a_split_sends_a_share_to_the_new_version() {
        let mut s = spec(vec![
            domain("shop.example.com", "http", "letsencrypt", true),
            domain("plain.example.com", "http", "", false),
        ]);
        let before = route_objects(&s);
        s.split = serde_json::from_value(json!({
            "service": { "serviceId": "svc_new", "name": "web-new", "namespace": "shop", "workloadKind": "Deployment" },
            "percent": 10, "ports": [{ "name": "http", "containerPort": 9090, "protocol": "HTTP", "exposure": "internal", "publicPort": null }],
        }))
        .unwrap();
        let r = route_objects(&s);
        let new = find(&r, "Backend", "shop-web-http.new");
        assert_eq!(new["spec"]["endpoints"][0]["fqdn"], json!({ "hostname": "web-new.shop.svc.cluster.local", "port": 9090 }));
        for route in ["shop-web-https-http", "shop-web-http-http"] {
            let rules = &find(&r, "HTTPRoute", route)["spec"]["rules"];
            // The service's own rule stays, for no one.
            assert_eq!(rules[0]["backendRefs"], find(&before, "HTTPRoute", route)["spec"]["rules"][0]["backendRefs"]);
            assert_eq!(rules[0]["matches"][0]["headers"][0]["name"], KEPT_HEADER);
            assert_eq!(rules.as_array().unwrap().len(), 2);
            assert!(!rules.to_string().contains("null"), "the API server refuses nulls: {rules}");
            let rule = &rules[1];
            assert_eq!(rule["matches"], find(&before, "HTTPRoute", route)["spec"]["rules"][0]["matches"]);
            let refs = rule["backendRefs"].as_array().unwrap();
            let seen: Vec<_> = refs
                .iter()
                .map(|b| (b["name"].as_str().unwrap(), b["weight"].as_i64().unwrap(), b["filters"][0]["requestHeaderModifier"]["set"][0]["value"].as_str().unwrap()))
                .collect();
            // The current one first: the traffic store tells them apart by it.
            assert_eq!(seen, [("shop-web-http", 90, "current"), ("shop-web-http.new", 10, "new")], "{route}");
            assert_eq!(find(&r, "BackendTrafficPolicy", route)["spec"]["loadBalancer"], system::by_visitor());
        }
        // The share alone changes the weights alone.
        s.split.as_mut().unwrap().percent = 75;
        let more = route_objects(&s);
        assert_eq!(find(&more, "HTTPRoute", "shop-web-https-http")["spec"]["rules"][1]["backendRefs"][1]["weight"], 75);
        assert_eq!(find(&more, "BackendTrafficPolicy", "shop-web-https-http"), find(&r, "BackendTrafficPolicy", "shop-web-https-http"));
        // An install that refuses the policy: not written without it.
        assert!(older_form(find(&r, "BackendTrafficPolicy", "shop-web-https-http")).is_none());
        // A static site's files, per version.
        s.split.as_mut().unwrap().site = Some(pyo_proto::site::SiteSpec { deploy: "dpl_9".into(), index_fallback: false });
        let site = route_objects(&s);
        assert_eq!(find(&site, "Backend", "shop-web-http.new")["spec"], system::static_backend_spec());
        assert_eq!(
            find(&site, "HTTPRoute", "shop-web-https-http")["spec"]["rules"][1]["backendRefs"][1]["filters"][0]["requestHeaderModifier"]["set"][1]["value"],
            "svc_new/dpl_9"
        );
        // A port the new version hasn't got isn't split, and an ended split
        // leaves nothing behind.
        s.split.as_mut().unwrap().ports.clear();
        assert_eq!(find(&route_objects(&s), "HTTPRoute", "shop-web-https-http"), find(&before, "HTTPRoute", "shop-web-https-http"));
        s.split = None;
        assert_eq!(route_objects(&s).objects, before.objects);
    }

    /// Which site's files a request gets is each version's to say, next to
    /// the domain's own header rules.
    #[test]
    fn a_split_static_sites_rule_leaves_the_files_to_each_version() {
        let own = json!({ "name": "x-a", "value": "b" });
        let mut rule = json!({ "backendRefs": [], "filters": [system::static_filter("svc_web", "dpl_1")] });
        assert_eq!(split_rule(rule.clone(), json!([])), json!({ "backendRefs": [] }));
        let rewrite = json!({ "type": "URLRewrite", "urlRewrite": {} });
        assert_eq!(split_rule(json!({ "filters": [rewrite] }), json!([]))["filters"], json!([rewrite]));
        rule["filters"][0]["requestHeaderModifier"]["set"].as_array_mut().unwrap().push(own.clone());
        assert_eq!(split_rule(rule, json!([]))["filters"][0]["requestHeaderModifier"]["set"], json!([own]));
    }

    /// A split's rule comes for no one first and goes for no one last.
    #[tokio::test]
    async fn a_splits_rule_is_there_before_and_after_anyone_uses_it() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let mut s = spec(vec![domain("plain.example.com", "http", "", false)]);
        s.split = serde_json::from_value(json!({
            "service": { "serviceId": "svc_new", "name": "web-new", "namespace": "shop", "workloadKind": "Deployment" },
            "percent": 10, "ports": [{ "name": "http", "containerPort": 9090, "protocol": "HTTP", "exposure": "internal", "publicPort": null }],
        }))
        .unwrap();
        let path = route_path("shop-web-http-http");
        let both = route_objects(&s);
        let split = s.split.take();
        let r = route_objects(&s);
        let plain = find(&r, "HTTPRoute", "shop-web-http-http");
        kube.put(&path, plain.clone());
        s.split = split;
        begin_split(&client, &s, &both.objects).await.unwrap();
        let before = kube.get(&path).unwrap();
        assert_eq!(before["spec"]["rules"][0], plain["spec"]["rules"][0], "everyone gets the service");
        assert_eq!(before["spec"]["rules"][1]["matches"][0]["headers"][0]["name"], KEPT_HEADER);
        let there = |plural: &str, name: &str| kube.get(&format!("apis/gateway.envoyproxy.io/v1alpha1/namespaces/{GATEWAY_NS}/{plural}/{name}"));
        assert_eq!(there("backendtrafficpolicies", "shop-web-http-http").unwrap()["spec"]["loadBalancer"], system::by_visitor());
        assert!(there("backends", "shop-web-http.new").is_some());
        kube.put(&path, find(&both, "HTTPRoute", "shop-web-http-http").clone());
        // Split already: its routes aren't taken back for another share.
        begin_split(&client, &s, &both.objects).await.unwrap();
        assert!(kube.get(&path).unwrap()["spec"]["rules"][1]["matches"][0]["headers"].is_null());
        s.split = None;
        end_split(&client, &s, &r.objects).await;
        let between = kube.get(&path).unwrap();
        assert_eq!(between["spec"]["rules"][0], plain["spec"]["rules"][0], "everyone gets the service");
        assert_eq!(between["spec"]["rules"][1]["backendRefs"].as_array().unwrap().len(), 2);
        assert_eq!(between["spec"]["rules"][1]["matches"][0]["headers"][0]["name"], KEPT_HEADER);
        // Again: nothing is added twice.
        end_split(&client, &s, &r.objects).await;
        assert_eq!(kube.get(&path).unwrap()["spec"]["rules"][1]["matches"][0]["headers"].as_array().unwrap().len(), 1);
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        apply(&client, &pyo, &s).await.expect("the routes");
        assert_eq!(kube.get(&path).unwrap()["spec"]["rules"], plain["spec"]["rules"]);
    }

    #[test]
    fn no_domains_no_routes() {
        assert!(route_objects(&spec(vec![])).objects.is_empty());
    }

    /// Every route to the service waits 5 minutes for a response (Envoy's
    /// own 15 seconds cut long polls short), or the service's own timeout,
    /// 0 for none. Redirects reach no service, so they have none.
    #[test]
    fn routes_carry_the_request_timeout() {
        let domains = || {
            vec![
                domain("shop.example.com", "http", "letsencrypt", true),
                domain("plain.example.com", "http", "", false),
                domain("shop.tail1.ts.net", "http", "", false),
            ]
        };
        let timeouts = |r: &Routes| {
            r.objects
                .iter()
                .filter(|o| o["kind"] == "HTTPRoute" && !is_anchor(o))
                .map(|o| {
                    (
                        o["metadata"]["name"].as_str().unwrap().to_owned(),
                        o["spec"]["rules"][0]["timeouts"].clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let r = route_objects(&spec(domains()));
        let all = timeouts(&r);
        assert_eq!(all.len(), 4, "{all:?}");
        for (name, t) in &all {
            if name.ends_with("-redirect") {
                assert!(t.is_null(), "{name}");
            } else {
                assert_eq!(*t, json!({ "request": "300s" }), "{name}");
            }
        }
        for (set, want) in [(Some(0), "0s"), (Some(1800), "1800s")] {
            let mut s = spec(domains());
            s.request_timeout = set;
            for (name, t) in timeouts(&route_objects(&s)) {
                if !name.ends_with("-redirect") {
                    assert_eq!(t["request"], want, "{name}");
                }
            }
        }
        // A static site's routes too.
        let mut site = spec(domains());
        site.site = Some(serde_json::from_value(json!({ "deploy": "dpl_1" })).unwrap());
        site.request_timeout = Some(60);
        let r = route_objects(&site);
        assert_eq!(
            find(&r, "HTTPRoute", "shop-web-https-http")["spec"]["rules"][0]["timeouts"],
            json!({ "request": "60s" })
        );
    }

    /// A service that was there before request timeouts: the sync Pyo
    /// sends after an update carries no `requestTimeout` of its own, and
    /// every route to it (its tailnet one too) gets the default.
    #[test]
    fn an_existing_services_routes_get_the_default_timeout() {
        let t: pyo_proto::FirewallTarget = serde_json::from_value(json!({
            "service": { "serviceId": "svc_wp", "name": "wordpress", "namespace": "wordpress", "workloadKind": "Deployment" },
            "projectId": "prj_1", "routesRevision": 3, "firewall": {},
            "ports": [{ "name": "http", "containerPort": 80, "protocol": "HTTP", "exposure": "http", "publicPort": null }],
            "domains": [
                { "hostname": "wordpress.tail1.ts.net", "portName": "http" },
                { "hostname": "blog.example.com", "portName": "http", "tls": "letsencrypt", "redirectHttps": true },
            ],
        }))
        .unwrap();
        assert_eq!(t.request_timeout, None);
        let r = route_objects(&target_spec(&t, false).unwrap());
        let routes: Vec<_> = r
            .objects
            .iter()
            .filter(|o| o["kind"] == "HTTPRoute" && !is_anchor(o))
            .map(|o| o["metadata"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            routes,
            [
                "wordpress-wordpress-https-http",
                "wordpress-wordpress-redirect",
                "tn--wordpress-wordpress-http"
            ]
        );
        for name in [
            "wordpress-wordpress-https-http",
            "tn--wordpress-wordpress-http",
        ] {
            assert_eq!(
                find(&r, "HTTPRoute", name)["spec"]["rules"][0]["timeouts"],
                json!({ "request": "300s" }),
                "{name}"
            );
        }
    }

    /// The agent says how it writes routes, so Pyo sends every service's
    /// routes again once that changes: the same each time it's asked, and
    /// different as soon as a route would be (a new default timeout).
    #[test]
    fn routes_version_follows_how_routes_are_written() {
        let samples = sample_targets();
        assert_eq!(samples.len(), 4, "every sample reads");
        let v = routes_version();
        assert_eq!(v.len(), 16);
        assert_eq!(v, fingerprint(&samples));
        assert_eq!(v, routes_version());
        // The samples have what a change could touch: public, HTTPS,
        // redirect and tailnet routes, a firewall, a site, a TCP port.
        let objects: Vec<Value> = samples
            .iter()
            .flat_map(|t| route_objects(&target_spec(t, true).unwrap()).objects)
            .collect();
        let names: Vec<&str> = objects
            .iter()
            .map(|o| o["metadata"]["name"].as_str().unwrap())
            .collect();
        for want in [
            "sample-web-http-http",
            "sample-web-https-http",
            "sample-web-redirect",
            "tn--sample-web-http",
            "sample-db-tcp-5432",
        ] {
            assert!(names.contains(&want), "{want}: {names:?}");
        }
        assert!(objects.iter().any(|o| o["kind"] == "SecurityPolicy"));
        assert!(
            objects
                .iter()
                .filter(|o| o["kind"] == "HTTPRoute"
                    && !o["metadata"]["name"]
                        .as_str()
                        .unwrap()
                        .ends_with("-redirect")
                    && !is_anchor(o))
                .all(|o| o["spec"]["rules"][0]["timeouts"]["request"] == "300s")
        );
        // A route written differently is another version.
        let mut other = samples.clone();
        other[0].request_timeout = Some(15);
        assert_ne!(fingerprint(&other), v);
        // Keys in another order are the same object.
        let (mut a, mut b) = (String::new(), String::new());
        canonical(&json!({ "a": 1, "b": [{ "c": 2, "d": 3 }] }), &mut a);
        let mut m = serde_json::Map::new();
        m.insert("b".into(), json!([{ "d": 3, "c": 2 }]));
        m.insert("a".into(), json!(1));
        canonical(&Value::Object(m), &mut b);
        assert_eq!(a, b);
        assert_eq!(a, r#"{"a":1,"b":[{"c":2,"d":3}]}"#);
    }

    #[test]
    fn https_with_redirect() {
        let r = route_objects(&spec(vec![
            domain("shop.example.com", "http", "letsencrypt", true),
            domain("www.shop.example.com", "http", "letsencrypt", true),
        ]));
        let backend = find(&r, "Backend", "shop-web-http");
        assert_eq!(
            backend["spec"]["endpoints"][0]["fqdn"],
            json!({ "hostname": "web.shop.svc.cluster.local", "port": 8080 }),
            "through the Service"
        );
        let gw = find(&r, "Gateway", "shop-web");
        assert_eq!(gw["metadata"]["namespace"], "pyo-gateway");
        assert_eq!(gw["metadata"]["labels"]["pyo.dev/gateway"], "https");
        let listeners = gw["spec"]["listeners"].as_array().unwrap();
        assert_eq!(listeners.len(), 2, "a listener per domain");
        assert_eq!(listeners[0]["hostname"], "shop.example.com");
        assert_eq!(listeners[0]["port"], 443);
        assert_eq!(
            listeners[0]["tls"]["certificateRefs"][0]["name"],
            tls_secret(&spec(vec![]), "shop.example.com")
        );
        assert!(listeners[0]["name"].as_str().unwrap().starts_with("h-"));
        let cert = find(
            &r,
            "Certificate",
            &tls_secret(&spec(vec![]), "shop.example.com"),
        );
        assert_eq!(cert["spec"]["issuerRef"]["name"], "pyo-letsencrypt");
        assert_eq!(cert["spec"]["dnsNames"], json!(["shop.example.com"]));
        let https = find(&r, "HTTPRoute", "shop-web-https-http");
        assert_eq!(https["spec"]["parentRefs"][0]["name"], "shop-web");
        assert_eq!(
            https["spec"]["rules"][0]["backendRefs"][0]["kind"],
            "Backend"
        );
        let redirect = find(&r, "HTTPRoute", "shop-web-redirect");
        assert_eq!(
            redirect["spec"]["parentRefs"][0],
            json!({ "name": "pyo", "sectionName": "http" })
        );
        assert_eq!(
            redirect["spec"]["rules"][0]["filters"][0]["requestRedirect"],
            json!({ "scheme": "https", "statusCode": 301 })
        );
        assert!(
            !r.objects
                .iter()
                .any(|o| o["metadata"]["name"] == "shop-web-http-http"),
            "no plain HTTP route"
        );
        assert_eq!(r.secrets.len(), 2);
        assert!(
            r.objects
                .iter()
                .all(|o| o["metadata"]["namespace"] == "pyo-gateway"
                    && o["metadata"]["labels"]["pyo/service-id"] == "svc_web")
        );
    }

    #[test]
    fn plain_http_custom_and_private() {
        let r = route_objects(&spec(vec![
            domain("plain.example.com", "http", "", false),
            domain("own.example.com", "http", "custom", false),
            domain("admin.shop.localhost", "admin", "selfsigned", true),
        ]));
        let plain = find(&r, "HTTPRoute", "shop-web-http-http");
        assert_eq!(
            plain["spec"]["hostnames"],
            json!(["plain.example.com", "own.example.com"]),
            "plain, and HTTPS without the redirect, answer on :80"
        );
        assert_eq!(
            r.uploaded,
            vec![(
                tls_secret(&spec(vec![]), "own.example.com"),
                "crt_1".to_owned()
            )]
        );
        assert!(
            !r.objects.iter().any(|o| o["kind"] == "Certificate"
                && o["metadata"]["name"] == tls_secret(&spec(vec![]), "own.example.com")),
            "uploaded: no Certificate"
        );
        assert_eq!(
            find(&r, "Backend", "shop-web-admin")["spec"]["endpoints"][0]["fqdn"]["port"],
            9000
        );
        assert_eq!(
            find(
                &r,
                "Certificate",
                &tls_secret(&spec(vec![]), "admin.shop.localhost")
            )["spec"]["issuerRef"]["name"],
            "pyo-selfsigned"
        );
        assert_eq!(
            find(&r, "HTTPRoute", "shop-web-redirect")["spec"]["hostnames"],
            json!(["admin.shop.localhost"])
        );
        assert_eq!(
            find(&r, "HTTPRoute", "shop-web-https-admin")["spec"]["hostnames"],
            json!(["admin.shop.localhost"])
        );
    }

    #[test]
    fn proxied_ports() {
        use pyo_proto::{IpFilter, PortProxy};
        let mut s = spec(vec![]);
        let port = |name: &str, n: i32, protocol: &str, proxy: Option<PortProxy>| PortSpec {
            name: name.into(),
            container_port: n,
            protocol: protocol.into(),
            exposure: "loadbalancer".into(),
            public_port: Some(n),
            proxy,
        };
        s.ports = vec![
            port(
                "redis",
                6379,
                "TCP",
                Some(PortProxy {
                    ip_filter: Some(IpFilter {
                        mode: "deny".into(),
                        cidrs: vec!["203.0.113.0/24".into()],
                    }),
                    connection_limit: Some(100),
                    send_proxy_protocol: "V2".into(),
                    accept_proxy_protocol: true,
                }),
            ),
            port("dns", 53, "UDP", Some(PortProxy::default())),
            port("game", 27015, "UDP", None),
        ];
        let r = route_objects(&s);
        let gw = find(&r, "Gateway", "shop-web-ports");
        assert_eq!(gw["metadata"]["labels"]["pyo.dev/gateway"], "ports");
        assert_eq!(
            gw["spec"]["listeners"],
            json!([
                { "name": "tcp-6379", "port": 6379, "protocol": "TCP", "allowedRoutes": { "namespaces": { "from": "Same" } } },
                { "name": "udp-53", "port": 53, "protocol": "UDP", "allowedRoutes": { "namespaces": { "from": "Same" } } },
            ]),
            "the direct port isn't on the proxy"
        );
        assert_eq!(
            find(&r, "Backend", "shop-web-redis")["spec"]["endpoints"][0]["fqdn"],
            json!({ "hostname": "web.shop.svc.cluster.local", "port": 6379 })
        );
        let tcp = find(&r, "TCPRoute", "shop-web-tcp-6379");
        assert_eq!(
            tcp["spec"]["parentRefs"],
            json!([{ "name": "shop-web-ports", "sectionName": "tcp-6379" }])
        );
        assert_eq!(
            tcp["spec"]["rules"][0]["backendRefs"][0]["name"],
            "shop-web-redis"
        );
        assert_eq!(
            find(&r, "UDPRoute", "shop-web-udp-53")["spec"]["parentRefs"][0]["sectionName"],
            "udp-53"
        );
        let sp = find(&r, "SecurityPolicy", "shop-web-tcp-6379");
        assert_eq!(
            sp["spec"]["authorization"],
            json!({ "defaultAction": "Allow", "rules": [{ "name": "port", "action": "Deny", "principal": { "clientCIDRs": ["203.0.113.0/24"] } }] })
        );
        let ctp = find(&r, "ClientTrafficPolicy", "shop-web-tcp-6379");
        assert_eq!(ctp["spec"]["targetRefs"][0]["sectionName"], "tcp-6379");
        assert_eq!(
            ctp["spec"]["connection"],
            json!({ "connectionLimit": { "value": 100 } })
        );
        assert_eq!(ctp["spec"]["proxyProtocol"], json!({ "optional": true }));
        assert_eq!(
            find(&r, "BackendTrafficPolicy", "shop-web-tcp-6379")["spec"]["proxyProtocol"],
            json!({ "version": "V2" })
        );
        assert!(
            !r.objects.iter().any(
                |o| o["metadata"]["name"].as_str().unwrap().contains("udp-53")
                    && o["kind"].as_str().unwrap().ends_with("Policy")
            ),
            "nothing for UDP"
        );
        assert!(
            !r.objects
                .iter()
                .any(|o| o["metadata"]["name"].as_str().unwrap().contains("27015"))
        );
    }

    #[test]
    fn tunnel_domains_switch_then_close_the_direct_path() {
        let tunnel = |host: &str, state: &str, redirect: bool| DomainSpec {
            tunnel: state.into(),
            ..domain(host, "http", "custom", redirect)
        };
        let s = spec(vec![
            domain("direct.example.com", "http", "letsencrypt", true),
            tunnel("moving.example.com", pyo_proto::TUNNEL_SWITCHING, true),
            tunnel("done.example.com", pyo_proto::TUNNEL_ON, true),
            tunnel("raw.example.com", pyo_proto::TUNNEL_ON, false),
        ]);
        let r = route_objects(&s);
        let hosts = |name: &str| find(&r, "HTTPRoute", name)["spec"]["hostnames"].clone();
        // Each kind on a route of its own.
        assert_eq!(hosts("shop-web-https-http"), json!(["direct.example.com"]));
        assert_eq!(hosts("shop-web-switching-http"), json!(["moving.example.com"]));
        assert_eq!(hosts("shop-web-tunnel-http"), json!(["done.example.com"]));
        assert_eq!(hosts("shop-web-tunnel-plain-http"), json!(["raw.example.com"]));
        // The redirect for visitors Cloudflare took over plain HTTP.
        let done = find(&r, "HTTPRoute", "shop-web-tunnel-http");
        assert_eq!(done["spec"]["rules"][0], tunnel_redirect_rule());
        assert_eq!(
            done["spec"]["rules"][0]["matches"][0]["headers"][0]["value"],
            r#"{"scheme":"http"}"#
        );
        assert!(done["spec"]["rules"][1]["backendRefs"].is_array());
        let raw = find(&r, "HTTPRoute", "shop-web-tunnel-plain-http");
        assert_eq!(raw["spec"]["rules"].as_array().unwrap().len(), 1);
        // The service gets the visitor alone in X-Forwarded-For, switched
        // or switching: never the connector's pod after it, and never what
        // a direct client sent. Routes outside the tunnel are as they were.
        let visitor = json!([{ "type": "RequestHeaderModifier", "requestHeaderModifier": { "set": [
            { "name": "X-Forwarded-For", "value": "%DOWNSTREAM_REMOTE_ADDRESS_WITHOUT_PORT%" },
        ] } }]);
        assert_eq!(done["spec"]["rules"][1]["filters"], visitor);
        assert_eq!(raw["spec"]["rules"][0]["filters"], visitor);
        assert_eq!(find(&r, "HTTPRoute", "shop-web-switching-http")["spec"]["rules"][1]["filters"], visitor);
        assert!(find(&r, "HTTPRoute", "shop-web-https-http")["spec"]["rules"][0]["filters"].is_null());
        // The redirect rule forwards nothing, so it sets nothing.
        assert_eq!(done["spec"]["rules"][0]["filters"].as_array().unwrap().len(), 1);
        // A static site's rule takes it in its one header filter.
        let mut site = s.clone();
        site.site = Some(pyo_proto::site::SiteSpec {
            deploy: "dpl_7".into(),
            index_fallback: false,
        });
        let sr = route_objects(&site);
        let filters = find(&sr, "HTTPRoute", "shop-web-tunnel-plain-http")["spec"]["rules"][0]["filters"].clone();
        assert_eq!(filters.as_array().unwrap().len(), 1);
        assert_eq!(
            filters[0]["requestHeaderModifier"]["set"],
            json!([
                { "name": system::STATIC_HEADER, "value": "svc_web/dpl_7" },
                { "name": "X-Forwarded-For", "value": "%DOWNSTREAM_REMOTE_ADDRESS_WITHOUT_PORT%" },
            ])
        );
        // Plain HTTP: the switching domain still answers there, the switched ones don't.
        let redirect = find(&r, "HTTPRoute", "shop-web-redirect")["spec"]["hostnames"].clone();
        assert_eq!(redirect, json!(["direct.example.com", "moving.example.com"]));
        assert!(!r.objects.iter().any(|o| o["kind"] == "HTTPRoute"
            && o["spec"]["hostnames"].as_array().is_some_and(|h| h.contains(&json!("done.example.com")) || h.contains(&json!("raw.example.com")))
            && o["spec"]["parentRefs"][0]["name"] == HTTP_GATEWAY));
        // Switched: the gate first, so a direct connection gets 403.
        let gate = find(&r, "SecurityPolicy", "shop-web-tunnel-http");
        assert_eq!(
            gate["spec"]["authorization"]["rules"][0],
            pyo_proto::firewall::behind_gate_rule()
        );
        assert!(r.objects.iter().any(|o| o["kind"] == "SecurityPolicy"
            && o["metadata"]["name"] == "shop-web-tunnel-plain-http"));
        // Switching: no gate, both paths answer.
        assert_eq!(
            find(&r, "SecurityPolicy", "shop-web-switching-http")["spec"]["authorization"],
            pyo_proto::firewall::open_web_authorization()
        );
        // The tunnel's listeners trust its connectors only (filled in when
        // applied), with Cloudflare's own headers kept.
        let ctp = find(&r, "ClientTrafficPolicy", "shop-web-tunnel");
        assert_eq!(ctp["metadata"]["labels"][system::CDN_LABEL], system::TUNNEL_CDN);
        let sections: Vec<String> = ctp["spec"]["targetRefs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["sectionName"].as_str().unwrap().to_owned())
            .collect();
        let mut want: Vec<String> = ["moving.example.com", "done.example.com", "raw.example.com"]
            .iter()
            .map(|h| format!("h-{}", host_hash(h)))
            .collect();
        want.sort();
        let mut got = sections.clone();
        got.sort();
        assert_eq!(got, want);
        assert_eq!(
            ctp["spec"]["clientIPDetection"]["xForwardedFor"]["trustedCIDRs"],
            json!(["0.0.0.0/32"])
        );
        assert_eq!(
            ctp["spec"]["headers"],
            system::visitor_headers(&["cf-connecting-ip", "cf-connecting-ipv6"])
        );
        // No direct-domain CDN policy: the service isn't behind one.
        assert!(!r.objects.iter().any(|o| o["metadata"]["name"] == "shop-web-cdn"));
    }

    #[test]
    fn behind_cloudflare_with_tunnel_domains_splits_the_listeners() {
        let cf = vec!["173.245.48.0/20".to_owned()];
        let mut s = spec(vec![
            domain("shop.example.com", "http", "letsencrypt", false),
            DomainSpec {
                tunnel: pyo_proto::TUNNEL_SWITCHING.into(),
                ..domain("blog.example.com", "http", "custom", false)
            },
        ]);
        s.firewall = Some(Firewall {
            rules: vec![],
            presets: [("cloudflare".to_owned(), cf.clone())].into(),
            behind: Some("cloudflare".into()),
        });
        let r = route_objects(&s);
        let refs = |name: &str| find(&r, "ClientTrafficPolicy", name)["spec"]["targetRefs"].clone();
        assert_eq!(
            refs("shop-web-cdn")[0]["sectionName"],
            format!("h-{}", host_hash("shop.example.com"))
        );
        assert_eq!(refs("shop-web-cdn").as_array().unwrap().len(), 1);
        assert_eq!(
            refs("shop-web-tunnel")[0]["sectionName"],
            format!("h-{}", host_hash("blog.example.com"))
        );
        // While it switches, Cloudflare still reaches it directly too.
        assert_eq!(
            find(&r, "ClientTrafficPolicy", "shop-web-tunnel")["spec"]["clientIPDetection"]["xForwardedFor"]["trustedCIDRs"],
            json!(cf)
        );
        // Switched: only the connectors.
        s.domains[1].tunnel = pyo_proto::TUNNEL_ON.into();
        let r = route_objects(&s);
        assert_eq!(
            find(&r, "ClientTrafficPolicy", "shop-web-tunnel")["spec"]["clientIPDetection"]["xForwardedFor"]["trustedCIDRs"],
            json!(["0.0.0.0/32"])
        );
        // The gate is the tunnel's, not doubled with the service's own.
        let rules = find(&r, "SecurityPolicy", "shop-web-tunnel-plain-http")["spec"]["authorization"]["rules"].clone();
        let gates = rules
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| **r == pyo_proto::firewall::behind_gate_rule())
            .count();
        assert_eq!(gates, 1);
    }

    #[test]
    fn tunnel_mode_publishes_the_gateways_own_ports() {
        let gw = |name: &str, label: &str, listeners: Value| -> DynamicObject {
            serde_json::from_value(json!({
                "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
                "metadata": { "name": name, "namespace": GATEWAY_NS, "labels": { GATEWAY_LABEL: label } },
                "spec": { "listeners": listeners },
            }))
            .unwrap()
        };
        let all = [
            gw("shop-db-ports", system::L4_GATEWAY, json!([{ "name": "tcp-5432", "port": 5432, "protocol": "TCP" }, { "name": "udp-27015", "port": 27015, "protocol": "UDP" }])),
            gw("shop-mq-ports", system::L4_GATEWAY, json!([{ "name": "tcp-5432", "port": 5432, "protocol": "TCP" }])),
            gw("shop-web", "https", json!([{ "name": "h-1", "port": 443, "protocol": "HTTPS" }])),
        ];
        assert_eq!(
            l4_ports(&all),
            [("TCP".to_owned(), 5432), ("UDP".to_owned(), 27015)]
        );
    }

    #[test]
    fn tunnel_policies_follow_the_connectors_pods() {
        let old = vec!["10.42.0.5/32".to_owned()];
        let cf = "173.245.48.0/20".to_owned();
        assert_eq!(
            with_pods(vec!["0.0.0.0/32".into()], &[], &["10.42.0.9/32".into()]),
            ["10.42.0.9/32"]
        );
        assert_eq!(
            with_pods(vec![cf.clone(), old[0].clone()], &old, &["10.42.1.2/32".into()]),
            ["10.42.1.2/32", cf.as_str()]
        );
        // No pods: nobody, never anyone.
        assert_eq!(with_pods(old.clone(), &old, &[]), ["0.0.0.0/32"]);
    }

    /// An install older than the agent refuses the tunnel's client policy:
    /// the rest of the deploy still goes on, and it's said.
    #[tokio::test]
    async fn a_refused_tunnel_policy_leaves_the_rest_of_the_routes() {
        // The refusal is kept with the tunnel's state, which its tests read.
        let _one = crate::tunnel::SERIAL.lock().await;
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        kube.admit(|w| {
            (w.plural == "clienttrafficpolicies" && w.name.ends_with("-tunnel")).then(|| (403, "clienttrafficpolicies.gateway.envoyproxy.io \"shop-web-tunnel\" is forbidden: ValidatingAdmissionPolicy 'pyo-agent' with binding 'pyo-agent' denied request".into()))
        });
        let b = spec(vec![DomainSpec {
            tunnel: pyo_proto::TUNNEL_ON.into(),
            ..domain("shop.example.com", "http", "selfsigned", true)
        }]);
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let notes = apply(&client, &pyo, &b).await.expect("the routes");
        assert!(notes.contains(&crate::tunnel::REFUSED.to_owned()), "{notes:?}");
    }

    /// A deploy right after the cluster's connect command: cert-manager's
    /// webhook refuses the domain's Certificate twice while it starts, then
    /// takes it. The deploy goes through, and its log says what it waited
    /// for. It used to fail at the first refusal (the hosted practice run of
    /// 2026-11-28).
    #[tokio::test]
    async fn a_deploy_waits_for_cert_managers_webhook() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let refusals = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        kube.admit({
            let refusals = refusals.clone();
            move |w| {
                (w.plural == "certificates"
                    && refusals.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2)
                    .then(|| (500, r#"Internal error occurred: failed calling webhook "webhook.cert-manager.io": failed to call webhook: Post "https://cert-manager-webhook.cert-manager.svc:443/validate?timeout=30s": no endpoints available for service "cert-manager-webhook""#.into()))
            }
        });
        let b = spec(vec![domain("shop.example.com", "http", "selfsigned", true)]);
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        apply_with(&client, &pyo, &b, Some(&tx)).await.expect("the routes");
        assert_eq!(kube.refused().len(), 2);
        let cert = kube.get(&format!(
            "apis/cert-manager.io/v1/namespaces/{GATEWAY_NS}/certificates/{}",
            tls_secret(&b, "shop.example.com")
        ));
        assert!(cert.is_some(), "the Certificate is applied");
        drop(tx);
        assert_eq!(
            rx.recv().await.as_deref(),
            Some("Waiting for the cluster's certificate service to start")
        );
        assert_eq!(rx.recv().await, None);
    }

    /// A Certificate cert-manager's webhook checked and denied fails the
    /// deploy at once, with no wait.
    #[tokio::test]
    async fn a_denied_certificate_is_not_waited_for() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        kube.admit(|w| {
            (w.plural == "certificates").then(|| (400, r#"admission webhook "webhook.cert-manager.io" denied the request: spec.dnsNames[0]: Invalid value"#.into()))
        });
        let b = spec(vec![domain("shop.example.com", "http", "selfsigned", true)]);
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let e = apply(&client, &pyo, &b).await.expect_err("refused");
        assert!(e.to_string().contains("denied the request"), "{e}");
        assert_eq!(kube.refused().len(), 1);
    }

    const TUNNEL_POLICY: &str =
        "apis/gateway.envoyproxy.io/v1alpha1/namespaces/pyo-gateway/clienttrafficpolicies/shop-web-tunnel";

    fn connector_pod(kube: &crate::fakekube::FakeKube, name: &str, ip: &str) {
        kube.put(
            &format!("api/v1/namespaces/pyo-system/pods/{name}"),
            json!({
                "apiVersion": "v1", "kind": "Pod",
                "metadata": { "labels": { "app.kubernetes.io/name": system::TUNNEL_APP } },
                "spec": { "containers": [] },
                "status": { "phase": "Running", "podIP": ip, "podIPs": [{ "ip": ip }] },
            }),
        );
    }

    fn trusted_by(kube: &crate::fakekube::FakeKube, path: &str) -> Value {
        kube.get(path).expect("the tunnel policy")["spec"]["clientIPDetection"]["xForwardedFor"]["trustedCIDRs"].clone()
    }

    /// A deploy writes its tunnel policy with every connector there is at
    /// that moment: those the watch wrote, a pod the watch hasn't seen yet,
    /// and one that came while the deploy ran. It used to write the list
    /// as it was when the deploy started, so a connector the watch had just
    /// added lost its trust and its requests got 403 (the release check of
    /// 2026-11-28, on the WAF service's tunnel domain).
    #[tokio::test]
    async fn a_deploy_never_writes_the_tunnel_policy_without_a_connector() {
        let _one = crate::tunnel::SERIAL.lock().await;
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let b = spec(vec![DomainSpec {
            tunnel: pyo_proto::TUNNEL_ON.into(),
            ..domain("shop.example.com", "http", "selfsigned", true)
        }]);
        // A new agent whose watch hasn't looked yet: the pods are there.
        crate::tunnel::written_for_test(&[]);
        connector_pod(&kube, "pyo-tunnel-a", "10.42.0.5");
        apply(&client, &pyo, &b).await.expect("the routes");
        assert_eq!(trusted_by(&kube, TUNNEL_POLICY), json!(["10.42.0.5/32"]));

        // The watch writes (it holds the tunnel's lock) while the deploy
        // runs: the deploy's write waits, then has the new connector.
        crate::tunnel::written_for_test(&["10.42.0.5/32"]);
        let watch = crate::tunnel::writing().await;
        let deploy = tokio::spawn({
            let (client, pyo, b) = (client.clone(), pyo.clone(), b.clone());
            async move { apply(&client, &pyo, &b).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        connector_pod(&kube, "pyo-tunnel-b", "10.42.1.9");
        crate::tunnel::written_for_test(&["10.42.0.5/32", "10.42.1.9/32"]);
        drop(watch);
        deploy.await.unwrap().expect("the routes");
        assert_eq!(trusted_by(&kube, TUNNEL_POLICY), json!(["10.42.0.5/32", "10.42.1.9/32"]));

        // A gone pod's address the watch still keeps (it finishes its
        // requests): kept by a deploy too.
        let pods: Api<k8s_openapi::api::core::v1::Pod> = Api::namespaced(client.clone(), "pyo-system");
        pods.delete("pyo-tunnel-a", &DeleteParams::default()).await.unwrap();
        apply(&client, &pyo, &b).await.expect("the routes");
        assert_eq!(trusted_by(&kube, TUNNEL_POLICY), json!(["10.42.0.5/32", "10.42.1.9/32"]));
        crate::tunnel::written_for_test(&[]);
    }

    /// The websites' settings rewrite the tunnel policies from what they
    /// are when each is written, with every connector: never from a list
    /// read before the watch added one.
    #[tokio::test]
    async fn the_websites_settings_keep_every_connector_in_the_tunnel_policy() {
        let _one = crate::tunnel::SERIAL.lock().await;
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let b = spec(vec![DomainSpec {
            tunnel: pyo_proto::TUNNEL_ON.into(),
            ..domain("shop.example.com", "http", "selfsigned", true)
        }]);
        crate::tunnel::written_for_test(&[]);
        connector_pod(&kube, "pyo-tunnel-a", "10.42.0.5");
        apply(&client, &pyo, &b).await.expect("the routes");
        // A connector the watch knows, not in the policy (a write from
        // before it): the settings' write has it.
        connector_pod(&kube, "pyo-tunnel-b", "10.42.1.9");
        crate::tunnel::written_for_test(&["10.42.0.5/32", "10.42.1.9/32"]);
        write_web(&client, system::WebSettings { tls13: true, ..Default::default() })
            .await
            .expect("the websites' settings");
        let p = kube.get(TUNNEL_POLICY).unwrap();
        assert_eq!(trusted_by(&kube, TUNNEL_POLICY), json!(["10.42.0.5/32", "10.42.1.9/32"]));
        assert_eq!(p["spec"]["tls"]["minVersion"], "1.3", "{p}");
        // Its listeners stay, and no origin pull on a tunnel's.
        assert_eq!(p["spec"]["targetRefs"][0]["sectionName"], format!("h-{}", host_hash("shop.example.com")));
        crate::tunnel::written_for_test(&[]);
    }

    /// A tunnel route's listeners (its hostnames' on a whole Gateway, or
    /// the section it names), and which client policy covers them.
    #[test]
    fn tunnel_routes_name_the_listeners_a_policy_must_cover() {
        let b = spec(vec![
            DomainSpec {
                tunnel: pyo_proto::TUNNEL_ON.into(),
                ..domain("shop.example.com", "http", "selfsigned", true)
            },
            DomainSpec {
                tunnel: pyo_proto::TUNNEL_SWITCHING.into(),
                ..domain("next.example.com", "http", "selfsigned", false)
            },
            domain("direct.example.com", "http", "selfsigned", true),
        ]);
        let r = route_objects(&b);
        let routes: Vec<DynamicObject> = r
            .objects
            .iter()
            .filter(|o| o["kind"] == "HTTPRoute")
            .map(|o| serde_json::from_value(o.clone()).unwrap())
            .collect();
        let listeners = tunnel_listeners_of(&routes);
        let h = |host: &str| ("shop-web".to_owned(), format!("h-{}", host_hash(host)));
        assert_eq!(listeners, {
            let mut v = vec![h("shop.example.com"), h("next.example.com")];
            v.sort();
            v
        });
        let policy: DynamicObject =
            serde_json::from_value(find(&r, "ClientTrafficPolicy", "shop-web-tunnel").clone()).unwrap();
        for (gw, section) in &listeners {
            assert!(policy_covers(&policy, gw, section), "{section}");
        }
        assert!(!policy_covers(&policy, "shop-web", &h("direct.example.com").1));
        assert!(!policy_covers(&policy, "other", &h("shop.example.com").1));
        // A path of a hostname another entry holds names its section.
        let mut shared = routes[0].clone();
        shared.data["spec"]["parentRefs"] = json!([{ "name": "shop-api", "sectionName": "h-1" }]);
        shared.data["spec"]["rules"] = json!([system::tunnel_rule(json!({}))]);
        assert_eq!(tunnel_listeners_of(&[shared]), [("shop-api".to_owned(), "h-1".to_owned())]);
    }

    #[test]
    fn behind_cloudflare_routes() {
        let mut s = spec(vec![
            domain("shop.example.com", "http", "letsencrypt", false),
            domain("plain.example.com", "http", "", false),
        ]);
        let cf = vec!["173.245.48.0/20".to_owned(), "2400:cb00::/32".to_owned()];
        let mut limit = pyo_proto::firewall::FirewallRule {
            id: "fwr_rl".into(),
            action: "rateLimit".into(),
            operator: "in".into(),
            ..Default::default()
        };
        limit.limit = Some(pyo_proto::firewall::RateLimit {
            requests: 10,
            per: "second".into(),
        });
        s.firewall = Some(Firewall {
            rules: vec![limit],
            presets: [("cloudflare".to_owned(), cf.clone())].into(),
            behind: Some("cloudflare".into()),
        });
        let r = route_objects(&s);
        // HTTPS: the visitor from X-Forwarded-For, from Cloudflare only, on
        // its own listeners.
        let ctp = find(&r, "ClientTrafficPolicy", "shop-web-cdn");
        assert_eq!(ctp["metadata"]["labels"][system::CDN_LABEL], "cloudflare");
        assert_eq!(
            ctp["spec"]["clientIPDetection"],
            json!({ "xForwardedFor": { "trustedCIDRs": cf } })
        );
        // Cloudflare's own visitor headers pass, every other one goes.
        assert_eq!(
            ctp["spec"]["headers"],
            system::visitor_headers(&["cf-connecting-ip", "cf-connecting-ipv6"])
        );
        assert_eq!(
            ctp["spec"]["targetRefs"],
            json!([{ "group": "gateway.networking.k8s.io", "kind": "Gateway", "name": "shop-web", "sectionName": format!("h-{}", host_hash("shop.example.com")) }])
        );
        let https = find(&r, "SecurityPolicy", "shop-web-https-http");
        assert_eq!(
            https["spec"]["authorization"]["rules"][0],
            pyo_proto::firewall::acme_rule()
        );
        assert_eq!(
            https["spec"]["authorization"]["rules"][1],
            pyo_proto::firewall::behind_gate_rule()
        );
        assert!(
            find(&r, "BackendTrafficPolicy", "shop-web-https-http")["spec"]["rateLimit"]
                .is_object()
        );
        // Plain HTTP: Cloudflare's connections only, and no rate limits
        // (every request there comes from Cloudflare's own addresses).
        let http = find(&r, "SecurityPolicy", "shop-web-http-http");
        assert_eq!(http["spec"]["authorization"]["defaultAction"], "Deny");
        assert_eq!(
            http["spec"]["authorization"]["rules"][1]["principal"]["clientCIDRs"],
            json!(cf)
        );
        assert_eq!(
            find(&r, "BackendTrafficPolicy", "shop-web-http-http")["spec"]["rateLimit"],
            pyo_proto::firewall::idle_rate_limit()
        );
        // Not behind it: no client policy of its own.
        s.firewall.as_mut().unwrap().behind = None;
        let r = route_objects(&s);
        assert!(!r.objects.iter().any(|o| o["kind"] == "ClientTrafficPolicy"));
        // Its ranges missing: nothing trusted, so no one gets past the check.
        let f = s.firewall.as_mut().unwrap();
        f.behind = Some("cloudflare".into());
        f.presets.clear();
        let r = route_objects(&s);
        assert!(!r.objects.iter().any(|o| o["kind"] == "ClientTrafficPolicy"));
        assert_eq!(
            find(&r, "SecurityPolicy", "shop-web-https-http")["spec"]["authorization"]["rules"][1],
            pyo_proto::firewall::behind_gate_rule()
        );
    }

    #[test]
    fn firewall_on_routes() {
        use pyo_proto::firewall::FirewallRule;
        let rule = |id: &str, action: &str, source: &str| FirewallRule {
            id: id.into(),
            action: action.into(),
            operator: "in".into(),
            sources: vec![source.into()],
            limit: None,
        };
        let mut s = spec(vec![domain(
            "shop.example.com",
            "http",
            "letsencrypt",
            true,
        )]);
        s.ports.push(PortSpec {
            name: "dns".into(),
            container_port: 53,
            protocol: "UDP".into(),
            exposure: "loadbalancer".into(),
            public_port: Some(5353),
            proxy: Some(Default::default()),
        });
        s.ports.push(PortSpec {
            name: "db".into(),
            container_port: 5432,
            protocol: "TCP".into(),
            exposure: "loadbalancer".into(),
            public_port: Some(5432),
            proxy: Some(Default::default()),
        });
        let limit = FirewallRule {
            id: "fwr_rl".into(),
            action: "rateLimit".into(),
            operator: "in".into(),
            sources: vec![],
            limit: Some(pyo_proto::firewall::RateLimit {
                requests: 120,
                per: "minute".into(),
            }),
        };
        s.firewall = Some(Firewall {
            rules: vec![
                rule("fwr_ru", "block", "RU"),
                rule("fwr_bad", "block", "203.0.113.0/24"),
                limit,
            ],
            ..Default::default()
        });
        let r = route_objects(&s);
        let sp = find(&r, "SecurityPolicy", "shop-web-https-http");
        assert_eq!(sp["spec"]["targetRefs"][0]["kind"], "HTTPRoute");
        assert_eq!(
            sp["spec"]["authorization"]["rules"]
                .as_array()
                .unwrap()
                .len(),
            3,
            "Let's Encrypt's challenges, the country and the range"
        );
        assert!(
            !r.objects
                .iter()
                .any(|o| o["kind"] == "SecurityPolicy"
                    && o["metadata"]["name"] == "shop-web-redirect"),
            "the redirect to HTTPS stays open"
        );
        assert_eq!(
            find(&r, "BackendTrafficPolicy", "shop-web-https-http")["spec"]["rateLimit"],
            pyo_proto::firewall::rate_limit(s.firewall.as_ref().unwrap()).unwrap(),
            "the service's limit"
        );
        // A refused visitor gets a short message, not Envoy's.
        assert_eq!(
            find(&r, "BackendTrafficPolicy", "shop-web-https-http")["spec"]["responseOverride"],
            system::firewall_response_override()
        );
        assert!(
            !r.objects.iter().any(|o| o["kind"] == "BackendTrafficPolicy"
                && o["metadata"]["name"] == "shop-web-tcp-5432"),
            "websites only"
        );
        // Every policy is named after the one route it targets (the
        // admission policy holds it to that).
        for o in r
            .objects
            .iter()
            .filter(|o| o["kind"] == "SecurityPolicy" || o["kind"] == "EnvoyExtensionPolicy")
        {
            assert_eq!(o["spec"]["targetRefs"].as_array().unwrap().len(), 1);
            assert_eq!(o["spec"]["targetRefs"][0]["name"], o["metadata"]["name"]);
        }
        let tcp = find(&r, "SecurityPolicy", "shop-web-tcp-5432");
        assert_eq!(
            tcp["spec"]["authorization"]["rules"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "TCP: the range, not the country"
        );
        let udp = find(&r, "UDPRoute", "shop-web-udp-5353");
        assert_eq!(udp["metadata"]["annotations"][LISTEN_ANNOTATION], "5353");
        let blocks: Vec<(String, Vec<String>)> = serde_json::from_str(
            udp["metadata"]["annotations"][FIREWALL_ANNOTATION]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            blocks[0],
            ("0.0.0.0/0".to_owned(), vec!["203.0.113.0/24".to_owned()])
        );
        // Access rules alone: the message, and the idle rate limit.
        s.firewall = Some(Firewall {
            rules: vec![rule("fwr_bad", "block", "203.0.113.0/24")],
            ..Default::default()
        });
        let r = route_objects(&s);
        let btp = find(&r, "BackendTrafficPolicy", "shop-web-https-http");
        assert_eq!(btp["spec"]["rateLimit"], pyo_proto::firewall::idle_rate_limit());
        assert_eq!(btp["spec"]["responseOverride"], system::firewall_response_override());
        // No firewall: the same policies, refusing and limiting no one. So
        // a firewall change changes only the routes' policies: the route
        // policies' kinds, names and HTTP filters stay as they are.
        let with = r;
        s.firewall = None;
        let r = route_objects(&s);
        let policies = |r: &Routes| -> Vec<(String, String)> {
            r.objects
                .iter()
                .filter(|o| o["kind"] == "SecurityPolicy" || o["kind"] == "BackendTrafficPolicy")
                // Websites': a port's are its own (no HTTP filters).
                .filter(|o| !o["metadata"]["name"].as_str().unwrap().contains("-tcp-"))
                .map(|o| (o["kind"].as_str().unwrap().to_owned(), o["metadata"]["name"].as_str().unwrap().to_owned()))
                .collect()
        };
        assert_eq!(policies(&r), policies(&with));
        for o in r.objects.iter().filter(|o| {
            o["kind"] == "HTTPRoute" && reaches_service(o)
        }) {
            let name = o["metadata"]["name"].as_str().unwrap();
            assert_eq!(
                find(&r, "SecurityPolicy", name)["spec"]["authorization"],
                pyo_proto::firewall::open_web_authorization(),
                "{name}"
            );
            let btp = &find(&r, "BackendTrafficPolicy", name)["spec"];
            assert_eq!(btp["rateLimit"], pyo_proto::firewall::idle_rate_limit(), "{name}");
            // The message on HTTPS only: none on the shared :80, whose
            // filters every service's routes make.
            let plain = o["spec"]["parentRefs"][0]["name"] == HTTP_GATEWAY;
            assert_eq!(btp.get("responseOverride").is_none(), plain, "{name}");
            if !plain {
                assert_eq!(btp["responseOverride"], system::firewall_response_override(), "{name}");
            }
        }
        assert!(
            !r.objects.iter().any(|o| o["kind"] == "SecurityPolicy"
                && o["metadata"]["name"] == "shop-web-redirect"),
            "the redirect to HTTPS stays open"
        );
    }

    /// The Gateway section on a service's routes: an anchor on its HTTPS
    /// Gateway that always compresses; with compression on, the same three
    /// compressors on every HTTPS route's policy, none on plain HTTP; the
    /// idle timeout on every route's policy. Off, the policies are as they
    /// were before the section.
    #[test]
    fn compression_and_idle_timeout_ride_on_route_policies() {
        let mut s = spec(vec![
            domain("shop.example.com", "http", "letsencrypt", false),
            domain("plain.example.com", "http", "", false),
            domain("shop.tail1234.ts.net", "http", "", false),
            DomainSpec { tunnel: pyo_proto::TUNNEL_ON.into(), ..domain("t.example.com", "http", "custom", false) },
        ]);
        let policies = |r: &Routes| -> Vec<Value> {
            r.objects.iter().filter(|o| o["kind"] == "BackendTrafficPolicy" && !is_anchor(o)).cloned().collect()
        };
        let off = route_objects(&s);
        for p in policies(&off) {
            assert!(p["spec"].get("compressor").is_none() && p["spec"].get("timeout").is_none(), "{p}");
        }
        // The anchor: on the service's HTTPS Gateway, all its listeners.
        let anchor = find(&off, "HTTPRoute", "shop-web-anchor");
        assert_eq!(anchor["spec"], system::anchor_route_spec("shop-web", None));
        assert_eq!(find(&off, "BackendTrafficPolicy", "shop-web-anchor")["spec"], system::anchor_policy_spec("shop-web"));
        // Not a route to the service: no WAF policy, and only the anchor's
        // own country rule, whatever the service's firewall says.
        assert!(!off.objects.iter().any(|o| o["kind"] == "EnvoyExtensionPolicy" && o["metadata"]["name"] == "shop-web-anchor"));
        assert_eq!(find(&off, "SecurityPolicy", "shop-web-anchor")["spec"], system::anchor_security_spec("shop-web"));
        let mut countries = s.clone();
        countries.firewall = Some(Firewall {
            rules: vec![pyo_proto::firewall::FirewallRule { id: "fwr_1".into(), action: "block".into(), operator: "in".into(), sources: vec!["RU".into()], limit: None }],
            ..Default::default()
        });
        assert_eq!(find(&route_objects(&countries), "SecurityPolicy", "shop-web-anchor")["spec"], system::anchor_security_spec("shop-web"));
        s.compression = true;
        s.idle_timeout = Some(600);
        let on = route_objects(&s);
        let names = |r: &Routes| -> Vec<(String, String)> {
            r.objects.iter().map(|o| (o["kind"].as_str().unwrap().to_owned(), o["metadata"]["name"].as_str().unwrap().to_owned())).collect()
        };
        assert_eq!(names(&on), names(&off), "the same objects: routes only");
        for p in policies(&on) {
            let name = p["metadata"]["name"].as_str().unwrap();
            let plain = name.starts_with("shop-web-http-");
            assert_eq!(p["spec"]["compressor"].is_array(), !plain, "{name}");
            if !plain {
                assert_eq!(p["spec"]["compressor"], system::compressors(), "{name}");
            }
            assert_eq!(p["spec"]["timeout"], json!({ "http": { "streamIdleTimeout": "600s" } }), "{name}");
        }
        assert!(policies(&on).iter().any(|p| p["metadata"]["name"].as_str().unwrap().starts_with("tn--")), "ts.net routes too");
        // No HTTPS Gateway, no anchor.
        let plain_only = spec(vec![domain("plain.example.com", "http", "", false)]);
        assert!(!route_objects(&plain_only).objects.iter().any(is_anchor));
        // An older install: the anchor isn't written, nothing said.
        assert_eq!(older_form(anchor), Some(vec![]));
        assert_eq!(older_form(find(&off, "BackendTrafficPolicy", "shop-web-anchor")), Some(vec![]));
        assert_eq!(older_form(find(&off, "SecurityPolicy", "shop-web-anchor")), Some(vec![]));
        // And a route policy loses what it doesn't know.
        let p = find(&on, "BackendTrafficPolicy", "shop-web-https-http");
        let older = older_form(p).unwrap();
        assert!(older.iter().all(|o| o["spec"].get("compressor").is_none() && o["spec"].get("timeout").is_none()));
    }

    /// A routes sync and a deploy racing each other end on the newest
    /// route settings, as on the newest domains.
    #[test]
    fn the_newest_route_settings_win() {
        let state = RouteState::default();
        let mut newer = spec(vec![domain("shop.example.com", "http", "", false)]);
        newer.routes_revision = 5;
        newer.compression = true;
        newer.idle_timeout = Some(900);
        state.settle(&mut newer.clone());
        let mut older = spec(vec![domain("shop.example.com", "http", "", false)]);
        older.routes_revision = 4;
        state.settle(&mut older);
        assert!(older.compression);
        assert_eq!(older.idle_timeout, Some(900));
        assert_eq!(older.routes_revision, 5);
    }

    /// The listener settings read back from pyo-https.
    #[test]
    fn web_settings_read_back() {
        for w in [
            system::WebSettings::default(),
            system::WebSettings { http3: true, ..Default::default() },
            system::WebSettings { tls13: true, origin_pull: true, ..Default::default() },
            system::WebSettings { proxy_protocol: true, http3: true, tls13: true, origin_pull: false },
        ] {
            assert_eq!(web_settings_of(&system::client_policy_spec(true, w)), w);
        }
        let was = system::WebSettings::default();
        assert_eq!(web_settings_said(was, system::WebSettings { http3: true, ..was }), "HTTP/3 is on");
        assert_eq!(
            web_settings_said(system::WebSettings { http3: true, ..was }, system::WebSettings { tls13: true, ..was }),
            "HTTP/3 is off. HTTPS takes TLS 1.3 only"
        );
        assert_eq!(web_settings_said(was, was), "The websites' settings were already so");
    }

    /// Writes the gateway objects of a cluster before and after each kind
    /// of firewall and WAF change, one JSON file (a list of objects) per
    /// state, into `PYO_DRAIN_SCENARIOS`, for
    /// `scripts/gateway-drain-check.sh`: it translates each with Envoy
    /// Gateway's `egctl` and says which changes alter a listener's HTTP
    /// filters (which drops its open connections).
    #[test]
    #[ignore]
    fn drain_scenarios() {
        use pyo_proto::firewall::{FirewallRule, RateLimit};
        use pyo_proto::rules::{Header, HeaderRules, HeaderSet, Redirect};
        let dir = std::env::var("PYO_DRAIN_SCENARIOS").expect("PYO_DRAIN_SCENARIOS");
        let rule = |id: &str, action: &str, source: &str| FirewallRule {
            id: id.into(),
            action: action.into(),
            operator: "in".into(),
            sources: if source.is_empty() { vec![] } else { vec![source.into()] },
            limit: (action == "rateLimit").then(|| RateLimit { requests: 100, per: "minute".into() }),
        };
        let waf = |mode: &str| pyo_proto::Waf {
            settings: pyo_proto::WafSettings { mode: mode.into(), level: 1, ..Default::default() },
            rules: vec![],
        };
        // Another service on the same proxies, as it is throughout: its
        // WAF on and an address rule.
        let mut other = spec(vec![domain("blog.example.com", "http", "letsencrypt", false), domain("blog-plain.example.com", "http", "", false)]);
        other.service.service_id = "svc_blog".into();
        other.service.namespace = "blog".into();
        other.waf = Some(waf("block"));
        other.firewall = Some(Firewall { rules: vec![rule("fwr_o", "block", "198.51.100.0/24")], ..Default::default() });
        let shop = |f: &dyn Fn(&mut DeploySpec)| {
            let mut s = spec(vec![domain("shop.example.com", "http", "letsencrypt", false), domain("plain.example.com", "http", "", false)]);
            f(&mut s);
            s
        };
        let frame_deny = || HeaderRules {
            response: HeaderSet { set: vec![Header { name: "X-Frame-Options".into(), value: "DENY".into() }], remove: vec![] },
            request: HeaderSet::default(),
        };
        let fw = |rules: Vec<FirewallRule>| move |s: &mut DeploySpec| s.firewall = Some(Firewall { rules: rules.clone(), ..Default::default() });
        let behind = |rules: Vec<FirewallRule>| Firewall {
            rules,
            presets: [("cloudflare".to_owned(), vec!["173.245.48.0/20".to_owned()])].into_iter().collect(),
            behind: Some("cloudflare".into()),
        };
        let limited = rule("fwr_r", "rateLimit", "");
        let mut limited_more = limited.clone();
        limited_more.limit = Some(RateLimit { requests: 200, per: "minute".into() });
        let states: Vec<(&str, DeploySpec)> = vec![
            ("base", shop(&|_| {})),
            ("ip_rule", shop(&fw(vec![rule("fwr_1", "block", "203.0.113.0/24")]))),
            ("ip_rule_changed", shop(&fw(vec![rule("fwr_1", "block", "203.0.113.7/32")]))),
            ("country_rule", shop(&fw(vec![rule("fwr_2", "block", "RU")]))),
            ("rate_limit", shop(&fw(vec![limited.clone()]))),
            ("rate_limit_changed", shop(&fw(vec![limited_more]))),
            ("all_rules", shop(&fw(vec![rule("fwr_1", "block", "203.0.113.0/24"), rule("fwr_2", "block", "RU"), limited.clone()]))),
            ("redirect", shop(&|s| s.domains[0].redirects = vec![Redirect { path: "/old".into(), to_path: "/new".into(), status: 301, ..Default::default() }])),
            ("waf_block", shop(&|s| s.waf = Some(waf("block")))),
            ("waf_log", shop(&|s| s.waf = Some(waf("log")))),
            ("header_rule", shop(&|s| {
                for d in &mut s.domains {
                    d.headers = frame_deny();
                }
            })),
            ("path_route", shop(&|s| {
                for d in &mut s.domains {
                    d.path = "/api".into();
                }
            })),
            ("waf_header_rule", shop(&|s| {
                s.waf = Some(waf("block"));
                for d in &mut s.domains {
                    d.headers = frame_deny();
                }
            })),
            ("waf_path_route", shop(&|s| {
                s.waf = Some(waf("block"));
                for d in &mut s.domains {
                    d.path = "/api".into();
                }
            })),
            ("domain_added", shop(&|s| {
                s.domains.push(domain("shop2.example.com", "http", "letsencrypt", false));
                s.domains.push(domain("plain2.example.com", "http", "", false));
            })),
            ("service_added", shop(&|_| {})),
            // Traffic paths (docs/traffic-and-gateway-design.md §9). The
            // Tailnet switch: a ts.net name's routes come and go, on the
            // tailnet Gateway whose certificates stay.
            ("tailnet_on", shop(&|s| s.domains.push(domain("shop.tail1234.ts.net", "http", "", false)))),
            // A free name on a Tailscale address: its own listener.
            ("tailnet_free_on", shop(&|s| s.domains.push(domain("shop.100.64.0.2.nip.io", "http", "selfsigned", false)))),
            // A domain moving to the tunnel, on it, and (as base) back.
            ("tunnel_switching", shop(&|s| s.domains[0].tunnel = pyo_proto::TUNNEL_SWITCHING.into())),
            ("tunnel_on", shop(&|s| s.domains[0].tunnel = pyo_proto::TUNNEL_ON.into())),
            // The Gateway section (§15): compression and the timeout
            // defaults change routes only, on public and tailnet routes.
            ("compression_on", shop(&|s| s.compression = true)),
            ("idle_timeout", shop(&|s| s.idle_timeout = Some(600))),
            ("request_timeout", shop(&|s| s.request_timeout = Some(60))),
            ("tailnet_compression", shop(&|s| {
                s.domains.push(domain("shop.tail1234.ts.net", "http", "", false));
                s.compression = true;
            })),
            ("tunnel_compression", shop(&|s| {
                s.domains[0].tunnel = pyo_proto::TUNNEL_ON.into();
                s.compression = true;
            })),
            // Country rules where the visitor comes from X-Forwarded-For:
            // behind a CDN, and through the tunnel.
            ("behind", shop(&|s| s.firewall = Some(behind(vec![])))),
            ("behind_country", shop(&|s| s.firewall = Some(behind(vec![rule("fwr_2", "block", "RU")])))),
            ("tunnel_country", shop(&|s| {
                s.domains[0].tunnel = pyo_proto::TUNNEL_ON.into();
                s.firewall = Some(Firewall { rules: vec![rule("fwr_2", "block", "RU")], ..Default::default() });
            })),
        ];
        // The listener settings (HTTP/3, TLS 1.3): the client policies.
        let web_states: Vec<(&str, system::WebSettings)> = vec![
            ("http3_on", system::WebSettings { http3: true, ..Default::default() }),
            ("tls13", system::WebSettings { tls13: true, ..Default::default() }),
        ];
        // A third service, new on the cluster, with a plain HTTP domain.
        let mut added = spec(vec![domain("new.example.com", "http", "", false)]);
        added.service.service_id = "svc_new".into();
        added.service.namespace = "new".into();
        let fixed = |w: system::WebSettings| {
            vec![
                system::gateway_class(),
                system::envoy_proxy("geoip", true),
                system::http_gateway(),
                system::waf_backend(),
                system::not_found_filter(),
                system::client_policy(false, system::WebSettings { origin_pull: false, http3: false, tls13: false, ..w }),
                system::client_policy(true, w),
            ]
            .into_iter()
            .chain(system::http_anchor_objects())
            .collect::<Vec<_>>()
        };
        // The tailnet Gateway, with the certificate of the service's ts.net
        // name (it stays while the Tailnet switch is off) and Pyo's own
        // dashboard name, as on the cluster Pyo runs on: its fixed objects,
        // with the anchor and the policy on Pyo's own routes.
        let own = system::TailnetOwn { dashboard: Some("pyo.tail1234.ts.net".into()), ..Default::default() };
        let tailnet = |w: system::WebSettings| {
            system::tailnet_objects_with(&[], &[system::tailnet_tls_secret("shop"), system::tailnet_tls_secret("pyo")], &own, w.tls13)
        };
        std::fs::create_dir_all(&dir).unwrap();
        let base = shop(&|_| {});
        let all = states
            .into_iter()
            .map(|(n, s)| (n, s, system::WebSettings::default()))
            .chain(web_states.into_iter().map(|(n, w)| (n, base.clone(), w)));
        for (name, s, w) in all {
            let mut objects = fixed(w);
            objects.extend(tailnet(w));
            objects.extend(route_objects(&other).objects);
            objects.extend(route_objects(&s).objects);
            if name == "service_added" {
                objects.extend(route_objects(&added).objects);
            }
            std::fs::write(format!("{dir}/{name}.json"), serde_json::to_string_pretty(&objects).unwrap()).unwrap();
        }
    }

    /// A domain that gets a route of its own (header rules, a path) keeps
    /// its BackendTrafficPolicy and WAF policy: they go by the route's
    /// family and target the routes split from it. Envoy Gateway names the
    /// firewall's message and the WAF's filters after them, so the
    /// listener's filters stay as they were.
    #[test]
    fn route_policies_survive_a_split() {
        use pyo_proto::rules::{Header, HeaderRules, HeaderSet};
        let mut s = spec(vec![
            domain("shop.example.com", "http", "letsencrypt", false),
            domain("plain.example.com", "http", "", false),
        ]);
        s.waf = Some(pyo_proto::Waf {
            settings: pyo_proto::WafSettings { mode: "block".into(), level: 1, ..Default::default() },
            rules: vec![],
        });
        let names = |r: &Routes| -> Vec<(String, String)> {
            r.objects
                .iter()
                .filter(|o| o["kind"] == "BackendTrafficPolicy" || o["kind"] == "EnvoyExtensionPolicy")
                .map(|o| (o["kind"].as_str().unwrap().to_owned(), o["metadata"]["name"].as_str().unwrap().to_owned()))
                .collect()
        };
        let before = route_objects(&s);
        let deny = HeaderRules {
            response: HeaderSet { set: vec![Header { name: "X-Frame-Options".into(), value: "DENY".into() }], remove: vec![] },
            request: HeaderSet::default(),
        };
        let mut headers = s.clone();
        for d in &mut headers.domains {
            d.headers = deny.clone();
        }
        let mut paths = s.clone();
        for d in &mut paths.domains {
            d.path = "/api".into();
        }
        for (what, changed) in [("header rules", headers), ("a path", paths)] {
            let r = route_objects(&changed);
            assert_eq!(names(&r), names(&before), "{what}");
            // Each targets its family's routes, and only those.
            for o in r.objects.iter().filter(|o| (o["kind"] == "BackendTrafficPolicy" || o["kind"] == "EnvoyExtensionPolicy") && !is_anchor(o)) {
                let name = o["metadata"]["name"].as_str().unwrap();
                let targets: Vec<&str> = o["spec"]["targetRefs"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
                let family: Vec<&str> = r
                    .objects
                    .iter()
                    .filter(|x| x["kind"] == "HTTPRoute" && reaches_service(x))
                    .map(|x| x["metadata"]["name"].as_str().unwrap())
                    .filter(|n| policy_family(n) == name)
                    .collect();
                assert_eq!(targets, family, "{what}: {name}");
                assert!(targets.iter().all(|t| *t == name || (t.starts_with(&format!("{name}-r")) && t.len() == name.len() + 10)));
                if o["kind"] == "EnvoyExtensionPolicy" {
                    let w = system::waf_routes(o["metadata"]["annotations"][WAF_ANNOTATION].as_str().unwrap());
                    assert_eq!(w.len(), targets.len());
                    for (t, w) in targets.iter().zip(&w) {
                        assert_eq!(json!(w.hosts), find(&r, "HTTPRoute", t)["spec"]["hostnames"]);
                    }
                }
            }
            // The SecurityPolicy goes by the route (one filter for every
            // route, whatever their names).
            assert!(r.objects.iter().filter(|o| o["kind"] == "HTTPRoute" && reaches_service(o)).all(|o| {
                let n = o["metadata"]["name"].as_str().unwrap();
                r.objects.iter().any(|x| x["kind"] == "SecurityPolicy" && x["metadata"]["name"] == n)
            }));
        }
        assert_eq!(policy_family("shop-web-https-http-r0a1b2c3d"), "shop-web-https-http");
        assert_eq!(policy_family("shop-web-https-http"), "shop-web-https-http");
        assert_eq!(policy_family("tn--shop-web-http-r0a1b2c3d"), "tn--shop-web-http");
        assert_eq!(policy_family("shop-web-https-http-rzz"), "shop-web-https-http-rzz");
        // Annotations of one route alone (before 0.51.1) still read.
        let one = system::WafRoute { hosts: vec!["a.example.com".into()], ..Default::default() };
        assert_eq!(system::waf_routes(&serde_json::to_string(&one).unwrap()), vec![one.clone()]);
        assert_eq!(system::waf_routes(&serde_json::to_string(&[&one, &one]).unwrap()).len(), 2);
        assert!(system::waf_routes("nonsense").is_empty());
    }

    /// An install older than the agent refuses the WAF's mode override and
    /// the idle rate limit: they're written as it had them, and nothing
    /// else changes.
    #[test]
    fn older_installs_get_the_policies_as_they_had_them() {
        let mut s = spec(vec![domain("shop.example.com", "http", "", false)]);
        s.waf = Some(pyo_proto::Waf {
            settings: pyo_proto::WafSettings {
                mode: "block".into(),
                level: 1,
                ..Default::default()
            },
            rules: vec![],
        });
        let r = route_objects(&s);
        let eep = find(&r, "EnvoyExtensionPolicy", "shop-web-http-http");
        let older = older_form(eep).unwrap();
        let mut want = eep.clone();
        want["spec"]["extProc"][0]["processingMode"] =
            json!({ "request": { "body": "BufferedPartial", "attributes": ["source.address"] } });
        want["metadata"]["annotations"][WAF_ANNOTATION] = json!(serde_json::to_string(
            &system::waf_routes(eep["metadata"]["annotations"][WAF_ANNOTATION].as_str().unwrap())[0]
        )
        .unwrap());
        assert_eq!(older, vec![want]);
        // A family of routes (a domain with a route of its own): one WAF
        // policy per route, each with its own route's WAF.
        s.domains[0].headers = pyo_proto::rules::HeaderRules {
            response: pyo_proto::rules::HeaderSet { set: vec![pyo_proto::rules::Header { name: "X-Frame-Options".into(), value: "DENY".into() }], remove: vec![] },
            request: Default::default(),
        };
        s.domains.push(domain("other.example.com", "http", "", false));
        let r2 = route_objects(&s);
        let eep2 = find(&r2, "EnvoyExtensionPolicy", "shop-web-http-http");
        assert_eq!(eep2["spec"]["targetRefs"].as_array().unwrap().len(), 2);
        let older = older_form(eep2).unwrap();
        assert_eq!(older.len(), 2);
        for o in &older {
            let target = &o["spec"]["targetRefs"];
            assert_eq!(target.as_array().unwrap().len(), 1);
            assert_eq!(target[0]["name"], o["metadata"]["name"]);
            let route = find(&r2, "HTTPRoute", o["metadata"]["name"].as_str().unwrap());
            let w: system::WafRoute = serde_json::from_str(o["metadata"]["annotations"][WAF_ANNOTATION].as_str().unwrap()).unwrap();
            assert_eq!(json!(w.hosts), route["spec"]["hostnames"]);
            assert!(o["spec"]["extProc"][0]["processingMode"].get("allowModeOverride").is_none());
        }
        // Plain HTTP: no message, so the idle rate limit was all there is.
        let btp = find(&r, "BackendTrafficPolicy", "shop-web-http-http");
        assert_eq!(older_form(btp), Some(vec![]));
        // With the message (HTTPS), the message stays.
        let mut https = btp.clone();
        https["spec"]["responseOverride"] = system::firewall_response_override();
        let older = older_form(&https).unwrap();
        assert!(older[0]["spec"].get("rateLimit").is_none());
        assert_eq!(older[0]["spec"]["responseOverride"], system::firewall_response_override());
        // A real rate limit, and the open authorization, have no older form.
        let mut limited = btp.clone();
        limited["spec"]["rateLimit"] = json!({ "type": "Local", "local": { "rules": [] } });
        assert_eq!(older_form(&limited), None);
        assert_eq!(older_form(find(&r, "SecurityPolicy", "shop-web-http-http")), None);
    }

    #[test]
    fn waf_on_routes() {
        use pyo_proto::{Waf, WafCondition, WafRule, WafSettings};
        use system::WafRoute;
        let d = |mode: &str, level: u8, ex: Vec<u32>| WafSettings {
            mode: mode.into(),
            level,
            exceptions: ex,
            ..Default::default()
        };
        let rule = |id: u32| WafRule {
            id,
            name: format!("r{id}"),
            matching: "all".into(),
            conditions: vec![WafCondition {
                field: "path".into(),
                op: "startsWith".into(),
                values: vec!["/wp-admin".into()],
                ..Default::default()
            }],
            action: "block".into(),
        };
        let mut s = spec(vec![
            domain("shop.example.com", "http", "letsencrypt", true),
            domain("www.shop.example.com", "http", "letsencrypt", true),
            domain("admin.example.com", "admin", "letsencrypt", false),
        ]);
        s.waf = Some(Waf {
            settings: d("block", 2, vec![942100]),
            rules: vec![rule(1_000_001)],
        });
        let r = route_objects(&s);
        let eep = find(&r, "EnvoyExtensionPolicy", "shop-web-https-http");
        assert_eq!(eep["spec"]["targetRefs"][0]["kind"], "HTTPRoute");
        assert_eq!(eep["spec"]["extProc"][0], system::waf_ext_proc(true));
        assert_eq!(
            eep["spec"]["extProc"][0]["failOpen"], false,
            "block mode: refused when the WAF is unavailable"
        );
        let on: WafRoute = system::waf_routes(
            eep["metadata"]["annotations"][WAF_ANNOTATION]
                .as_str()
                .unwrap(),
        )
        .remove(0);
        assert!(
            on.hosts.contains(&"shop.example.com".to_owned())
                && on.settings.mode == "block"
                && on.rules.len() == 1
        );
        assert!(
            eep["metadata"]["annotations"][WAF_ANNOTATION]
                .as_str()
                .unwrap()
                .contains(system::WAF_BLOCK_MARK)
        );
        // Log only: passed uninspected when the WAF is unavailable.
        s.waf = Some(Waf {
            settings: d("log", 2, vec![]),
            rules: vec![rule(1_000_001)],
        });
        let r = route_objects(&s);
        let eep = find(&r, "EnvoyExtensionPolicy", "shop-web-https-http");
        assert_eq!(eep["spec"]["extProc"][0], system::waf_ext_proc(false));
        assert_eq!(eep["spec"]["extProc"][0]["failOpen"], true);
        assert!(
            !eep["metadata"]["annotations"][WAF_ANNOTATION]
                .as_str()
                .unwrap()
                .contains(system::WAF_BLOCK_MARK)
        );
        assert!(
            r.objects.iter().any(|o| o["kind"] == "EnvoyExtensionPolicy"
                && o["metadata"]["name"].as_str().unwrap().contains("admin")),
            "every domain of the service"
        );
        assert!(
            !r.objects.iter().any(|o| o["kind"] == "EnvoyExtensionPolicy"
                && o["metadata"]["name"] == "shop-web-redirect")
        );
        // Off (custom rules or not), or no WAF: no policies, so the service's
        // routes never wait on the engine.
        s.waf = Some(Waf {
            settings: d("off", 1, vec![]),
            rules: vec![rule(1_000_001)],
        });
        assert!(
            !route_objects(&s)
                .objects
                .iter()
                .any(|o| o["kind"] == "EnvoyExtensionPolicy")
        );
        s.waf = Some(Waf {
            settings: d("off", 1, vec![]),
            ..Default::default()
        });
        assert!(
            !route_objects(&s)
                .objects
                .iter()
                .any(|o| o["kind"] == "EnvoyExtensionPolicy")
        );
        s.waf = None;
        assert!(
            !route_objects(&s)
                .objects
                .iter()
                .any(|o| o["kind"] == "EnvoyExtensionPolicy")
        );
        // Its settings: each distinct combination once.
        let route = |h: &str, set: WafSettings, rules: Vec<WafRule>| WafRoute {
            hosts: vec![h.to_owned()],
            path: String::new(),
            settings: set,
            rules,
        };
        let cfg = system::waf_config(&[
            route(
                "a.example.com",
                d("block", 1, vec![]),
                vec![rule(1_000_001)],
            ),
            route(
                "b.example.com",
                d("block", 1, vec![]),
                vec![rule(1_000_001)],
            ),
            route("c.example.com", d("log", 3, vec![941100]), vec![]),
            route("d.example.com", d("off", 1, vec![]), vec![rule(1_000_002)]),
        ]);
        assert_eq!(cfg["sets"].as_object().unwrap().len(), 2);
        assert_eq!(cfg["hosts"]["a.example.com"], cfg["hosts"]["b.example.com"]);
        assert_eq!(
            cfg["sets"][cfg["hosts"]["c.example.com"].as_str().unwrap()],
            json!({ "engine": "DetectionOnly", "level": 3, "exceptions": [941100], "threshold": 0 })
        );
        assert!(
            cfg["hosts"].get("d.example.com").is_none(),
            "no OWASP rules"
        );
        assert_eq!(cfg["lists"].as_object().unwrap().len(), 2);
        assert_eq!(
            cfg["hostRules"]["a.example.com"],
            cfg["hostRules"]["b.example.com"]
        );
        assert_eq!(
            cfg["lists"][cfg["hostRules"]["d.example.com"].as_str().unwrap()][0]["id"],
            1_000_002
        );
        assert!(cfg["hostRules"].get("c.example.com").is_none());
        // The threshold is part of the set.
        let mut b = d("block", 1, vec![]);
        b.threshold = 20;
        let cfg = system::waf_config(&[
            route("b.example.com", b, vec![]),
            route("c.example.com", d("block", 1, vec![]), vec![]),
        ]);
        assert_ne!(cfg["hosts"]["b.example.com"], cfg["hosts"]["c.example.com"]);
        assert_eq!(
            cfg["sets"][cfg["hosts"]["b.example.com"].as_str().unwrap()]["threshold"],
            20
        );
        // One copy per proxy server, and only ever the local one.
        let ds = system::waf_daemonset("img", "g");
        assert_eq!(
            ds["spec"]["template"]["spec"]["affinity"],
            system::envoy_proxy("g", true)["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["pod"]
                ["affinity"]
        );
        assert_eq!(
            ds["spec"]["updateStrategy"]["rollingUpdate"],
            json!({ "maxSurge": 1, "maxUnavailable": 0 })
        );
        assert_eq!(
            system::waf_service()["spec"]["internalTrafficPolicy"],
            "Local"
        );
    }

    #[test]
    fn public_traffic_places_and_publishes_the_proxies() {
        // What the API last said wins; before it has, the proxies stay as
        // they are; a new cluster's are published.
        assert!(!wanted_public(Some(false), Some(true)));
        assert!(wanted_public(Some(true), Some(false)));
        assert!(!wanted_public(None, Some(false)));
        assert!(wanted_public(None, None));
        // On: a LoadBalancer Service, so ServiceLB publishes them; off: only
        // inside the cluster. Either way, on every server but build-only ones.
        for on in [true, false] {
            let p = system::envoy_proxy("g", on);
            let k = &p["spec"]["provider"]["kubernetes"];
            assert_eq!(
                k["envoyService"]["type"],
                if on { "LoadBalancer" } else { "ClusterIP" }
            );
            assert_eq!(system::envoy_proxy_public(&p["spec"]), on);
            assert_eq!(
                k["envoyDaemonSet"]["pod"]["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
                    ["nodeSelectorTerms"],
                json!([{ "matchExpressions": [{ "key": pyo_proto::BUILDER_NODE_LABEL, "operator": "NotIn", "values": ["true"] }] }])
            );
            // GPU servers kept for GPU work still run one.
            assert_eq!(
                k["envoyDaemonSet"]["pod"]["tolerations"],
                json!([pyo_proto::gpu_toleration()])
            );
        }
    }

    #[test]
    fn a_domain_on_a_missing_port_is_skipped() {
        let r = route_objects(&spec(vec![domain(
            "x.example.com",
            "nope",
            "letsencrypt",
            true,
        )]));
        assert!(r.objects.is_empty());
    }

    #[test]
    fn names_stay_dns_safe_and_stable() {
        assert_eq!(host_hash("shop.example.com"), host_hash("shop.example.com"));
        assert_ne!(host_hash("a.example.com"), host_hash("b.example.com"));
        let s = tls_secret(&spec(vec![]), "shop.example.com");
        assert!(s.starts_with("pyo-tls-shop-web-") && s.len() <= 63, "{s}");
    }

    /// Garbage collection takes a service's objects only when nothing is
    /// behind them: no workload, no rollout under way, and none of them new.
    #[test]
    fn orphans_have_no_workload_no_rollout_and_are_not_new() {
        let now = 1_000_000;
        let found: BTreeMap<String, i64> = [
            ("svc_live", now - 3600),
            ("svc_gone", now - 3600),
            ("svc_deploying", now - 3600),
            ("svc_new", now - 60),
            ("svc_edge", now - ORPHAN_AFTER_SECS),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let live = ["svc_live".to_owned()].into();
        let gone = orphans(
            &found,
            &live,
            |id| id == "svc_deploying",
            now,
            ORPHAN_AFTER_SECS,
        );
        assert_eq!(gone, ["svc_edge", "svc_gone"]);
        // An object without a creation time never counts as old.
        let found: BTreeMap<String, i64> = [("svc_x".to_owned(), i64::MAX)].into();
        assert!(orphans(&found, &Default::default(), |_| false, now, 0).is_empty());
    }

    #[test]
    fn deploying_lasts_as_long_as_its_rollouts() {
        let d = crate::Deploying::default();
        let a = d.start("svc_1");
        let b = d.start("svc_1");
        assert!(d.contains("svc_1") && !d.contains("svc_2"));
        drop(a);
        assert!(d.contains("svc_1"), "a second rollout still runs");
        drop(b);
        assert!(!d.contains("svc_1"));
    }

    /// Against a throwaway cluster (1.30+) with the Gateway API's and Envoy
    /// Gateway's CRDs, as the agent's own ServiceAccount: a service's
    /// firewall and WAF policies are admitted on the route they're named
    /// after, and refused on another route or (a WAF policy) without the
    /// service's WAF.
    ///
    /// PYO_TEST_KUBECONFIG=<throwaway kubeconfig> cargo test -p pyo-agent -- --ignored service_policies_against
    #[tokio::test]
    #[ignore = "needs a throwaway Kubernetes API server"]
    async fn service_policies_against_a_cluster() {
        use k8s_openapi::api::{
            authentication::v1::TokenRequest,
            core::v1::{Namespace, ServiceAccount},
        };
        use kube::api::PostParams;
        use pyo_proto::{Waf, WafSettings, firewall::FirewallRule, rbac};
        let Ok(path) = std::env::var("PYO_TEST_KUBECONFIG") else {
            panic!("set PYO_TEST_KUBECONFIG to a throwaway cluster's kubeconfig")
        };
        let kc = kube::config::Kubeconfig::read_from(&path).unwrap();
        let config = kube::Config::from_custom_kubeconfig(kc, &Default::default())
            .await
            .unwrap();
        let admin = Client::try_from(config.clone()).unwrap();
        let _ = Api::<Namespace>::all(admin.clone())
            .create(
                &PostParams::default(),
                &serde_json::from_value(json!({ "metadata": { "name": GATEWAY_NS } })).unwrap(),
            )
            .await;
        let db = system::DbImages {
            controller: "c".into(),
            kv: "k".into(),
            postgres: ["p16".into(), "p17".into(), "p18".into()],
            mysql_operator: "mo".into(),
            mysql_backup: "mb".into(),
        };
        let install = rbac::InstallParts::new(
            false,
            true,
            system::WAF_IMAGE_DEFAULT,
            system::GEOIP_IMAGE_DEFAULT,
            &db,
        );
        let pp = PatchParams::apply("pyo-test").force();
        for o in install
            .access
            .iter()
            .chain(install.admission.iter())
            .filter(|o| o["kind"] != "HelmChart")
        {
            let r = pyo_proto::bundles::ObjectRef::of(o);
            crate::bundles::api_for(&admin, &r)
                .patch(&r.name, &pp, &Patch::Apply(o))
                .await
                .unwrap_or_else(|e| panic!("{}: {e}", r.name));
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        let token = Api::<ServiceAccount>::namespaced(admin.clone(), rbac::NS)
            .create_token_request(
                rbac::SA,
                &PostParams::default(),
                &serde_json::from_value::<TokenRequest>(
                    json!({ "spec": { "audiences": [], "expirationSeconds": 3600 } }),
                )
                .unwrap(),
            )
            .await
            .unwrap()
            .status
            .unwrap()
            .token
            .unwrap();
        let mut sa_config = config.clone();
        sa_config.auth_info = kube::config::AuthInfo {
            token: Some(token.into()),
            ..Default::default()
        };
        let sa = Client::try_from(sa_config).unwrap();

        let mut s = spec(vec![domain("shop.example.com", "http", "", false)]);
        let limit = |id: &str, operator: &str, sources: &[&str], per: &str| FirewallRule {
            id: id.into(),
            action: "rateLimit".into(),
            operator: operator.into(),
            sources: sources.iter().map(|x| x.to_string()).collect(),
            limit: Some(pyo_proto::firewall::RateLimit {
                requests: 10,
                per: per.into(),
            }),
        };
        s.firewall = Some(Firewall {
            rules: vec![
                FirewallRule {
                    id: "fwr_x".into(),
                    action: "block".into(),
                    operator: "notIn".into(),
                    sources: vec!["203.0.113.0/24".into()],
                    limit: None,
                },
                limit("fwr_a", "in", &[], "minute"),
                limit("fwr_b", "notIn", &["10.0.0.0/8"], "second"),
                limit(
                    "fwr_c",
                    "in",
                    &["198.51.100.0/24", "2001:db8::/32"],
                    "minute",
                ),
            ],
            ..Default::default()
        });
        s.waf = Some(Waf {
            settings: WafSettings {
                mode: "block".into(),
                level: 1,
                ..Default::default()
            },
            rules: vec![],
        });
        let r = route_objects(&s);
        let apply = |o: Value| {
            let sa = sa.clone();
            async move {
                let kind = o["kind"].as_str().unwrap().to_owned();
                let name = o["metadata"]["name"].as_str().unwrap().to_owned();
                api_of(&sa, &kind)
                    .patch(
                        &name,
                        &PatchParams::apply(MANAGER).force(),
                        &Patch::Apply(&o),
                    )
                    .await
            }
        };
        for kind in ["SecurityPolicy", "EnvoyExtensionPolicy"] {
            let own = find(&r, kind, "shop-web-http-http").clone();
            apply(own.clone())
                .await
                .unwrap_or_else(|e| panic!("{kind} on its own route: {e}"));
            // Aimed at another service's route.
            let mut other = own.clone();
            other["spec"]["targetRefs"][0]["name"] = json!("other-web-http-http");
            assert!(apply(other).await.is_err(), "{kind} on another route");
            // Its name, but two routes.
            let mut two = own.clone();
            two["spec"]["targetRefs"] = json!([own["spec"]["targetRefs"][0], { "group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "name": "other-web-http-http" }]);
            assert!(apply(two).await.is_err(), "{kind} on two routes");
            api_of(&sa, kind)
                .delete("shop-web-http-http", &Default::default())
                .await
                .unwrap();
        }
        // Behind Cloudflare: Let's Encrypt's rule and the CDN check on its
        // routes, and its HTTPS client policy, trusting only narrow ranges.
        let mut b = spec(vec![domain(
            "shop.example.com",
            "http",
            "letsencrypt",
            false,
        )]);
        b.firewall = Some(Firewall {
            behind: Some("cloudflare".into()),
            presets: [(
                "cloudflare".to_owned(),
                vec!["173.245.48.0/20".to_owned(), "2400:cb00::/32".to_owned()],
            )]
            .into(),
            ..Default::default()
        });
        let br = route_objects(&b);
        for name in ["shop-web-https-http", "shop-web-http-http"] {
            apply(find(&br, "SecurityPolicy", name).clone())
                .await
                .unwrap_or_else(|e| panic!("behind Cloudflare, {name}: {e}"));
            api_of(&sa, "SecurityPolicy")
                .delete(name, &Default::default())
                .await
                .unwrap();
        }
        let mut cel = find(&br, "SecurityPolicy", "shop-web-https-http").clone();
        cel["spec"]["authorization"]["rules"][1]["cel"] = json!("true");
        assert!(apply(cel).await.is_err(), "another CEL rule");
        let ctp = find(&br, "ClientTrafficPolicy", "shop-web-cdn").clone();
        apply(ctp.clone())
            .await
            .unwrap_or_else(|e| panic!("the CDN's client policy: {e}"));
        let tampered: [(&str, Value); 6] = [
            (
                "trust everyone",
                json!({ "xForwardedFor": { "trustedCIDRs": ["0.0.0.0/0"] } }),
            ),
            (
                "too wide",
                json!({ "xForwardedFor": { "trustedCIDRs": ["100.0.0.0/7"] } }),
            ),
            (
                "too wide (IPv6)",
                json!({ "xForwardedFor": { "trustedCIDRs": ["2000::/3"] } }),
            ),
            (
                "a hop count",
                json!({ "xForwardedFor": { "numTrustedHops": 1 } }),
            ),
            (
                "a custom header",
                json!({ "customHeader": { "name": "CF-Connecting-IP" } }),
            ),
            (
                "no ranges",
                json!({ "xForwardedFor": { "trustedCIDRs": [] } }),
            ),
        ];
        for (what, detection) in tampered {
            let mut t = ctp.clone();
            t["spec"]["clientIPDetection"] = detection;
            assert!(apply(t).await.is_err(), "{what}");
        }
        let mut other = ctp.clone();
        other["spec"]["targetRefs"][0]["name"] = json!("other-web");
        assert!(apply(other).await.is_err(), "another service's Gateway");
        let mut everywhere = ctp.clone();
        everywhere["spec"]["targetRefs"][0]
            .as_object_mut()
            .unwrap()
            .remove("sectionName");
        assert!(apply(everywhere).await.is_err(), "the whole Gateway");
        let mut no_pull = ctp.clone();
        no_pull["spec"]["connection"]["bufferLimit"] = json!("1Gi");
        assert!(apply(no_pull).await.is_err(), "other settings");
        let mut keeps_all = ctp.clone();
        keeps_all["spec"]["headers"] = system::visitor_headers(&system::CDN_VISITOR_HEADERS);
        assert!(apply(keeps_all).await.is_err(), "another CDN's headers kept");
        let mut no_headers = ctp.clone();
        no_headers["spec"].as_object_mut().unwrap().remove("headers");
        assert!(apply(no_headers).await.is_err(), "client headers kept");
        let mut adds = ctp.clone();
        adds["spec"]["headers"]["earlyRequestHeaders"]["add"] =
            json!([{ "name": "cf-connecting-ip", "value": "203.0.113.7" }]);
        assert!(apply(adds).await.is_err(), "a header added");
        api_of(&sa, "ClientTrafficPolicy")
            .delete("shop-web-cdn", &Default::default())
            .await
            .unwrap();

        // A traffic split's routes and Backends.
        let mut two = s.clone();
        two.split = serde_json::from_value(json!({
            "service": { "serviceId": "svc_new", "name": "web-new", "namespace": "shop", "workloadKind": "Deployment" },
            "percent": 10, "ports": two.ports,
        }))
        .unwrap();
        for o in route_objects(&two).objects.into_iter().filter(|o| matches!(o["kind"].as_str(), Some("HTTPRoute" | "Backend" | "BackendTrafficPolicy"))) {
            let what = o["metadata"]["name"].clone();
            apply(o).await.unwrap_or_else(|e| panic!("a traffic split's {what}: {e}"));
        }

        // Rate limits: the service's, but nothing else in them.
        // Its plain HTTP route has no message: as an HTTPS route has it.
        let mut btp = find(&r, "BackendTrafficPolicy", "shop-web-http-http").clone();
        btp["spec"]["responseOverride"] = system::firewall_response_override();
        apply(btp.clone())
            .await
            .unwrap_or_else(|e| panic!("rate limits: {e}"));
        let mut hourly = btp.clone();
        hourly["spec"]["rateLimit"]["local"]["rules"][0]["limit"]["unit"] = json!("Hour");
        assert!(apply(hourly).await.is_err(), "another unit");
        // Its family's split routes, but never another's route.
        let mut split = btp.clone();
        split["spec"]["targetRefs"] = json!([
            { "group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "name": "shop-web-http-http" },
            { "group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "name": "shop-web-http-http-r0a1b2c3d" },
        ]);
        apply(split.clone())
            .await
            .unwrap_or_else(|e| panic!("its split routes: {e}"));
        let mut theirs = split.clone();
        theirs["spec"]["targetRefs"][1]["name"] = json!("shop-web-http-http-other");
        assert!(apply(theirs).await.is_err(), "another route");
        // A traffic split's visitors by their address, and no other way.
        let mut by_visitor = btp.clone();
        by_visitor["spec"]["loadBalancer"] = system::by_visitor();
        apply(by_visitor.clone())
            .await
            .unwrap_or_else(|e| panic!("a traffic split: {e}"));
        by_visitor["spec"]["loadBalancer"] = json!({ "type": "Random" });
        assert!(apply(by_visitor).await.is_err(), "another load balancer");
        // The idle rate limit, exactly: no other count for every client.
        let mut idle = btp.clone();
        idle["spec"]["rateLimit"] = pyo_proto::firewall::idle_rate_limit();
        apply(idle.clone())
            .await
            .unwrap_or_else(|e| panic!("the idle rate limit: {e}"));
        let mut low = idle.clone();
        low["spec"]["rateLimit"]["local"]["rules"][0]["limit"]["requests"] = json!(10);
        assert!(apply(low).await.is_err(), "one count for every client, reachable");
        let mut headers_on = idle.clone();
        headers_on["spec"]["rateLimit"]["local"]["rules"][0]
            .as_object_mut()
            .unwrap()
            .remove("xRateLimitHeaders");
        assert!(apply(headers_on).await.is_err(), "the idle limit's headers");
        let mut header = btp.clone();
        header["spec"]["rateLimit"]["local"]["rules"][0]["clientSelectors"] =
            json!([{ "headers": [{ "name": "x", "type": "Distinct" }] }]);
        assert!(apply(header).await.is_err(), "another selector");
        let mut message = btp.clone();
        message["spec"]["responseOverride"][0]["response"]["body"]["inline"] =
            json!("<script>…</script>");
        assert!(apply(message).await.is_err(), "another message");
        let mut upstream = btp.clone();
        upstream["spec"]["responseOverride"][0]["source"] = json!("All");
        assert!(
            apply(upstream).await.is_err(),
            "the service's own responses"
        );
        let mut only_message = btp.clone();
        only_message["spec"]
            .as_object_mut()
            .unwrap()
            .remove("rateLimit");
        apply(only_message.clone())
            .await
            .unwrap_or_else(|e| panic!("the message alone: {e}"));
        only_message["spec"]
            .as_object_mut()
            .unwrap()
            .remove("responseOverride");
        assert!(apply(only_message).await.is_err(), "neither");
        api_of(&sa, "BackendTrafficPolicy")
            .delete("shop-web-http-http", &Default::default())
            .await
            .unwrap();
        let mut bare = find(&r, "EnvoyExtensionPolicy", "shop-web-http-http").clone();
        bare["metadata"]["annotations"] = json!({});
        assert!(
            apply(bare).await.is_err(),
            "a WAF policy without the service's WAF"
        );
    }

    /// The e2e leftovers on a cluster: a deleted service's routes, Backend
    /// and certificate (with its Secret) go; a live service's and a
    /// deploying one's stay. Needs a throwaway cluster with Envoy Gateway's
    /// and cert-manager's CRDs (cluster-admin):
    /// KUBECONFIG=… cargo test -p pyo-agent -- --ignored gateway::tests::collects
    #[tokio::test]
    #[ignore = "needs a throwaway Kubernetes API server"]
    async fn collects_a_deleted_services_leftovers_on_a_cluster() {
        use k8s_openapi::api::{apps::v1::Deployment, core::v1::Namespace};
        use kube::api::PostParams;
        let client = Client::try_default().await.unwrap();
        let _ = Api::<Namespace>::all(client.clone())
            .create(
                &PostParams::default(),
                &serde_json::from_value(json!({ "metadata": { "name": GATEWAY_NS } })).unwrap(),
            )
            .await;
        let _ = Api::<Namespace>::all(client.clone())
            .create(
                &PostParams::default(),
                &serde_json::from_value(json!({ "metadata": { "name": "pyo-t-gc" } })).unwrap(),
            )
            .await;
        let deployment: Deployment = serde_json::from_value(json!({
            "metadata": { "name": "web", "labels": { SERVICE_LABEL: "svc_t_live" } },
            "spec": { "replicas": 0, "selector": { "matchLabels": { SERVICE_LABEL: "svc_t_live" } }, "template": {
                "metadata": { "labels": { SERVICE_LABEL: "svc_t_live" } }, "spec": { "containers": [{ "name": "web", "image": "busybox:musl" }] } } },
        }))
        .unwrap();
        let _ = Api::<Deployment>::namespaced(client.clone(), "pyo-t-gc")
            .create(&PostParams::default(), &deployment)
            .await;
        let secrets: Api<Secret> = Api::namespaced(client.clone(), GATEWAY_NS);
        for id in ["svc_t_live", "svc_t_gone", "svc_t_deploying"] {
            let name = format!("{TLS_SECRET_PREFIX}t-{}", id.replace('_', "-"));
            let meta = json!({ "name": name, "namespace": GATEWAY_NS, "labels": { "app.kubernetes.io/managed-by": MANAGER, SERVICE_LABEL: id } });
            for o in [
                json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "Backend", "metadata": meta, "spec": { "endpoints": [{ "fqdn": { "hostname": "web.pyo-t-gc.svc.cluster.local", "port": 80 } }] } }),
                json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": meta, "spec": { "parentRefs": [{ "name": HTTP_GATEWAY }], "rules": [{ "backendRefs": [{ "group": "gateway.envoyproxy.io", "kind": "Backend", "name": name }] }] } }),
                json!({ "apiVersion": "cert-manager.io/v1", "kind": "Certificate", "metadata": meta, "spec": { "secretName": name, "dnsNames": ["t.example.com"], "issuerRef": { "name": "pyo-selfsigned", "kind": "ClusterIssuer" } } }),
            ] {
                let kind = o["kind"].as_str().unwrap().to_owned();
                api_of(&client, &kind)
                    .patch(&name, &pp(), &Patch::Apply(&o))
                    .await
                    .unwrap_or_else(|e| panic!("{kind}: {e}"));
            }
            let secret = json!({ "apiVersion": "v1", "kind": "Secret", "type": "kubernetes.io/tls", "metadata": { "name": name, "namespace": GATEWAY_NS },
                "stringData": { "tls.crt": "", "tls.key": "" } });
            secrets
                .patch(&name, &pp(), &Patch::Apply(&secret))
                .await
                .unwrap();
        }
        let deploying = crate::Deploying::default();
        let _rollout = deploying.start("svc_t_deploying");
        // New objects aren't collected with the usual age.
        assert!(
            collect_older_than(&client, &deploying, ORPHAN_AFTER_SECS)
                .await
                .unwrap()
                .iter()
                .all(|id| !id.starts_with("svc_t_"))
        );
        let gone = collect_older_than(&client, &deploying, 0).await.unwrap();
        assert!(
            gone.contains(&"svc_t_gone".to_owned())
                && !gone
                    .iter()
                    .any(|id| id == "svc_t_live" || id == "svc_t_deploying"),
            "{gone:?}"
        );
        let left = |kind: &str, id: &str| {
            let api = api_of(&client, kind);
            let name = format!("{TLS_SECRET_PREFIX}t-{}", id.replace('_', "-"));
            async move { api.get_opt(&name).await.unwrap().is_some() }
        };
        for kind in ["Backend", "HTTPRoute", "Certificate"] {
            assert!(!left(kind, "svc_t_gone").await, "{kind}");
            assert!(
                left(kind, "svc_t_live").await && left(kind, "svc_t_deploying").await,
                "{kind}"
            );
        }
        assert!(
            secrets
                .get_opt("pyo-tls-t-svc-t-gone")
                .await
                .unwrap()
                .is_none(),
            "its certificate's Secret"
        );
        assert!(
            secrets
                .get_opt("pyo-tls-t-svc-t-live")
                .await
                .unwrap()
                .is_some()
        );
        drop(_rollout);
        // The workload going makes the live one's leftovers too.
        Api::<Deployment>::namespaced(client.clone(), "pyo-t-gc")
            .delete("web", &DeleteParams::default())
            .await
            .unwrap();
        let gone = collect_older_than(&client, &deploying, 0).await.unwrap();
        assert!(
            gone.contains(&"svc_t_live".to_owned()) && gone.contains(&"svc_t_deploying".to_owned()),
            "{gone:?}"
        );
        let _ = Api::<k8s_openapi::api::core::v1::Namespace>::all(client.clone())
            .delete("pyo-t-gc", &DeleteParams::default())
            .await;
    }

    /// A domain switched from a cert-manager certificate to an uploaded
    /// one (the same Secret name): the Certificate and the Secret it owns go
    /// first, so the uploaded Secret isn't taken with them. Needs a
    /// throwaway cluster with cert-manager and Pyo's issuers:
    /// KUBECONFIG=… cargo test -p pyo-agent -- --ignored gateway::tests::retires
    /// An uploaded certificate taking a cert-manager certificate's Secret
    /// name: the Certificate goes, the Secret never does, and the upload
    /// is written over it.
    #[tokio::test]
    async fn an_upload_takes_a_certificates_secret_without_a_gap() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let name = format!("{TLS_SECRET_PREFIX}t-gap");
        let cert = format!("apis/cert-manager.io/v1/namespaces/{GATEWAY_NS}/certificates/{name}");
        let secret = format!("api/v1/namespaces/{GATEWAY_NS}/secrets/{name}");
        kube.put(&cert, json!({ "apiVersion": "cert-manager.io/v1", "kind": "Certificate", "spec": { "secretName": name } }));
        kube.put(&secret, json!({ "apiVersion": "v1", "kind": "Secret", "type": "kubernetes.io/tls", "data": { "tls.crt": "bGU=", "tls.key": "bGU=" } }));
        retire_certificate(&client, &name).await.unwrap();
        assert!(kube.get(&cert).is_none(), "the Certificate goes");
        assert!(kube.get(&secret).is_some(), "the listener's Secret stays");
        // Nothing to retire: fine.
        retire_certificate(&client, "pyo-tls-t-none").await.unwrap();
    }

    fn request_path(name: &str) -> String {
        format!("apis/cert-manager.io/v1/namespaces/{GATEWAY_NS}/certificaterequests/{name}")
    }

    /// A CertificateRequest as cert-manager makes it: its annotations name
    /// its Certificate and the Secret with its private key.
    fn request_of(cert: &str, key: &str) -> Value {
        json!({ "apiVersion": "cert-manager.io/v1", "kind": "CertificateRequest",
            "metadata": { "annotations": { REQUEST_CERTIFICATE: cert, REQUEST_KEY_SECRET: key } },
            "spec": { "issuerRef": { "name": "pyo-letsencrypt", "kind": "ClusterIssuer" } } })
    }

    /// A Certificate retired while cert-manager was still issuing it: its
    /// request goes with it (Kubernetes then collects the Order and the
    /// solver), and so does the Secret with the request's private key. The
    /// listener's Secret stays, and everything of another certificate.
    #[tokio::test]
    async fn a_retired_certificates_requests_go_with_it() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let name = format!("{TLS_SECRET_PREFIX}t-pending");
        let other = format!("{TLS_SECRET_PREFIX}t-other");
        let (key, other_key) = (format!("{name}-x7k2p"), format!("{other}-m4q9z"));
        let cert = format!("apis/cert-manager.io/v1/namespaces/{GATEWAY_NS}/certificates/{name}");
        let secret = |n: &str| format!("api/v1/namespaces/{GATEWAY_NS}/secrets/{n}");
        kube.put(&cert, json!({ "apiVersion": "cert-manager.io/v1", "kind": "Certificate", "spec": { "secretName": name } }));
        for n in [&name, &key, &other, &other_key] {
            kube.put(&secret(n), json!({ "apiVersion": "v1", "kind": "Secret", "data": { "tls.key": "bGU=" } }));
        }
        let request = request_path(&format!("{name}-1"));
        let other_request = request_path(&format!("{other}-1"));
        kube.put(&request, request_of(&name, &key));
        kube.put(&other_request, request_of(&other, &other_key));
        retire_certificate(&client, &name).await.unwrap();
        assert!(kube.get(&cert).is_none(), "the Certificate goes");
        assert!(kube.get(&request).is_none(), "its request goes");
        assert!(kube.get(&secret(&key)).is_none(), "the request's key goes");
        assert!(kube.get(&secret(&name)).is_some(), "the listener's Secret stays");
        assert!(kube.get(&other_request).is_some(), "another certificate's request stays");
        assert!(kube.get(&secret(&other)).is_some() && kube.get(&secret(&other_key)).is_some());
    }

    /// A Certificate an earlier deploy retired, when its requests stayed
    /// behind: the next deploy removes them. Whatever a request names as
    /// its key's Secret, the listener's Secret stays.
    #[tokio::test]
    async fn requests_an_earlier_retire_left_go_at_the_next() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let name = format!("{TLS_SECRET_PREFIX}t-left");
        let secret = format!("api/v1/namespaces/{GATEWAY_NS}/secrets/{name}");
        kube.put(&secret, json!({ "apiVersion": "v1", "kind": "Secret", "type": "kubernetes.io/tls", "data": { "tls.crt": "bGU=", "tls.key": "bGU=" } }));
        let pending = request_path(&format!("{name}-1"));
        let odd = request_path(&format!("{name}-2"));
        kube.put(&pending, request_of(&name, &format!("{name}-x7k2p")));
        kube.put(&odd, request_of(&name, &name));
        retire_certificate(&client, &name).await.unwrap();
        assert!(kube.get(&pending).is_none(), "the request left behind goes");
        assert!(kube.get(&odd).is_none());
        assert!(kube.get(&secret).is_some(), "the uploaded certificate's Secret stays");
    }

    /// An install whose roles don't reach CertificateRequests yet (until a
    /// refresh or the cluster's connect command): the Certificate is
    /// retired as before, its request stays, and the upload goes on.
    #[tokio::test]
    async fn an_older_install_retires_a_certificate_and_leaves_its_requests() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        kube.forbid("certificaterequests");
        let name = format!("{TLS_SECRET_PREFIX}t-older");
        let cert = format!("apis/cert-manager.io/v1/namespaces/{GATEWAY_NS}/certificates/{name}");
        let secret = format!("api/v1/namespaces/{GATEWAY_NS}/secrets/{name}");
        let request = request_path(&format!("{name}-1"));
        kube.put(&cert, json!({ "apiVersion": "cert-manager.io/v1", "kind": "Certificate", "spec": { "secretName": name } }));
        kube.put(&secret, json!({ "apiVersion": "v1", "kind": "Secret", "type": "kubernetes.io/tls", "data": { "tls.crt": "bGU=", "tls.key": "bGU=" } }));
        kube.put(&request, request_of(&name, &format!("{name}-x7k2p")));
        retire_certificate(&client, &name).await.unwrap();
        assert!(kube.get(&cert).is_none(), "the Certificate goes");
        assert!(kube.get(&secret).is_some(), "the listener's Secret stays");
        assert!(kube.get(&request).is_some(), "its request waits for the install");
        // The Certificate already gone: still fine.
        retire_certificate(&client, &name).await.unwrap();
    }

    fn accepted() -> Value {
        json!({ "parents": [{ "parentRef": { "name": "shop-web" }, "conditions": [
            { "type": "Accepted", "status": "True" }, { "type": "ResolvedRefs", "status": "True" } ] }] })
    }

    #[test]
    fn a_route_is_taken_when_every_parent_accepts_it() {
        assert!(route_accepted(&json!({ "status": accepted() })));
        assert!(!route_accepted(&json!({})), "no status yet");
        assert!(!route_accepted(&json!({ "status": { "parents": [] } })));
        let mut half = accepted();
        half["parents"][0]["conditions"][1]["status"] = json!("False");
        assert!(!route_accepted(&json!({ "status": half })), "a reference not resolved");
        let mut two = accepted();
        two["parents"].as_array_mut().unwrap().push(json!({ "conditions": [{ "type": "Accepted", "status": "True" }] }));
        assert!(!route_accepted(&json!({ "status": two })), "one parent without ResolvedRefs");
    }

    fn route_path(name: &str) -> String {
        format!("apis/gateway.networking.k8s.io/v1/namespaces/{GATEWAY_NS}/httproutes/{name}")
    }

    /// A domain moving to the tunnel gets a route of another name: the old
    /// one serves until Envoy Gateway took the new one, then goes.
    #[tokio::test]
    async fn a_renamed_route_goes_only_once_the_new_one_is_taken() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let old = route_path("shop-web-https-http");
        kube.put(&old, json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute",
            "metadata": { "labels": { SERVICE_LABEL: "svc_web" } }, "spec": {}, "status": accepted() }));
        let mut s = spec(vec![domain("shop.example.com", "http", "letsencrypt", false)]);
        s.domains[0].tunnel = pyo_proto::TUNNEL_SWITCHING.into();
        let new = route_path("shop-web-switching-plain-http");
        // Every route the service now has (the switching one, its anchor,
        // plain HTTP): Envoy Gateway takes them a moment after they're
        // written.
        let routes: Vec<String> = route_objects(&s)
            .objects
            .iter()
            .filter(|o| o["kind"] == "HTTPRoute")
            .map(|o| route_path(o["metadata"]["name"].as_str().unwrap()))
            .collect();
        assert!(routes.contains(&new) && routes.len() > 1, "{routes:?}");
        let k = kube.clone();
        let o = old.clone();
        let gateway = tokio::spawn(async move {
            while routes.iter().any(|n| k.get(n).is_none()) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            let old_there = k.get(&o).is_some();
            for n in &routes {
                let mut r = k.get(n).unwrap();
                r["status"] = accepted();
                k.put(n, r);
            }
            old_there
        });
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let notes = apply(&client, &pyo, &s).await.expect("the routes");
        assert!(gateway.await.unwrap(), "the old route served until the new one was taken");
        assert!(notes.is_empty(), "{notes:?}");
        assert!(kube.get(&new).is_some());
        assert!(kube.get(&old).is_none(), "then it goes");
    }

    /// The new route never taken (Envoy Gateway down, or refusing it): the
    /// old one keeps answering, and it's said.
    #[tokio::test]
    async fn the_old_route_stays_while_the_new_one_isnt_taken() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let old = route_path("shop-web-https-http");
        kube.put(&old, json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute",
            "metadata": { "labels": { SERVICE_LABEL: "svc_web" } }, "spec": {}, "status": accepted() }));
        let mut s = spec(vec![domain("shop.example.com", "http", "letsencrypt", false)]);
        s.domains[0].tunnel = pyo_proto::TUNNEL_SWITCHING.into();
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let notes = apply(&client, &pyo, &s).await.expect("the routes");
        assert_eq!(notes, [ROUTES_WAITING]);
        assert!(kube.get(&old).is_some(), "the old route keeps answering");
        assert!(kube.get(&route_path("shop-web-switching-plain-http")).is_some());
        assert!(!ROUTES_WAITING.contains(';'));
    }

    /// No status on the old routes (nothing writes it): nothing waits.
    #[tokio::test]
    async fn without_envoy_gateways_status_nothing_waits() {
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let old = route_path("shop-web-https-http");
        kube.put(&old, json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute",
            "metadata": { "labels": { SERVICE_LABEL: "svc_web" } }, "spec": {} }));
        let mut s = spec(vec![domain("shop.example.com", "http", "letsencrypt", false)]);
        s.domains[0].tunnel = pyo_proto::TUNNEL_SWITCHING.into();
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let start = std::time::Instant::now();
        let notes = apply(&client, &pyo, &s).await.expect("the routes");
        assert!(notes.is_empty(), "{notes:?}");
        assert!(start.elapsed() < ROUTES_TAKEN_WAIT);
        assert!(kube.get(&old).is_none());
    }

    #[tokio::test]
    #[ignore = "needs a throwaway Kubernetes API server"]
    async fn retires_a_certificate_before_an_upload_takes_its_name_on_a_cluster() {
        let client = Client::try_default().await.unwrap();
        let name = format!("{TLS_SECRET_PREFIX}t-upload");
        let cert = json!({ "apiVersion": "cert-manager.io/v1", "kind": "Certificate", "metadata": { "name": name, "namespace": GATEWAY_NS },
            "spec": { "secretName": name, "dnsNames": ["upload.example.com"], "issuerRef": { "name": "pyo-selfsigned", "kind": "ClusterIssuer" } } });
        api_of(&client, "Certificate")
            .patch(&name, &pp(), &Patch::Apply(&cert))
            .await
            .unwrap();
        let secrets: Api<Secret> = Api::namespaced(client.clone(), GATEWAY_NS);
        for _ in 0..60 {
            if secrets
                .get_opt(&name)
                .await
                .unwrap()
                .is_some_and(|s| s.metadata.owner_references.is_some())
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        assert!(
            secrets
                .get_opt(&name)
                .await
                .unwrap()
                .is_some_and(|s| s.metadata.owner_references.is_some()),
            "cert-manager made the Secret, owned"
        );
        retire_certificate(&client, &name).await.unwrap();
        assert!(
            api_of(&client, "Certificate")
                .get_opt(&name)
                .await
                .unwrap()
                .is_none()
        );
        // Its request went with it.
        let requests = api_of(&client, "CertificateRequest")
            .list(&ListParams::default())
            .await
            .unwrap();
        assert!(
            !requests
                .items
                .iter()
                .any(|r| r.annotations().get(REQUEST_CERTIFICATE) == Some(&name))
        );
        // The Secret stays for the listener, no longer owned.
        let kept = secrets.get_opt(&name).await.unwrap().expect("the Secret stays");
        assert!(kept.metadata.owner_references.unwrap_or_default().is_empty());
        let uploaded = json!({ "apiVersion": "v1", "kind": "Secret", "type": "kubernetes.io/tls", "metadata": { "name": name, "namespace": GATEWAY_NS },
            "stringData": { "tls.crt": "", "tls.key": "" } });
        secrets
            .patch(&name, &pp(), &Patch::Apply(&uploaded))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        let s = secrets
            .get_opt(&name)
            .await
            .unwrap()
            .expect("the uploaded Secret stays");
        assert!(s.metadata.owner_references.unwrap_or_default().is_empty());
        // Nothing to retire: fine.
        retire_certificate(&client, "pyo-tls-t-none").await.unwrap();
        let _ = secrets.delete(&name, &DeleteParams::default()).await;
    }

    /// Domains go live in place, end to end, as the agent's own
    /// ServiceAccount (its roles and admission policy) on a throwaway k3s
    /// cluster with Envoy Gateway's CRDs applied (connect.sh's) and its
    /// ports 80 and 443 at PYO_TEST_HTTP and PYO_TEST_HTTPS: the install's
    /// charts (Envoy Gateway, cert-manager) come up, a service deploys with
    /// one domain; a second (HTTPS) is added and removed with `SyncRoutes`
    /// while its pods and an open download carry on; its route, certificate
    /// and Secret go with it; a rollback, and deploys racing syncs, end on
    /// the newest domains.
    ///
    /// PYO_TEST_KUBECONFIG=… PYO_TEST_HTTP=127.0.0.1:18480 PYO_TEST_HTTPS=127.0.0.1:18443 \
    ///   cargo test -p pyo-agent -- --ignored --nocapture gateway::tests::domains_go_live
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a throwaway Kubernetes cluster"]
    async fn domains_go_live_in_place_on_a_cluster() {
        use k8s_openapi::api::{
            apps::v1::Deployment,
            authentication::v1::TokenRequest,
            core::v1::{Pod, ServiceAccount},
        };
        use kube::api::PostParams;
        use pyo_proto::rbac;
        use std::time::Duration;
        let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let (http, https) = (env("PYO_TEST_HTTP"), env("PYO_TEST_HTTPS"));
        let kc = kube::config::Kubeconfig::read_from(env("PYO_TEST_KUBECONFIG")).unwrap();
        let config = kube::Config::from_custom_kubeconfig(kc, &Default::default())
            .await
            .unwrap();
        let admin = Client::try_from(config.clone()).unwrap();
        // The install, as its manifest has it (its charts included).
        let db = system::DbImages {
            controller: "c".into(),
            kv: "k".into(),
            postgres: ["p16".into(), "p17".into(), "p18".into()],
            mysql_operator: "mo".into(),
            mysql_backup: "mb".into(),
        };
        let install = rbac::InstallParts::new(
            false,
            true,
            system::WAF_IMAGE_DEFAULT,
            system::GEOIP_IMAGE_DEFAULT,
            &db,
        );
        for o in install.access.iter().chain(install.admission.iter()) {
            let r = pyo_proto::bundles::ObjectRef::of(o);
            crate::bundles::api_for(&admin, &r)
                .patch(
                    &r.name,
                    &PatchParams::apply("pyo-test").force(),
                    &Patch::Apply(o),
                )
                .await
                .unwrap_or_else(|e| panic!("{}: {e}", r.name));
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        let token = Api::<ServiceAccount>::namespaced(admin.clone(), rbac::NS)
            .create_token_request(
                rbac::SA,
                &PostParams::default(),
                &serde_json::from_value::<TokenRequest>(
                    json!({ "spec": { "audiences": [], "expirationSeconds": 7200 } }),
                )
                .unwrap(),
            )
            .await
            .unwrap()
            .status
            .unwrap()
            .token
            .unwrap();
        let mut sa_config = config.clone();
        sa_config.auth_info = kube::config::AuthInfo {
            token: Some(token.into()),
            ..Default::default()
        };
        let sa = Client::try_from(sa_config).unwrap();
        // The agent's start: issuers and the gateway's fixed objects.
        tokio::time::timeout(Duration::from_secs(900), crate::tls::ensure(sa.clone()))
            .await
            .expect("cert-manager");
        tokio::time::timeout(Duration::from_secs(900), ensure(sa.clone()))
            .await
            .expect("the gateway");
        eprintln!("installed");

        // Pyo's API, as far as a rollout needs it: progress reports.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 1 << 20];
                    let mut have = 0;
                    loop {
                        let Ok(n) = sock.read(&mut buf[have..]).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        have += n;
                        let text = String::from_utf8_lossy(&buf[..have]).to_string();
                        let Some(end) = text.find("\r\n\r\n") else {
                            continue;
                        };
                        let len = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if have < end + 4 + len {
                            continue;
                        }
                        let _ = sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}").await;
                        have = 0;
                    }
                });
            }
        });
        let agent = crate::Agent {
            kube: sa.clone(),
            api: PyoApi::new(&api_url, "t").unwrap(),
            cancels: Default::default(),
            deploying: Default::default(),
            routes: Default::default(),
            traffic: Default::default(),
            policy: std::sync::Arc::new(std::sync::RwLock::new(Default::default())),
        };

        let ns = "pyo-e2e-routes";
        let id = "svc_e2eroutes";
        let (a, b, c) = ("a.e2e.test", "b.e2e.test", "c.e2e.test");
        let deploy = |n: u32, image: &str, revision: i64, domains: Vec<DomainSpec>| {
            let mut s: DeploySpec = serde_json::from_value(json!({
                "deploymentId": format!("dpl_e2e{n}"), "service": { "serviceId": id, "name": "whoami", "namespace": ns, "workloadKind": "Deployment" },
                "projectId": "prj_e2e", "image": image, "replicas": 1, "env": [],
                "ports": [{ "name": "http", "containerPort": 80, "protocol": "HTTP", "exposure": "http", "publicPort": null }],
                "domains": [], "resources": { "cpuRequest": 10, "cpuLimit": 200, "memoryRequest": 16, "memoryLimit": 64 },
                "healthCheck": { "type": "http", "path": "/health", "port": 80, "command": "", "initialDelaySeconds": 1, "periodSeconds": 2 },
                "volumes": [], "timeoutSeconds": 120,
            }))
            .unwrap();
            s.domains = domains;
            s.routes_revision = revision;
            s
        };
        let plain = |h: &str| domain(h, "http", "", false);
        let secure = |h: &str| domain(h, "http", "selfsigned", false);
        let target = |revision: i64, domains: Vec<DomainSpec>| {
            let s = deploy(0, "", revision, domains);
            pyo_proto::FirewallTarget {
                service: s.service,
                project_id: s.project_id,
                ports: s.ports,
                domains: s.domains,
                routes_revision: revision,
                request_timeout: None,
                compression: false,
                idle_timeout: None,
                split: None,
                network_isolation: false,
                firewall: Default::default(),
                waf: None,
                site: None,
            }
        };
        let hostnames = || async {
            let mut h: Vec<String> = api_of(&sa, "HTTPRoute")
                .list(&ListParams::default().labels(&format!("{SERVICE_LABEL}={id}")))
                .await
                .unwrap()
                .items
                .iter()
                .flat_map(|r| {
                    r.data["spec"]["hostnames"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                })
                .filter_map(|h| h.as_str().map(str::to_owned))
                .collect();
            h.sort();
            h.dedup();
            h
        };
        let pods = || async {
            let mut p: Vec<(String, String, i32)> = Api::<Pod>::namespaced(sa.clone(), ns)
                .list(&ListParams::default().labels(&format!("{SERVICE_LABEL}={id}")))
                .await
                .unwrap()
                .items
                .into_iter()
                .filter(|p| p.metadata.deletion_timestamp.is_none())
                .map(|p| {
                    (
                        p.name_any(),
                        p.uid().unwrap_or_default(),
                        p.status
                            .and_then(|s| s.container_statuses)
                            .map(|c| c.iter().map(|c| c.restart_count).sum())
                            .unwrap_or(0),
                    )
                })
                .collect();
            p.sort();
            p
        };
        let web = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .resolve(b, https.parse().unwrap())
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let get = |host: &'static str| {
            let (web, http) = (web.clone(), http.clone());
            async move {
                web.get(format!("http://{http}/"))
                    .header("host", host)
                    .send()
                    .await
                    .map(|r| r.status().as_u16())
                    .unwrap_or(0)
            }
        };
        let get_https = |host: &'static str| {
            let (web, https) = (web.clone(), https.clone());
            let port = https.rsplit(':').next().unwrap().to_owned();
            async move {
                web.get(format!("https://{host}:{port}/"))
                    .send()
                    .await
                    .map(|r| r.status().as_u16())
                    .unwrap_or(0)
            }
        };
        async fn until<F: std::future::Future<Output = bool>>(
            what: &str,
            secs: u64,
            mut f: impl FnMut() -> F,
        ) {
            for _ in 0..secs {
                if f().await {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            panic!("{what} didn't happen in {secs}s");
        }

        // 1. Deployed with a.
        let image = "traefik/whoami:v1.10.3";
        let r = crate::rollout::run(&agent, deploy(1, image, 1, vec![plain(a)])).await;
        assert!(r.ok, "{r:?}");
        until("a answers", 300, || async { get(a).await == 200 }).await;
        let before = pods().await;
        assert_eq!(before.len(), 1);
        eprintln!("deployed: {before:?}");

        // 2. b (HTTPS) added in place, while a download from a carries on.
        let download = {
            let (web, http) = (web.clone(), http.clone());
            tokio::spawn(async move {
                let mut res = web
                    .get(format!("http://{http}/data?size=6&unit=MB"))
                    .header("host", a)
                    .timeout(Duration::from_secs(120))
                    .send()
                    .await
                    .unwrap();
                let mut got = 0usize;
                while let Some(chunk) = res.chunk().await.unwrap() {
                    got += chunk.len();
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
                (res.status().as_u16(), got)
            })
        };
        tokio::time::sleep(Duration::from_secs(2)).await;
        let msg = sync_routes(&agent, &target(2, vec![plain(a), secure(b)]))
            .await
            .unwrap();
        eprintln!("sync 2: {msg}");
        assert_eq!(hostnames().await, [a, b]);
        let secrets: Api<Secret> = Api::namespaced(admin.clone(), GATEWAY_NS);
        let spec_b = deploy(0, "", 0, vec![]);
        let b_secret = tls_secret(&spec_b, b);
        until("b's certificate", 180, || async {
            secrets.get_opt(&b_secret).await.unwrap().is_some()
        })
        .await;
        until("b answers over HTTPS", 180, || async {
            get_https(b).await == 200
        })
        .await;
        assert!(!download.is_finished(), "the download outlasts the sync");
        let (status, got) = download.await.unwrap();
        assert_eq!(
            (status, got),
            (200, 6 << 20),
            "the open download carried on"
        );
        assert_eq!(pods().await, before, "its pods weren't touched");

        // 3. b removed: its route, certificate and Secret go.
        sync_routes(&agent, &target(3, vec![plain(a)]))
            .await
            .unwrap();
        assert_eq!(hostnames().await, [a]);
        assert!(
            api_of(&sa, "Certificate")
                .get_opt(&b_secret)
                .await
                .unwrap()
                .is_none(),
            "b's Certificate"
        );
        until("b's Secret goes", 30, || async {
            secrets.get_opt(&b_secret).await.unwrap().is_none()
        })
        .await;
        assert!(
            api_of(&sa, "Gateway")
                .get_opt(&base_name(&spec_b))
                .await
                .unwrap()
                .is_none(),
            "no HTTPS Gateway without HTTPS domains"
        );
        until("b stops answering", 60, || async { get(b).await == 404 }).await;
        assert_eq!(get(a).await, 200);
        assert_eq!(pods().await, before, "its pods weren't touched");

        // 4. A failed deploy handed out before b was removed, rolled back
        // to a version that had b: the domains of now stay.
        let r = crate::rollout::run(&agent, {
            let mut s = deploy(
                4,
                "traefik/whoami:pyo-e2e-no-such-tag",
                2,
                vec![plain(a), secure(b)],
            );
            s.timeout_seconds = 90;
            s.fallback = Some(Box::new(deploy(1, image, 2, vec![plain(a), secure(b)])));
            s
        })
        .await;
        assert!(!r.ok, "{r:?}");
        assert_eq!(hostnames().await, [a], "the rollback kept today's domains");
        assert!(secrets.get_opt(&b_secret).await.unwrap().is_none());
        until("a answers after the rollback", 120, || async {
            get(a).await == 200
        })
        .await;

        // 5. A deploy and a sync at once: the newest domains win, whichever
        // applies last.
        let (r, synced) = tokio::join!(
            crate::rollout::run(&agent, deploy(5, image, 4, vec![plain(a)])),
            async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                sync_routes(&agent, &target(5, vec![plain(a), plain(c)])).await
            }
        );
        assert!(r.ok && synced.is_ok(), "{r:?} {synced:?}");
        assert_eq!(hostnames().await, [a, c]);
        let only_c = target(6, vec![plain(c)]);
        let (synced, r) = tokio::join!(sync_routes(&agent, &only_c), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            crate::rollout::run(&agent, deploy(6, image, 5, vec![plain(a), plain(c)])).await
        });
        assert!(r.ok && synced.is_ok(), "{r:?} {synced:?}");
        assert_eq!(
            hostnames().await,
            [c],
            "a stale deploy doesn't bring a back"
        );
        until("c answers, a doesn't", 60, || async {
            get(c).await == 200 && get(a).await == 404
        })
        .await;

        remove(&sa, id).await;
        let _ = Api::<Deployment>::namespaced(admin.clone(), ns)
            .delete("whoami", &DeleteParams::default())
            .await;
    }

    /// The tests that write as an older install does share what the agent
    /// keeps of it (whether visitor headers stayed): one at a time.
    static OLDER_INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A state that holds at every heartbeat is said when it starts, and
    /// again only after it stopped holding.
    #[test]
    fn a_lasting_state_is_said_once() {
        let flag = AtomicBool::new(false);
        assert!(first_time(&flag));
        assert!(!first_time(&flag));
        assert!(!first_time(&flag));
        settled(&flag);
        assert!(first_time(&flag));
    }

    /// What a cluster still on 0.5.4's admission policy accepts of the
    /// client policies: the shared ones only as listed then (before they
    /// removed visitor headers), a CDN's only without `headers`, and no
    /// tailnet one. Kubernetes' words for a refusal.
    pub(crate) fn admission_054(w: &crate::fakekube::Write) -> Option<(u16, String)> {
        if w.plural != "clienttrafficpolicies" || w.method == "DELETE" {
            return None;
        }
        let shared: Vec<Value> = [false, true]
            .into_iter()
            .flat_map(system::client_policy_variants)
            .filter_map(|v| before_hardening(&json!({ "spec": v })))
            .filter_map(|o| without_headers(&o).map(|o| o["spec"].clone()))
            .collect();
        let spec = &w.body["spec"];
        let ok = match w.name.as_str() {
            "pyo-http" | "pyo-https" => shared.contains(spec),
            system::TAILNET_GATEWAY => false,
            _ => spec.get("headers").is_none() && system::client_policy_before_hardening(spec).is_none(),
        };
        (!ok).then(|| (403, format!("clienttrafficpolicies.gateway.envoyproxy.io \"{}\" is forbidden: ValidatingAdmissionPolicy 'pyo-agent' with binding 'pyo-agent' denied request: failed expression: gatewayAllowed", w.name)))
    }

    /// A cluster that can't refresh its install (hosted, self-update
    /// off, read only) keeps 0.5.4's admission policy after the agent
    /// moves on. Its client policies go in without the visitor headers'
    /// removal, and the rest of a deploy's routes still does: the WAF's
    /// policies after the CDN's client policy, the stale route's removal,
    /// the gateway's settings. That's reported (the heartbeat's
    /// `headersKept`) until the connect command brings the new policy.
    #[tokio::test]
    async fn an_older_admission_policy_gets_client_policies_without_headers() {
        use pyo_proto::{Waf, WafSettings};
        let _one = OLDER_INSTALL.lock().await;
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let at = |kind: &str, name: &str| {
            let (group, plural) = match kind {
                "HTTPRoute" => ("gateway.networking.k8s.io/v1", "httproutes"),
                "EnvoyExtensionPolicy" => ("gateway.envoyproxy.io/v1alpha1", "envoyextensionpolicies"),
                "SecurityPolicy" => ("gateway.envoyproxy.io/v1alpha1", "securitypolicies"),
                _ => ("gateway.envoyproxy.io/v1alpha1", "clienttrafficpolicies"),
            };
            format!("apis/{group}/namespaces/{GATEWAY_NS}/{plural}/{name}")
        };
        kube.admit(admission_054);
        // A route an earlier deploy made, that this one no longer has.
        kube.put(
            &at("HTTPRoute", "shop-web-old"),
            json!({ "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute", "metadata": { "labels": { SERVICE_LABEL: "svc_web" } }, "spec": {} }),
        );
        // Behind Cloudflare, with its WAF on.
        let mut b = spec(vec![domain("shop.example.com", "http", "letsencrypt", true)]);
        b.firewall = Some(Firewall {
            behind: Some("cloudflare".into()),
            presets: [("cloudflare".to_owned(), vec!["173.245.48.0/20".to_owned()])].into(),
            ..Default::default()
        });
        b.waf = Some(Waf {
            settings: WafSettings {
                mode: "block".into(),
                level: 1,
                ..Default::default()
            },
            rules: vec![],
        });
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let notes = apply(&client, &pyo, &b).await.expect("the deploy's routes");
        assert!(notes.is_empty(), "{notes:?}");
        // Refused with its headers, then written as 0.5.4 wrote it.
        assert!(
            kube.refused()
                .iter()
                .any(|w| w.name == "shop-web-cdn" && w.body["spec"]["headers"].is_object())
        );
        let cdn = kube.get(&at("ClientTrafficPolicy", "shop-web-cdn")).expect("the CDN's client policy");
        assert!(cdn["spec"].get("headers").is_none(), "{cdn}");
        assert_eq!(
            cdn["spec"]["clientIPDetection"],
            json!({ "xForwardedFor": { "trustedCIDRs": ["173.245.48.0/20"] } })
        );
        assert_eq!(cdn["metadata"]["labels"][system::CDN_LABEL], "cloudflare");
        // What comes after it.
        for (kind, name) in [
            ("HTTPRoute", "shop-web-https-http"),
            ("SecurityPolicy", "shop-web-https-http"),
            ("EnvoyExtensionPolicy", "shop-web-https-http"),
        ] {
            assert!(kube.get(&at(kind, name)).is_some(), "{kind} {name}");
        }
        assert!(kube.get(&at("HTTPRoute", "shop-web-old")).is_none(), "the stale route");
        assert!(headers_kept());
        assert!(gateway_kept());

        // The gateway's settings (origin pull, PROXY protocol): the shared
        // policies as 0.5.4 lists them, and the CDN's follows.
        write_web(&client, system::WebSettings { origin_pull: true, proxy_protocol: true, ..Default::default() })
            .await
            .expect("the gateway's settings");
        for (https, name) in [(false, "pyo-http"), (true, "pyo-https")] {
            let p = kube.get(&at("ClientTrafficPolicy", name)).expect(name);
            assert!(p["spec"].get("headers").is_none(), "{p}");
            let w = system::WebSettings { origin_pull: https, proxy_protocol: true, ..Default::default() };
            assert_eq!(Some(p), before_hardening(&system::client_policy(https, w)).and_then(|o| without_headers(&o)).map(|mut o| {
                o["metadata"]["resourceVersion"] = json!("1");
                o["metadata"]["creationTimestamp"] = json!("2026-01-01T00:00:00Z");
                o
            }));
        }
        let cdn = kube.get(&at("ClientTrafficPolicy", "shop-web-cdn")).unwrap();
        assert!(cdn["spec"]["proxyProtocol"].is_object() && cdn["spec"].get("headers").is_none());
        set_web_proxy_protocol(&client, false).await.expect("PROXY protocol off");
        set_origin_pull(&client, "").await.expect("origin pull off");
        assert!(kube.get(&at("ClientTrafficPolicy", "pyo-https")).unwrap()["spec"].get("tls").is_none());

        // The connect command ran: the new policy takes them whole.
        kube.admit(|_| None);
        apply(&client, &pyo, &b).await.expect("the deploy's routes");
        let cdn = kube.get(&at("ClientTrafficPolicy", "shop-web-cdn")).unwrap();
        assert_eq!(cdn["spec"]["headers"], system::visitor_headers(system::cdn_own_headers("cloudflare")));
        write_web(&client, system::WebSettings::default()).await.unwrap();
        for name in ["pyo-http", "pyo-https"] {
            let p = kube.get(&at("ClientTrafficPolicy", name)).unwrap();
            assert_eq!(p["spec"]["headers"], system::visitor_headers(&[]), "{name}");
        }
        assert!(!headers_kept());
        assert!(!gateway_kept());

        // Refused for anything else: an error, as before.
        kube.admit(|w| {
            (w.plural == "clienttrafficpolicies").then(|| (403, "ValidatingAdmissionPolicy 'pyo-agent' denied request".into()))
        });
        assert!(write_web(&client, system::WebSettings::default()).await.is_err());
        kube.admit(|w| (w.plural == "clienttrafficpolicies").then(|| (500, "etcd timeout".into())));
        assert!(apply(&client, &pyo, &b).await.is_err());
        assert!(!headers_kept());
    }

    /// An install from before client policies removed Envoy Gateway's own
    /// headers (`x-eg-internal-*`): it takes them with the visitor headers'
    /// removal, so that's how they're written, and it's reported.
    #[tokio::test]
    async fn an_install_without_internal_headers_keeps_the_visitor_headers_removal() {
        let _one = OLDER_INSTALL.lock().await;
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let at = |name: &str| format!("apis/gateway.envoyproxy.io/v1alpha1/namespaces/{GATEWAY_NS}/clienttrafficpolicies/{name}");
        kube.admit(|w| {
            let internal = w.body["spec"]["headers"]["earlyRequestHeaders"].get("removeOnMatch").is_some();
            (w.method != "DELETE" && internal).then(|| (403, "ValidatingAdmissionPolicy 'pyo-agent' denied request".to_owned()))
        });
        write_web(&client, system::WebSettings::default()).await.expect("the gateway's settings");
        for name in ["pyo-http", "pyo-https"] {
            let p = kube.get(&at(name)).expect(name);
            let early = &p["spec"]["headers"]["earlyRequestHeaders"];
            assert_eq!(early["remove"], system::visitor_headers(&[])["earlyRequestHeaders"]["remove"], "{name}");
            assert!(early.get("removeOnMatch").is_none(), "{name}");
            // Older than this release's settings too.
            assert!(p["spec"].get("http2").is_none(), "{name}");
        }
        assert!(headers_kept());
        assert!(gateway_kept());

        // The new install takes them whole.
        kube.admit(|_| None);
        write_web(&client, system::WebSettings::default()).await.unwrap();
        assert_eq!(kube.get(&at("pyo-https")).unwrap()["spec"]["headers"], system::visitor_headers(&[]));
        assert!(!headers_kept());
        assert!(!gateway_kept());
    }

    /// What a cluster still on the release before's admission policy
    /// accepts of the gateway: the client policies and the proxies exactly
    /// as that release wrote them (no key exchange groups, HTTP/2 limits,
    /// path handling, underscore rule or bootstrap, the previous images),
    /// visitor headers removed. Kubernetes' words for a refusal.
    fn admission_before_hardening(w: &crate::fakekube::Write) -> Option<(u16, String)> {
        if w.method == "DELETE" {
            return None;
        }
        let spec = &w.body["spec"];
        let listed = |variants: Vec<Value>| {
            variants
                .iter()
                .filter_map(system::client_policy_before_hardening)
                .any(|v| v == *spec)
        };
        let ok = match (w.plural.as_str(), w.name.as_str()) {
            ("clienttrafficpolicies", "pyo-http") => listed(system::client_policy_variants(false)),
            ("clienttrafficpolicies", "pyo-https") => listed(system::client_policy_variants(true)),
            ("clienttrafficpolicies", system::TAILNET_GATEWAY) => {
                listed(vec![system::tailnet_client_policy_for(false), system::tailnet_client_policy_for(true)])
            }
            // A CDN's or the tunnel's: with its headers, without the new keys.
            ("clienttrafficpolicies", _) => spec["headers"].is_object() && system::client_policy_before_hardening(spec).is_none(),
            ("envoyproxies", _) => [true, false].into_iter().any(|public| proxies_before(public)["spec"] == *spec),
            _ => true,
        };
        (!ok).then(|| (403, format!("{}.gateway.envoyproxy.io \"{}\" is forbidden: ValidatingAdmissionPolicy 'pyo-agent' with binding 'pyo-agent' denied request: failed expression: gatewayAllowed", w.plural, w.name)))
    }

    /// A cluster whose install wasn't refreshed keeps the release before's
    /// admission policy after the agent moves on. Nothing changes there:
    /// the proxies keep their Envoy and settings, and every client policy
    /// (the shared ones, the tailnet's, a CDN's) goes in as the release
    /// before wrote it, visitor headers still removed. Public traffic, the
    /// TLS minimum and a deploy behind a CDN still go on, and it's reported
    /// (the heartbeat's `gatewayKept`) until the cluster is refreshed. Then
    /// everything is written whole.
    #[tokio::test]
    async fn an_install_before_the_hardening_keeps_the_gateway_as_it_was() {
        let _one = OLDER_INSTALL.lock().await;
        // Nothing heard from the API, nothing refused before (other tests').
        PUBLIC.store(0, Ordering::Relaxed);
        *PUBLIC_REFUSED.lock().unwrap() = None;
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let at = |plural: &str, name: &str| format!("apis/gateway.envoyproxy.io/v1alpha1/namespaces/{GATEWAY_NS}/{plural}/{name}");
        let proxy = at("envoyproxies", "pyo");
        let policy = |name: &str| kube.get(&at("clienttrafficpolicies", name)).unwrap_or_else(|| panic!("{name}"));
        let before = |spec: &Value| system::client_policy_before_hardening(spec).expect("a previous form");
        // As the release before's agent left them.
        kube.put(&proxy, proxies_before(true));
        kube.put(
            &at("clienttrafficpolicies", system::TAILNET_GATEWAY),
            json!({ "apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "ClientTrafficPolicy", "metadata": {}, "spec": before(&system::tailnet_client_policy_spec()) }),
        );
        kube.admit(admission_before_hardening);

        // A start of the agent: refused whole, then written as before.
        ensure_once(&client).await.expect("the gateway's settings");
        assert_eq!(kube.get(&proxy).unwrap()["spec"], proxies_before(true)["spec"]);
        assert!(gateway_kept());
        assert!(!priority_left_out() && !headers_kept());
        for (https, name) in [(false, "pyo-http"), (true, "pyo-https")] {
            let want = before(&system::client_policy_spec(https, system::WebSettings::default()));
            assert_eq!(policy(name)["spec"], want, "{name}");
        }
        assert_eq!(policy(system::TAILNET_GATEWAY)["spec"], before(&system::tailnet_client_policy_spec()));
        let refused = kube.refused();
        assert!(refused.iter().any(|w| w.name == "pyo-https" && w.body["spec"]["tls"]["ecdhCurves"].is_array()));
        assert!(refused.iter().any(|w| w.plural == "envoyproxies" && w.body["spec"]["bootstrap"].is_object()));

        // Public traffic off: the proxies as before, not published.
        set_public_traffic(&client, false).await;
        assert_eq!(kube.get(&proxy).unwrap()["spec"], proxies_before(false)["spec"]);
        // TLS 1.3 only: the shared and tailnet policies as before, with it.
        let tls13 = system::WebSettings { tls13: true, ..Default::default() };
        write_web(&client, tls13).await.expect("TLS 1.3");
        assert_eq!(policy("pyo-https")["spec"], before(&system::client_policy_spec(true, tls13)));
        assert_eq!(policy("pyo-https")["spec"]["tls"], json!({ "minVersion": "1.3" }));
        assert_eq!(policy(system::TAILNET_GATEWAY)["spec"], before(&system::tailnet_client_policy_for(true)));

        // A deploy behind Cloudflare: its client policy as before, with
        // Cloudflare's own headers passing.
        let mut b = spec(vec![domain("shop.example.com", "http", "letsencrypt", true)]);
        b.firewall = Some(Firewall {
            behind: Some("cloudflare".into()),
            presets: [("cloudflare".to_owned(), vec!["173.245.48.0/20".to_owned()])].into(),
            ..Default::default()
        });
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let notes = apply(&client, &pyo, &b).await.expect("the deploy's routes");
        assert!(notes.is_empty(), "{notes:?}");
        let cdn = policy("shop-web-cdn");
        let mut headers = system::visitor_headers(system::cdn_own_headers("cloudflare"));
        headers.as_object_mut().unwrap().remove("withUnderscoresAction");
        assert_eq!(cdn["spec"]["headers"], headers);
        assert_eq!(cdn["spec"]["tls"], json!({ "minVersion": "1.3" }));
        assert!(cdn["spec"].get("http2").is_none() && cdn["spec"].get("path").is_none(), "{cdn}");
        assert!(gateway_kept() && !headers_kept());

        // The cluster was refreshed: the new policy takes them whole.
        kube.admit(|_| None);
        ensure_once(&client).await.expect("the gateway's settings");
        apply(&client, &pyo, &b).await.expect("the deploy's routes");
        let p = kube.get(&proxy).unwrap();
        assert_eq!(p["spec"]["bootstrap"], json!({ "type": "Merge", "value": system::OVERLOAD_BOOTSTRAP }));
        assert_eq!(p["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["container"]["image"], system::ENVOY_IMAGE);
        assert_eq!(policy("pyo-https")["spec"], system::client_policy_spec(true, tls13));
        assert_eq!(policy(system::TAILNET_GATEWAY)["spec"], system::tailnet_client_policy_for(true));
        assert_eq!(policy("shop-web-cdn")["spec"]["headers"], system::visitor_headers(system::cdn_own_headers("cloudflare")));
        assert_eq!(policy("shop-web-cdn")["spec"]["http2"], system::http2_limits());
        assert!(!gateway_kept());
    }

    /// An install whose admission policy is older refuses a country rule
    /// as Cloudflare's header (behind Cloudflare, through the tunnel): the
    /// deploy stops with what to run, as leaving the rule out would let in
    /// whom it blocks.
    #[tokio::test]
    async fn an_older_install_refusing_a_country_header_stops_the_deploy() {
        let _one = OLDER_INSTALL.lock().await;
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        kube.admit(|w| {
            let by_header = w.plural == "securitypolicies" && country_by_header(&w.body);
            (w.method != "DELETE" && by_header).then(|| (403, "ValidatingAdmissionPolicy 'pyo-agent' denied request".to_owned()))
        });
        let mut t = spec(vec![domain("shop.example.com", "http", "letsencrypt", false)]);
        t.domains[0].tunnel = pyo_proto::TUNNEL_ON.into();
        t.firewall = Some(Firewall {
            rules: vec![pyo_proto::firewall::FirewallRule { id: "fwr_1".into(), action: "block".into(), operator: "in".into(), sources: vec!["RU".into()], limit: None }],
            ..Default::default()
        });
        let pyo = PyoApi::new("http://127.0.0.1:9", "t").unwrap();
        let e = apply(&client, &pyo, &t).await.expect_err("a country rule it refuses");
        assert_eq!(e.to_string(), COUNTRY_HEADER_REFUSED);
        assert!(kube.refused().iter().any(|w| w.plural == "securitypolicies" && country_by_header(&w.body)));
        // The new install takes it.
        kube.admit(|_| None);
        apply(&client, &pyo, &t).await.expect("the tunnel domain's routes");
    }

    /// The proxies' settings as the release before this one wrote them:
    /// Envoy 1.39.5's and Envoy Gateway 1.9.3's images, no bootstrap.
    fn proxies_before(public: bool) -> Value {
        let mut p = system::envoy_proxy(&system::geoip_image_from_env(), public);
        p["spec"].as_object_mut().unwrap().remove("bootstrap");
        let ds = &mut p["spec"]["provider"]["kubernetes"]["envoyDaemonSet"];
        let pod = &mut ds["patch"]["value"]["spec"]["template"]["spec"];
        pod.as_object_mut().unwrap().remove("terminationGracePeriodSeconds");
        pod["containers"].as_array_mut().unwrap().truncate(1);
        ds["container"]["image"] = json!("docker.io/envoyproxy/envoy:distroless-v1.39.5@sha256:9d84");
        ds["patch"]["value"]["spec"]["template"]["spec"]["containers"][0]["image"] =
            json!("docker.io/envoyproxy/gateway:v1.9.3@sha256:192f");
        p
    }

    /// What a cluster still on 0.5.5's admission policy accepts of the
    /// proxies' settings: exactly as listed then, without their pods'
    /// priority, published or not. Kubernetes' words for a refusal.
    fn admission_055(w: &crate::fakekube::Write) -> Option<(u16, String)> {
        if w.plural != "envoyproxies" || w.method == "DELETE" {
            return None;
        }
        let listed: Vec<Value> = [true, false]
            .into_iter()
            .filter_map(|public| system::envoy_proxy_without_priority(&proxies_before(public)).map(|o| o["spec"].clone()))
            .collect();
        (!listed.contains(&w.body["spec"])).then(|| (403, "envoyproxies.gateway.envoyproxy.io \"pyo\" is forbidden: ValidatingAdmissionPolicy 'pyo-agent' with binding 'pyo-agent' denied request: failed expression: gatewayAllowed".to_owned()))
    }

    /// A cluster whose install wasn't refreshed keeps 0.5.5's admission
    /// policy after the agent moves on: it lists the proxies without their
    /// priority. They're written as it accepts, so public traffic still
    /// switches and the gateway's other settings still follow at a start.
    /// Once the connect command brings the new policy, they get their
    /// priority.
    #[tokio::test]
    async fn an_older_admission_policy_gets_the_proxies_without_their_priority() {
        let _one = OLDER_INSTALL.lock().await;
        let (kube, client) = crate::fakekube::FakeKube::start().await;
        let at = |group: &str, plural: &str, name: &str| {
            format!("apis/{group}/namespaces/{GATEWAY_NS}/{plural}/{name}")
        };
        let proxy = at("gateway.envoyproxy.io/v1alpha1", "envoyproxies", "pyo");
        let priority = |o: &Value| {
            o["spec"]["provider"]["kubernetes"]["envoyDaemonSet"]["pod"]["priorityClassName"].clone()
        };
        // As 0.5.5's agent left them: published, no priority.
        let was = system::envoy_proxy_without_priority(&proxies_before(true)).unwrap();
        kube.put(&proxy, was);
        kube.admit(admission_055);

        // Public traffic off: refused whole, then written as 0.5.5 listed them.
        set_public_traffic(&client, false).await;
        let p = kube.get(&proxy).unwrap();
        assert!(!system::envoy_proxy_public(&p["spec"]), "{p}");
        assert!(priority(&p).is_null());
        assert!(priority_left_out());
        assert!(gateway_kept());
        assert!(
            kube.refused()
                .iter()
                .any(|w| w.plural == "envoyproxies" && priority(&w.body) == system::SERVER_CRITICAL)
        );

        // A start of the agent: the class, the shared Gateway, the WAF's
        // Backend and the client policies still follow the proxies.
        ensure_once(&client).await.expect("the gateway's settings");
        assert!(priority_left_out());
        assert!(!system::envoy_proxy_public(&kube.get(&proxy).unwrap()["spec"]));
        assert!(kube.get(&at("gateway.networking.k8s.io/v1", "gateways", HTTP_GATEWAY)).is_some());
        assert!(kube.get(&at("gateway.envoyproxy.io/v1alpha1", "backends", system::WAF_NAME)).is_some());
        assert!(kube.get(&at("gateway.envoyproxy.io/v1alpha1", "clienttrafficpolicies", "pyo-https")).is_some());

        // And back on.
        set_public_traffic(&client, true).await;
        let p = kube.get(&proxy).unwrap();
        assert!(system::envoy_proxy_public(&p["spec"]) && priority(&p).is_null(), "{p}");

        // The connect command ran: the new policy takes them whole.
        kube.admit(|_| None);
        ensure_once(&client).await.expect("the gateway's settings");
        let p = kube.get(&proxy).unwrap();
        assert_eq!(priority(&p), system::SERVER_CRITICAL);
        assert!(system::envoy_proxy_public(&p["spec"]));
        assert!(!priority_left_out());
        assert!(!gateway_kept());

        // Refused either way: left as they are, and an error at a start.
        kube.admit(|w| {
            (w.plural == "envoyproxies").then(|| (403, "ValidatingAdmissionPolicy 'pyo-agent' denied request".into()))
        });
        set_public_traffic(&client, false).await;
        assert!(system::envoy_proxy_public(&kube.get(&proxy).unwrap()["spec"]));
        let e = ensure_once(&client).await.expect_err("refused");
        assert!(crate::refused::in_chain(&e), "{e:#}");
        // Anything else than a refusal isn't written another way.
        kube.admit(|w| (w.plural == "envoyproxies").then(|| (500, "etcd timeout".into())));
        assert!(ensure_once(&client).await.is_err());
        assert_eq!(priority(&kube.get(&proxy).unwrap()), system::SERVER_CRITICAL);
        assert!(!priority_left_out());
    }
}
