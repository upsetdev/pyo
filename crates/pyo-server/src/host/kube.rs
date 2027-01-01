//! Kubernetes through the machine's own tool: `k3s kubectl` on a server,
//! or `kubectl` with the person's `KUBECONFIG` (an uninstall from
//! elsewhere). JSON is read with serde_json, not jsonpath.

use serde_json::Value;

use crate::sys::{Ctx, Out};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kube {
    /// `k3s kubectl`, on the cluster's server.
    K3s,
    /// `kubectl`, with its own config.
    Kubectl,
}

/// Pyo on the machine it runs on, asked with [`Kube::pyo_here`].
pub const PYO_HERE: &str = "http://127.0.0.1:8000";

impl Kube {
    pub fn run(self, ctx: &Ctx, args: &[&str]) -> Out {
        let mut argv: Vec<&str> = match self {
            Kube::K3s => vec!["k3s", "kubectl"],
            Kube::Kubectl => vec!["kubectl"],
        };
        argv.extend_from_slice(args);
        ctx.run(&argv)
    }

    /// curl's `--connect-to` for [`PYO_HERE`]: Pyo's own address in the
    /// cluster. A service with public port 8000 takes this machine's port
    /// 8000, 127.0.0.1 included, never this. None when it isn't known: then
    /// Pyo isn't asked at all.
    pub fn pyo_here(self, ctx: &Ctx) -> Option<String> {
        let out = self.run(ctx, &["-n", "pyo-system", "get", "service", "pyo", "-o", "jsonpath={.spec.clusterIP}"]);
        let ip: std::net::IpAddr = out.text().trim().parse().ok().filter(|_| out.ok)?;
        Some(format!("127.0.0.1:8000:{}", std::net::SocketAddr::new(ip, 8000)))
    }

    /// Whether `get <args>` finds it.
    pub fn has(self, ctx: &Ctx, args: &[&str]) -> bool {
        let mut a = vec!["get"];
        a.extend_from_slice(args);
        self.run(ctx, &a).ok
    }

    /// `get <args> -o json`, when it answers.
    pub fn json(self, ctx: &Ctx, args: &[&str]) -> Option<Value> {
        let mut a = vec!["get"];
        a.extend_from_slice(args);
        a.extend(["-o", "json"]);
        let out = self.run(ctx, &a);
        if !out.ok {
            return None;
        }
        serde_json::from_slice(&out.stdout).ok()
    }

    /// The items of a list.
    pub fn items(self, ctx: &Ctx, args: &[&str]) -> Vec<Value> {
        self.json(ctx, args)
            .and_then(|v| v["items"].as_array().cloned())
            .unwrap_or_default()
    }

    /// The API server answers.
    pub fn ready(self, ctx: &Ctx) -> bool {
        self.run(ctx, &["get", "--raw=/readyz", "--request-timeout=10s"]).ok
    }
}

/// An object's label.
pub fn label<'a>(v: &'a Value, key: &str) -> &'a str {
    v["metadata"]["labels"][key].as_str().unwrap_or("")
}

pub fn name(v: &Value) -> &str {
    v["metadata"]["name"].as_str().unwrap_or("")
}

pub fn namespace(v: &Value) -> &str {
    v["metadata"]["namespace"].as_str().unwrap_or("")
}
