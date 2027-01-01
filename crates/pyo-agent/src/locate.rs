//! Where each server is: its public address as the internet sees it, the
//! one its cloud maps to it, and its Tailscale address.
//!
//! Node addresses are often private or tailnet IPs, which say nothing about
//! location. So, for each ready server not checked lately (or started
//! again since), the agent runs a one-off pod on it (host network) that
//! asks Cloudflare's trace endpoint for the server's public IP and country,
//! once over IPv4 and once over IPv6 (a server can have one of each), asks
//! the cloud's metadata service for the public IP the cloud maps to it,
//! and lists the server's own IPv4 addresses (its Tailscale one, and any
//! public one on a network card, among them), and keeps the answers as
//! node annotations. The heartbeat reports them; the API looks the IP up
//! (GeoIP) for the city, and points the cluster's free domains at the
//! public or the Tailscale address.
//!
//! Where the gateway takes visitors on those own addresses (visitors.rs), a
//! shorter pod lists them alone every ten minutes: a floating address can
//! come or go at any time.
//!
//! A cloud server often has only a private address on its network card:
//! AWS, Google Cloud, Azure, Alibaba Cloud and Tencent Cloud map its public
//! IP to it (1:1 NAT). Their metadata says which IP that is, so Pyo tries
//! it (pyo-api's publicdash.rs). What the trace sees isn't proof of that:
//! it can be a home router's or a shared NAT gateway's, which don't lead
//! back to the server. Oracle Cloud's metadata has no public IP: there the
//! trace's counts, as nothing else leads out of the server.
//!
//! Cloudflare's trace answers over HTTPS from a nearby anycast address, on
//! both families (cloudflare.com has A and AAAA records), with the country
//! in the same answer, and needs no key. `PYO_PUBLIC_IP_LOOKUP` on the
//! agent changes that: another URL (answering in the same `ip=` lines, or
//! with just the address, like https://api.ipify.org), or `off` where the
//! servers can't reach the internet (the Tailscale address is still found).

use std::time::Duration;

use k8s_openapi::api::core::v1::{Node, Pod};
use kube::{
    Api, Client, ResourceExt,
    api::{DeleteParams, ListParams, LogParams, Patch, PatchParams, PostParams},
};
use pyo_proto::{
    CLOUD_PUBLIC_IPV4_ANNOTATION, LOCATED_AT_ANNOTATION, LOCATED_BOOT_ANNOTATION,
    NIC_PUBLIC_IPV4_ANNOTATION, OWN_IPV4_ANNOTATION, PUBLIC_COUNTRY_ANNOTATION, PUBLIC_IP_ANNOTATION,
    PUBLIC_IPV4_ANNOTATION, PUBLIC_IPV6_ANNOTATION, TAILNET_IPV4_ANNOTATION, now_ms,
};
use serde_json::json;

use crate::MANAGER;

const NS: &str = "pyo-system";
/// curl, from Docker Hub by digest (deploy/mirrors.txt).
const IMAGE: &str = "docker.io/curlimages/curl:8.23.0@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";
/// Where a server asks for its public address (see the module's notes).
const LOOKUP: &str = "https://cloudflare.com/cdn-cgi/trace";
const LOOKUP_ENV: &str = "PYO_PUBLIC_IP_LOOKUP";
/// How often a server is checked again (its address can change).
const EVERY: Duration = Duration::from_secs(24 * 3600);

/// What the pod runs (`$1`: the lookup URL, empty for none): the server's
/// own IPv4 addresses ("a " lines); the public IP its cloud's metadata
/// service names ("c " lines, each service asked at once, a second at
/// most: AWS (IMDSv2, else v1, and clouds that answer like it), Google
/// Cloud, Azure, Alibaba Cloud, Tencent Cloud, Scaleway; "c oracle" on
/// Oracle Cloud, whose metadata has none); then the lookup once per
/// family, each answer's lines prefixed with it (a family the server lacks
/// just fails). The URL is an argument, never part of the script.
const SCRIPT: &str = r#"ip -4 -o addr show 2>/dev/null | sed "s/^/a /"
m=169.254.169.254
c() { x=$(curl -fsS -m 1 "$@" 2>/dev/null) && [ -n "$x" ] && echo "c $x"; }
(t=$(curl -fsS -m 1 -X PUT -H "X-aws-ec2-metadata-token-ttl-seconds: 60" "http://$m/latest/api/token" 2>/dev/null)
 if [ -n "$t" ]; then c -H "X-aws-ec2-metadata-token: $t" "http://$m/latest/meta-data/public-ipv4"; else c "http://$m/latest/meta-data/public-ipv4"; fi) &
c -H "Metadata-Flavor: Google" "http://$m/computeMetadata/v1/instance/network-interfaces/0/access-configs/0/external-ip" &
c -H "Metadata: true" "http://$m/metadata/instance/network/interface/0/ipv4/ipAddress/0/publicIpAddress?api-version=2021-02-01&format=text" &
(t=$(curl -fsS -m 1 -X PUT -H "X-aliyun-ecs-metadata-token-ttl-seconds: 60" http://100.100.100.200/latest/api/token 2>/dev/null)
 h="X-aliyun-ecs-metadata-token: $t"
 c -H "$h" http://100.100.100.200/latest/meta-data/eipv4 || c -H "$h" http://100.100.100.200/latest/meta-data/public-ipv4) &
c http://169.254.0.23/latest/meta-data/public-ipv4 &
(x=$(curl -fsS -m 1 http://169.254.42.42/conf 2>/dev/null | sed -n "s/^PUBLIC_IP_ADDRESS=//p") && [ -n "$x" ] && echo "c $x") &
(curl -fsS -m 1 -H "Authorization: Bearer Oracle" "http://$m/opc/v2/instance/id" >/dev/null 2>&1 && echo "c oracle") &
wait
[ -z "$1" ] || for f in 4 6; do curl -$f -s -m 8 "$1" | sed "s/^/v$f /"; done
exit 0"#;

/// What the pod that only lists the server's own addresses runs: the same
/// first line.
const OWN_SCRIPT: &str = r#"ip -4 -o addr show 2>/dev/null | sed "s/^/a /""#;

/// The lookup URL, or None when it's off.
fn lookup_url(env: Option<&str>) -> Option<String> {
    match env.map(str::trim) {
        None | Some("") => Some(LOOKUP.to_owned()),
        Some(v) if v.eq_ignore_ascii_case("off") || v == "0" || v.eq_ignore_ascii_case("false") => {
            None
        }
        Some(v) => Some(v.to_owned()),
    }
}

/// A Tailscale IPv4 address: in 100.64.0.0/10 (CGNAT, which Tailscale uses).
pub fn tailnet_v4(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>().is_ok_and(|a| {
        let [a, b, ..] = a.octets();
        a == 100 && (64..=127).contains(&b)
    })
}

pub async fn run(client: Client) {
    let url = lookup_url(std::env::var(LOOKUP_ENV).ok().as_deref());
    if url.is_none() {
        tracing::info!("public address lookup is off ({LOOKUP_ENV})");
    }
    let mut tick = tokio::time::interval(Duration::from_secs(600));
    loop {
        tick.tick().await;
        if let Err(e) = locate_all(&client, url.as_deref()).await {
            tracing::warn!(error = %e, "couldn't locate servers");
        }
    }
}

async fn locate_all(client: &Client, url: Option<&str>) -> anyhow::Result<()> {
    let nodes: Api<Node> = Api::all(client.clone());
    for n in nodes.list(&ListParams::default()).await?.items {
        let ready = n
            .status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .is_some_and(|cs| cs.iter().any(|c| c.type_ == "Ready" && c.status == "True"));
        let checked = n
            .annotations()
            .get(LOCATED_AT_ANNOTATION)
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        // Never looked for its Tailscale address, its network cards' public
        // ones, its cloud's or its own: now (an agent that didn't yet).
        let all_known = [
            TAILNET_IPV4_ANNOTATION,
            NIC_PUBLIC_IPV4_ANNOTATION,
            CLOUD_PUBLIC_IPV4_ANNOTATION,
            OWN_IPV4_ANNOTATION,
        ]
        .iter()
        .all(|a| n.annotations().contains_key(*a));
        // Started again since: a cloud may have given it another public IP.
        let boot = n
            .status
            .as_ref()
            .and_then(|s| s.node_info.as_ref())
            .map(|i| i.boot_id.clone())
            .unwrap_or_default();
        let same_boot = n.annotations().get(LOCATED_BOOT_ANNOTATION) == Some(&boot);
        let fresh = all_known && same_boot && now_ms() - checked < EVERY.as_millis() as i64;
        if !ready || (fresh && !crate::visitors::in_use()) {
            continue;
        }
        let name = n.name_any();
        let script = if fresh { OWN_SCRIPT } else { SCRIPT };
        let out = match look(client, &name, script, url).await {
            Ok(out) => out,
            Err(e) => {
                tracing::warn!(node = %name, error = %e, "couldn't locate server");
                continue;
            }
        };
        // No address at all, loopback neither, is a look that failed: the
        // last ones stay.
        let own = own_of(&out).join(",");
        if own_addresses(&out).next().is_some() && n.annotations().get(OWN_IPV4_ANNOTATION) != Some(&own) {
            let patch = json!({ "metadata": { "annotations": { OWN_IPV4_ANNOTATION: own } } });
            nodes
                .patch(&name, &PatchParams::default(), &Patch::Merge(&patch))
                .await?;
            tracing::info!(node = %name, %own, "the server's own addresses");
            crate::visitors::follow(client).await;
        }
        if fresh {
            continue;
        }
        match parse_trace(&out).ok_or_else(|| {
            anyhow::anyhow!("no public or Tailscale address found. Check that this server can reach the internet")
        }) {
            Ok(found) => {
                // The one address for location: IPv4 when there is one (GeoIP knows it better).
                let ip = found
                    .v4
                    .clone()
                    .or_else(|| found.v6.clone())
                    .unwrap_or_default();
                let country = found.country.clone();
                let tailnet = found.tailnet.clone().unwrap_or_default();
                // A family it no longer has is removed (null). Without a
                // lookup, what an earlier one found stays.
                let mut annotations = json!({
                    TAILNET_IPV4_ANNOTATION: tailnet, LOCATED_AT_ANNOTATION: now_ms().to_string(),
                    NIC_PUBLIC_IPV4_ANNOTATION: found.nic_public.join(","),
                    CLOUD_PUBLIC_IPV4_ANNOTATION: found.cloud.clone().unwrap_or_default(),
                    LOCATED_BOOT_ANNOTATION: boot,
                });
                if url.is_some() {
                    annotations[PUBLIC_IP_ANNOTATION] = json!(ip);
                    annotations[PUBLIC_IPV4_ANNOTATION] = json!(found.v4);
                    annotations[PUBLIC_IPV6_ANNOTATION] = json!(found.v6);
                    annotations[PUBLIC_COUNTRY_ANNOTATION] = json!(country);
                }
                let patch = json!({ "metadata": { "annotations": annotations } });
                nodes
                    .patch(&name, &PatchParams::default(), &Patch::Merge(&patch))
                    .await?;
                tracing::info!(node = %name, %ip, %country, %tailnet, cloud = ?found.cloud, "located server");
            }
            Err(e) => tracing::warn!(node = %name, error = %e, "couldn't locate server"),
        }
    }
    Ok(())
}

/// What a lookup found: the public address over each family, the country,
/// and the server's Tailscale IPv4 address.
#[derive(Debug, PartialEq)]
struct Found {
    v4: Option<String>,
    v6: Option<String>,
    country: String,
    tailnet: Option<String>,
    /// Public IPv4 addresses on its own network cards.
    nic_public: Vec<String>,
    /// The public IPv4 address its cloud maps to it.
    cloud: Option<String>,
}

/// What `script` prints on one server.
async fn look(client: &Client, node: &str, script: &str, url: Option<&str>) -> anyhow::Result<String> {
    let pods: Api<Pod> = Api::namespaced(client.clone(), NS);
    let name = format!(
        "pyo-locate-{}",
        node.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(40)
            .collect::<String>()
            .to_lowercase()
    );
    let _ = pods.delete(&name, &DeleteParams::default()).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let pod: Pod = serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": { "name": name, "labels": { "app.kubernetes.io/managed-by": MANAGER, "app.kubernetes.io/name": "pyo-locate" } },
        "spec": {
            "nodeName": node, "hostNetwork": true, "restartPolicy": "Never",
            "tolerations": [{ "operator": "Exists" }],
            "containers": [{
                "name": "locate", "image": IMAGE,
                "command": ["sh", "-c", script, "locate", url.unwrap_or("")],
                "resources": { "limits": { "cpu": "100m", "memory": "32Mi" } },
                "securityContext": { "runAsNonRoot": true, "runAsUser": 65534, "runAsGroup": 65534, "allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "capabilities": { "drop": ["ALL"] } },
            }],
        },
    }))?;
    pods.create(&PostParams::default(), &pod).await?;
    let result = async {
        for _ in 0..60 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let status = pods.get(&name).await?.status.unwrap_or_default();
            // A container that can't start (bad image, config) won't get better: say why.
            if let Some(w) = status
                .container_statuses
                .iter()
                .flatten()
                .find_map(|c| c.state.as_ref()?.waiting.as_ref())
                && matches!(
                    w.reason.as_deref(),
                    Some(
                        "CreateContainerConfigError"
                            | "ErrImagePull"
                            | "ImagePullBackOff"
                            | "InvalidImageName"
                    )
                )
            {
                anyhow::bail!(
                    "{}: {}",
                    w.reason.clone().unwrap_or_default(),
                    w.message.clone().unwrap_or_default()
                );
            }
            let phase = status.phase.unwrap_or_default();
            match phase.as_str() {
                "Succeeded" => {
                    return Ok(pods.logs(&name, &LogParams::default()).await?);
                }
                "Failed" => {
                    anyhow::bail!("the lookup failed. Check that this server can reach the internet")
                }
                _ => {}
            }
        }
        anyhow::bail!("timed out")
    }
    .await;
    let _ = pods.delete(&name, &DeleteParams::default()).await;
    result
}

/// "a 3: tailscale0 inet 100.64.0.2/32 …\nv4 ip=203.0.113.7\nv4 loc=DE\n
/// v6 ip=2001:db8::7\n…": each family's public address (if it answered),
/// the country and the Tailscale address. An answer that is just the
/// address ("v4 203.0.113.7") counts too. None when nothing was found.
fn parse_trace(out: &str) -> Option<Found> {
    let field = |fam: &str, k: &str| {
        out.lines()
            .find_map(|l| l.strip_prefix(&format!("{fam} {k}=")))
            .map(|v| v.trim().to_owned())
    };
    let ip = |fam: &str, v6: bool| {
        let fits = |ip: &String| {
            ip.parse::<std::net::IpAddr>()
                .is_ok_and(|a| a.is_ipv6() == v6)
        };
        field(fam, "ip").filter(fits).or_else(|| {
            out.lines()
                .filter_map(|l| l.strip_prefix(&format!("{fam} ")))
                .map(|v| v.trim().to_owned())
                .find(fits)
        })
    };
    let (v4, v6) = (ip("v4", false), ip("v6", true));
    let tailnet = tailnet_of(out);
    let nic_public = nic_public_of(out);
    let cloud = cloud_of(out, v4.as_deref());
    if v4.is_none() && v6.is_none() && tailnet.is_none() && nic_public.is_empty() && cloud.is_none()
    {
        return None;
    }
    let country = field("v4", "loc")
        .or_else(|| field("v6", "loc"))
        .filter(|c| c.len() == 2)
        .unwrap_or_default();
    Some(Found {
        v4,
        v6,
        country,
        tailnet,
        nic_public,
        cloud,
    })
}

/// A public IPv4 address: not private, tailnet/CGNAT, loopback,
/// link-local, unspecified, broadcast or multicast.
pub fn public_v4(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>().is_ok_and(|a| {
        let [x, y, ..] = a.octets();
        !(a.is_private()
            || a.is_loopback()
            || a.is_link_local()
            || a.is_unspecified()
            || a.is_broadcast()
            || a.is_multicast()
            || x >= 240
            || x == 0
            || (x == 100 && (64..=127).contains(&y)))
    })
}

/// The public IPv4 address the cloud's metadata named ("c " lines), or on
/// Oracle Cloud ("c oracle", its metadata has none) the one the lookup
/// found over IPv4 (`v4`).
fn cloud_of(out: &str, v4: Option<&str>) -> Option<String> {
    let said: Vec<&str> = out
        .lines()
        .filter_map(|l| l.strip_prefix("c "))
        .map(str::trim)
        .collect();
    said.iter()
        .find(|ip| public_v4(ip))
        .map(|ip| (*ip).to_owned())
        .or_else(|| {
            said.contains(&"oracle")
                .then_some(v4)
                .flatten()
                .filter(|ip| public_v4(ip))
                .map(str::to_owned)
        })
}

/// The server's own IPv4 addresses ("a " lines of `ip -4 -o addr`), each
/// with its line.
fn own_addresses(out: &str) -> impl Iterator<Item = (&str, String)> {
    out.lines()
        .filter_map(|l| l.strip_prefix("a "))
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            words.find(|w| *w == "inet")?;
            let ip = words.next()?.split('/').next()?.to_owned();
            Some((l, ip))
        })
}

/// The public IPv4 addresses among the server's own: not private,
/// tailnet/CGNAT, loopback, link-local or unspecified.
fn nic_public_of(out: &str) -> Vec<String> {
    let mut ips: Vec<String> = own_addresses(out)
        .map(|(_, ip)| ip)
        .filter(|ip| public_v4(ip))
        .collect();
    ips.dedup();
    ips
}

/// Networks a server makes for its own containers: Kubernetes' (whichever
/// plugin runs it), Docker's, Podman's and libvirt's.
fn container_network(interface: &str) -> bool {
    let docker_bridge = |rest: &str| rest.len() == 12 && rest.chars().all(|c| c.is_ascii_hexdigit());
    interface.strip_prefix("br-").is_some_and(docker_bridge)
        || [
            "veth", "cni", "flannel", "kube-", "nodelocaldns", "cali", "vxlan.calico", "tunl", "cilium", "lxc",
            "weave", "docker", "podman", "virbr",
        ]
        .iter()
        .any(|p| interface.starts_with(p))
}

/// The server's own addresses a visitor can arrive on. Sorted, once each.
fn own_of(out: &str) -> Vec<String> {
    let mut ips: Vec<String> = own_addresses(out)
        .filter(|(line, _)| !line.split_whitespace().nth(1).is_some_and(container_network))
        .map(|(_, ip)| ip)
        .filter(|ip| pyo_proto::system::visitor_v4(ip))
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

/// The Tailscale address among the server's own: on its tailscale
/// interface first, else any in Tailscale's range.
fn tailnet_of(out: &str) -> Option<String> {
    let addrs: Vec<(&str, String)> = own_addresses(out)
        .filter(|(_, ip)| tailnet_v4(ip))
        .collect();
    addrs
        .iter()
        .find(|(l, _)| l.contains("tailscale"))
        .or(addrs.first())
        .map(|(_, ip)| ip.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server's own addresses: every one a visitor can arrive on,
    /// whichever card it's on, and none of its containers' networks.
    #[test]
    fn own_addresses_of_a_server() {
        let out = "a 1: lo    inet 127.0.0.1/8 scope host lo\na 1: lo    inet 198.51.100.9/32 scope global lo\n\
            a 2: eth0    inet 203.0.113.7/24 brd 203.0.113.255 scope global eth0\n\
            a 2: eth0    inet 198.51.100.7/32 scope global eth0\n\
            a 3: br-ex    inet 192.168.1.5/24 scope global br-ex\na 4: eth1    inet 10.0.0.2/16 scope global eth1\n\
            a 4: eth1    inet 169.254.9.9/16 scope link eth1\na 5: tailscale0    inet 100.64.0.2/32 scope global tailscale0\n\
            a 6: cni0    inet 10.42.0.1/24 scope global cni0\na 7: flannel.1    inet 10.42.0.0/32 scope global flannel.1\n\
            a 8: docker0    inet 172.17.0.1/16 scope global docker0\na 9: br-0123456789ab    inet 172.18.0.1/16 scope global br-0123456789ab\n\
            a 10: kube-ipvs0    inet 10.43.0.1/32 scope global kube-ipvs0\na 11: wg0    inet 10.9.0.1/24 scope global wg0\n\
            a 2: eth0    inet 203.0.113.7/24 scope global eth0\nv4 ip=203.0.113.99\nc 203.0.113.98\n";
        assert_eq!(
            own_of(out),
            ["10.0.0.2", "10.9.0.1", "192.168.1.5", "198.51.100.7", "198.51.100.9", "203.0.113.7"]
        );
        assert!(own_of("v4 ip=203.0.113.99\n").is_empty());
        // The short look prints what the full one starts with.
        assert!(SCRIPT.starts_with(&format!("{OWN_SCRIPT}\n")));
    }

    #[test]
    fn trace() {
        let both = "v4 fl=123\nv4 ip=203.0.113.7\nv4 loc=DE\nv6 ip=2001:db8::7\nv6 loc=DE\n";
        assert_eq!(
            parse_trace(both),
            Some(Found {
                v4: Some("203.0.113.7".into()),
                v6: Some("2001:db8::7".into()),
                country: "DE".into(),
                tailnet: None,
                nic_public: vec![],
                cloud: None
            })
        );
        let v6_only = "v6 ip=2001:db8::7\nv6 loc=SG\n";
        assert_eq!(
            parse_trace(v6_only),
            Some(Found {
                v4: None,
                v6: Some("2001:db8::7".into()),
                country: "SG".into(),
                tailnet: None,
                nic_public: vec![],
                cloud: None
            })
        );
        assert_eq!(parse_trace("nope"), None);
        // A family whose request failed (no IPv6 here): just the other.
        assert_eq!(
            parse_trace("v4 ip=203.0.113.31\nv4 loc=SG\n"),
            Some(Found {
                v4: Some("203.0.113.31".into()),
                v6: None,
                country: "SG".into(),
                tailnet: None,
                nic_public: vec![],
                cloud: None
            })
        );
        // A lookup answering with just the address.
        assert_eq!(
            parse_trace("v4 203.0.113.31\n"),
            Some(Found {
                v4: Some("203.0.113.31".into()),
                v6: None,
                country: String::new(),
                tailnet: None,
                nic_public: vec![],
                cloud: None
            })
        );
        // An IPv4 answer over IPv6 (no IPv6 route, a proxy) isn't an IPv6 address.
        assert_eq!(parse_trace("v6 203.0.113.31\n"), None);
    }

    /// What the pod printed on a cloud server behind NAT, on a tailnet.
    #[test]
    fn tailnet_and_public_addresses() {
        let out = "a 1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever\n\
                   a 2: eth0    inet 10.3.8.13/22 brd 10.3.11.255 scope global eth0\\       valid_lft forever\n\
                   a 3: tailscale0    inet 100.64.0.2/32 scope global tailscale0\\       valid_lft forever\n\
                   a 5: cni0    inet 10.42.0.1/24 brd 10.42.0.255 scope global cni0\n\
                   v4 ip=203.0.113.31\nv4 loc=SG\n";
        assert_eq!(
            parse_trace(out),
            Some(Found {
                v4: Some("203.0.113.31".into()),
                v6: None,
                country: "SG".into(),
                tailnet: Some("100.64.0.2".into()),
                nic_public: vec![],
                cloud: None
            })
        );
        // No internet (or the lookup off): the Tailscale address alone.
        let tailnet_only = "a 3: tailscale0    inet 100.64.0.2/32 scope global tailscale0\n";
        assert_eq!(
            parse_trace(tailnet_only).unwrap().tailnet.as_deref(),
            Some("100.64.0.2")
        );
        // A server with its public address on its own network card.
        let direct = "a 1: lo    inet 127.0.0.1/8 scope host lo\n\
                      a 2: eth0    inet 203.0.113.7/24 brd 203.0.113.255 scope global eth0\n\
                      a 3: eth1    inet 10.0.0.4/24 scope global eth1\n\
                      a 4: tailscale0    inet 100.64.0.9/32 scope global tailscale0\n\
                      v4 ip=203.0.113.7\nv4 loc=DE\n";
        assert_eq!(parse_trace(direct).unwrap().nic_public, ["203.0.113.7"]);
        // Even with the lookup off.
        assert_eq!(
            parse_trace("a 2: eth0    inet 203.0.113.7/24 scope global eth0\n")
                .unwrap()
                .nic_public,
            ["203.0.113.7"]
        );
        // Not on a tailnet, no internet: nothing found.
        assert_eq!(
            parse_trace("a 2: eth0    inet 10.3.8.13/22 scope global eth0\n"),
            None
        );
        // Another interface name (userspace networking): any address in its range.
        assert_eq!(
            tailnet_of("a 4: ts0    inet 100.64.0.9/32 scope global ts0\n").as_deref(),
            Some("100.64.0.9")
        );
        assert!(tailnet_v4("100.127.0.1") && !tailnet_v4("100.128.0.1") && !tailnet_v4("10.0.0.1"));
    }

    /// What the pod printed on cloud servers behind 1:1 NAT.
    #[test]
    fn the_clouds_public_ip() {
        // Tencent Cloud: a private card, the metadata names the public IP.
        let tencent = "a 2: eth0    inet 10.3.8.13/22 brd 10.3.11.255 scope global eth0\n\
                       c 43.156.1.2\nv4 ip=43.156.1.2\nv4 loc=SG\n";
        let f = parse_trace(tencent).unwrap();
        assert_eq!(f.cloud.as_deref(), Some("43.156.1.2"));
        assert!(f.nic_public.is_empty());
        // Even with the lookup off: the metadata is the cloud's own.
        assert_eq!(
            parse_trace("a 2: ens5    inet 172.31.5.10/20 scope global ens5\nc 3.120.1.2\n")
                .unwrap()
                .cloud
                .as_deref(),
            Some("3.120.1.2")
        );
        // A home server: only the trace, no cloud IP (that's the router's).
        assert_eq!(
            parse_trace("a 2: eth0    inet 192.168.1.5/24 scope global eth0\nv4 ip=81.2.69.160\n")
                .unwrap()
                .cloud,
            None
        );
        // Oracle Cloud: its metadata has no public IP, the trace's counts.
        let oracle =
            "a 2: enp0s6    inet 10.0.0.37/24 scope global enp0s6\nc oracle\nv4 ip=129.146.1.2\n";
        assert_eq!(
            parse_trace(oracle).unwrap().cloud.as_deref(),
            Some("129.146.1.2")
        );
        assert_eq!(parse_trace("c oracle\n"), None);
        // An error page, a private or a reserved address isn't one.
        for junk in [
            "c <html>",
            "c 10.3.8.13",
            "c 100.64.0.2",
            "c 999.1.2.3",
            "c 250.1.2.3",
        ] {
            assert_eq!(cloud_of(junk, None), None, "{junk}");
        }
    }

    /// The pod's script asks every cloud for a second at most, and never
    /// has the lookup URL in it.
    #[test]
    fn the_script_asks_the_clouds_briefly() {
        for host in [
            "m=169.254.169.254",
            "/latest/meta-data/public-ipv4",
            "computeMetadata",
            "Metadata: true",
            "100.100.100.200",
            "169.254.0.23",
            "169.254.42.42",
            "Bearer Oracle",
        ] {
            assert!(SCRIPT.contains(host), "{host}");
        }
        let asks = SCRIPT.matches("curl -fsS").count();
        assert_eq!(asks, SCRIPT.matches("curl -fsS -m 1 ").count());
        assert!(!SCRIPT.contains("cloudflare"));
    }

    /// The script itself (sh), with the server's commands stubbed: `ip`,
    /// and `curl` answering as Tencent Cloud's metadata does (no other
    /// cloud's), then as Oracle Cloud's.
    #[test]
    fn the_script_finds_the_clouds_public_ip() {
        let dir = std::env::temp_dir().join(format!("pyo-locate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stub = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        stub(
            "ip",
            "echo '2: eth0    inet 10.3.8.13/22 brd 10.3.11.255 scope global eth0'",
        );
        let run = |cloud: &str| {
            stub(
                "curl",
                &format!(
                    r#"for a; do url=$a; done
case "{cloud}:$url" in
  tencent:http://169.254.0.23/latest/meta-data/public-ipv4) printf 43.156.1.2 ;;
  oracle:http://169.254.169.254/opc/v2/instance/id) printf ocid1.instance ;;
  *:https://trace.example/) printf 'ip=129.146.1.2\nloc=US\n' ;;
  *) exit 7 ;;
esac"#
                ),
            );
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(SCRIPT)
                .arg("locate")
                .arg(if cloud == "oracle" {
                    "https://trace.example/"
                } else {
                    ""
                })
                .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let out = run("tencent");
        assert!(out.contains("\nc 43.156.1.2\n"), "{out}");
        let f = parse_trace(&out).unwrap();
        assert_eq!(f.cloud.as_deref(), Some("43.156.1.2"));
        assert_eq!(f.v4, None);
        let out = run("oracle");
        assert_eq!(
            parse_trace(&out).unwrap().cloud.as_deref(),
            Some("129.146.1.2"),
            "{out}"
        );
        // Nowhere: no cloud IP.
        let out = run("none");
        assert_eq!(parse_trace(&out), None, "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lookup_can_change_or_be_off() {
        assert_eq!(lookup_url(None).as_deref(), Some(LOOKUP));
        assert_eq!(lookup_url(Some(" ")).as_deref(), Some(LOOKUP));
        assert_eq!(lookup_url(Some("off")), None);
        assert_eq!(lookup_url(Some("OFF")), None);
        assert_eq!(
            lookup_url(Some("https://api.ipify.org")).as_deref(),
            Some("https://api.ipify.org")
        );
    }
}
