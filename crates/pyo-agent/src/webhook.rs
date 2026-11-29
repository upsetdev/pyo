//! Admission webhooks that don't answer yet. Right after a cluster's
//! connect command (Refresh this cluster) installs or restarts cert-manager,
//! its webhook takes up to a minute or two to serve. Until then the API
//! server refuses every write it checks (Certificates, Issuers) with "failed
//! calling webhook", "no endpoints available" or "context deadline exceeded".
//! Such a write is tried again with backoff instead of failing the deploy.
//! A webhook that answered and denied the write is never tried again.

use std::{future::Future, time::Duration};

/// Progress lines for the deployment's log while a write waits.
pub type Progress = tokio::sync::mpsc::UnboundedSender<String>;

#[cfg(not(test))]
const UNIT: Duration = Duration::from_secs(1);
#[cfg(test)]
const UNIT: Duration = Duration::from_millis(10);

/// The first wait: 2 s, doubling to [`MAX_WAIT`].
const FIRST_WAIT: u32 = 2;
/// The longest single wait: 16 s.
const MAX_WAIT: u32 = 16;
/// How long a write may wait in all: about 2 minutes.
const WINDOW: u32 = 120;

/// Whether a write's error is a webhook that isn't answering (yet), not
/// one that checked the write and denied it.
pub fn unavailable(e: &kube::Error) -> bool {
    match e {
        kube::Error::Api(s) => s.code >= 500 && unavailable_message(&s.message),
        _ => false,
    }
}

/// [`unavailable`] for an error's message.
pub fn unavailable_message(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    if m.contains("denied the request") {
        return false;
    }
    [
        "failed calling webhook",
        "failed to call webhook",
        "no endpoints available for service",
        "context deadline exceeded",
    ]
    .iter()
    .any(|t| m.contains(t))
}

/// cert-manager's webhook checks these, or the error names it.
fn cert_manager(kind: &str, message: &str) -> bool {
    matches!(kind, "Certificate" | "Issuer" | "ClusterIssuer")
        || message.to_ascii_lowercase().contains("cert-manager")
}

/// The deployment's progress line while a write of `kind` waits.
pub fn waiting_line(kind: &str, e: &kube::Error) -> String {
    if cert_manager(kind, &e.to_string()) {
        "Waiting for the cluster's certificate service to start".into()
    } else {
        "Waiting for the cluster's services to start".into()
    }
}

/// What the deploy says when the write still can't go through.
pub fn gave_up(kind: &str, e: &kube::Error) -> String {
    if cert_manager(kind, &e.to_string()) {
        "The cluster's certificate service (cert-manager) didn't start within 2 minutes. Check that its pods run (kubectl -n cert-manager get pods), then deploy again.".into()
    } else {
        format!(
            "A service on the cluster that checks {kind} objects didn't start within 2 minutes. Deploy again in a few minutes. If it fails again, run the command under Refresh this cluster in the cluster's settings."
        )
    }
}

/// The wait before the next try, after `tries` waits and `elapsed` in
/// all, or None once the window is used up.
fn next_wait(tries: u32, elapsed: Duration) -> Option<Duration> {
    let wait = UNIT * FIRST_WAIT.saturating_mul(1 << tries.min(8)).min(MAX_WAIT);
    (elapsed + wait <= UNIT * WINDOW).then_some(wait)
}

/// `write` until it isn't refused by a webhook that's unavailable, or the
/// window is over (its last error then). The first wait sends one line to
/// `progress`.
pub async fn retrying<T, F, Fut>(
    kind: &str,
    progress: Option<&Progress>,
    mut write: F,
) -> kube::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = kube::Result<T>>,
{
    let started = tokio::time::Instant::now();
    let mut tries = 0;
    loop {
        match write().await {
            Err(e) if unavailable(&e) => {
                let Some(wait) = next_wait(tries, started.elapsed()) else {
                    tracing::warn!(error = %e, kind, "an admission webhook still doesn't answer");
                    return Err(e);
                };
                if tries == 0
                    && let Some(p) = progress
                {
                    let _ = p.send(waiting_line(kind, &e));
                }
                tracing::info!(error = %e, kind, wait = ?wait, "an admission webhook doesn't answer yet; trying again");
                tries += 1;
                tokio::time::sleep(wait).await;
            }
            r => return r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    };

    fn api_error(code: u16, message: &str) -> kube::Error {
        let reason = if code == 500 {
            "InternalError"
        } else {
            "Invalid"
        };
        kube::Error::Api(Box::new(
            serde_json::from_value(serde_json::json!({
                "status": "Failure", "code": code, "message": message, "reason": reason,
            }))
            .unwrap(),
        ))
    }

    const REFUSED: &str = r#"Internal error occurred: failed calling webhook "webhook.cert-manager.io": failed to call webhook: Post "https://cert-manager-webhook.cert-manager.svc:443/validate?timeout=30s": dial tcp 10.43.12.7:443: connect: connection refused"#;
    const NO_ENDPOINTS: &str = r#"Internal error occurred: failed calling webhook "webhook.cert-manager.io": failed to call webhook: Post "https://cert-manager-webhook.cert-manager.svc:443/validate?timeout=30s": no endpoints available for service "cert-manager-webhook""#;
    const DEADLINE: &str = r#"Internal error occurred: failed calling webhook "webhook.cert-manager.io": failed to call webhook: Post "https://cert-manager-webhook.cert-manager.svc:443/validate?timeout=30s": context deadline exceeded"#;

    #[test]
    fn webhooks_not_answering_are_waited_for() {
        for m in [REFUSED, NO_ENDPOINTS, DEADLINE] {
            assert!(unavailable(&api_error(500, m)), "{m}");
        }
        assert!(unavailable(&api_error(504, "context deadline exceeded")));
        assert!(unavailable(&api_error(
            500,
            r#"no endpoints available for service "cert-manager-webhook""#
        )));
    }

    #[test]
    fn real_validation_errors_are_not_waited_for() {
        // The webhook answered and denied the write.
        assert!(!unavailable(&api_error(
            400,
            r#"admission webhook "webhook.cert-manager.io" denied the request: spec.dnsNames: Invalid value"#
        )));
        // Even as a 500, a denial isn't waited for.
        assert!(!unavailable(&api_error(
            500,
            r#"admission webhook "webhook.cert-manager.io" denied the request: context deadline exceeded"#
        )));
        assert!(!unavailable(&api_error(
            422,
            r#"Certificate.cert-manager.io "x" is invalid: spec.secretName: Required value"#
        )));
        // Pyo's admission policy (in the API server, no webhook).
        assert!(!unavailable(&api_error(
            403,
            "ValidatingAdmissionPolicy 'pyo-agent' with binding 'pyo-agent' denied request"
        )));
        // A 4xx with a webhook-like word in it.
        assert!(!unavailable(&api_error(400, "failed calling webhook")));
        assert!(!unavailable(&kube::Error::Service("no answer".into())));
    }

    #[test]
    fn waits_double_up_to_16_seconds_for_about_2_minutes() {
        let mut elapsed = Duration::ZERO;
        let mut waits = vec![];
        while let Some(w) = next_wait(waits.len() as u32, elapsed) {
            waits.push((w.as_millis() / UNIT.as_millis()) as u32);
            elapsed += w;
        }
        assert_eq!(waits, [2, 4, 8, 16, 16, 16, 16, 16, 16]);
        let total: u32 = waits.iter().sum();
        assert!((100..=120).contains(&total), "{total}");
    }

    #[test]
    fn cert_manager_says_so() {
        let e = api_error(500, REFUSED);
        assert_eq!(
            waiting_line("Certificate", &e),
            "Waiting for the cluster's certificate service to start"
        );
        assert!(gave_up("Certificate", &e).contains("kubectl -n cert-manager get pods"));
        let other = api_error(
            500,
            r#"failed calling webhook "x.example.com": connection refused"#,
        );
        assert_eq!(
            waiting_line("HTTPRoute", &other),
            "Waiting for the cluster's services to start"
        );
        assert!(gave_up("HTTPRoute", &other).contains("HTTPRoute objects"));
    }

    /// Refused twice while the webhook starts, then accepted: the write
    /// goes through, with one progress line.
    #[tokio::test]
    async fn a_write_refused_twice_then_accepted_goes_through() {
        let calls = Arc::new(AtomicU32::new(0));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let r = retrying("Certificate", Some(&tx), || {
            let calls = calls.clone();
            async move {
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => Err(api_error(500, NO_ENDPOINTS)),
                    1 => Err(api_error(500, REFUSED)),
                    _ => Ok("applied"),
                }
            }
        })
        .await;
        assert_eq!(r.unwrap(), "applied");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        drop(tx);
        let mut lines = vec![];
        while let Some(l) = rx.recv().await {
            lines.push(l);
        }
        assert_eq!(
            lines,
            ["Waiting for the cluster's certificate service to start"]
        );
    }

    #[tokio::test]
    async fn a_denied_write_is_not_tried_again() {
        let calls = Arc::new(AtomicU32::new(0));
        let r: kube::Result<()> = retrying("Certificate", None, || {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(api_error(
                    400,
                    r#"admission webhook "webhook.cert-manager.io" denied the request: bad"#,
                ))
            }
        })
        .await;
        assert!(r.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_webhook_that_never_starts_fails_after_the_window() {
        let calls = Arc::new(AtomicU32::new(0));
        let started = tokio::time::Instant::now();
        let r: kube::Result<()> = retrying("Certificate", None, || {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(api_error(500, REFUSED))
            }
        })
        .await;
        assert!(unavailable(&r.unwrap_err()));
        // It stops only once another 16 s wait wouldn't fit: never early,
        // however slow the machine. At most the 9 waits of the schedule.
        assert!(started.elapsed() > UNIT * (WINDOW - MAX_WAIT));
        let calls = calls.load(Ordering::SeqCst);
        assert!((2..=10).contains(&calls), "{calls}");
    }
}
