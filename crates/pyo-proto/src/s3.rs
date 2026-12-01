//! S3 requests to a cluster's store for static sites (system.rs
//! `STATIC_STORE_*`): Signature Version 4 over host, x-amz-content-sha256
//! and x-amz-date, path-style, as pyo-api's backup.rs signs for Pyo's own
//! store. The builder puts a site's files with it, `pyo-static` reads them
//! and the agent deletes them.

use sha2::{Digest, Sha256};

/// The SHA-256 of nothing: what a request without a body is signed with.
pub const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// A key of the store: its access key and secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub id: String,
    pub secret: String,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// HMAC-SHA256 (RFC 2104).
fn hmac(key: &[u8], msg: &[u8]) -> Vec<u8> {
    const BLOCK: usize = 64;
    let mut k = if key.len() > BLOCK {
        Sha256::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    k.resize(BLOCK, 0);
    let pad = |b: u8| k.iter().map(|x| x ^ b).collect::<Vec<u8>>();
    let mut inner = Sha256::new();
    inner.update(pad(0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().to_vec()
}

/// RFC 3986 encoding, as SigV4 wants it ('/' kept in paths).
pub fn enc(s: &str, path: bool) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b'/' if path => "/".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// "20261130T010523Z" for a time in milliseconds.
pub fn amz_date(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.strftime("%Y%m%dT%H%M%SZ").to_string())
        .unwrap_or_default()
}

/// The Authorization header for a request (path and query already
/// encoded, the query's pairs sorted), its body given by its SHA-256.
#[allow(clippy::too_many_arguments)]
pub fn authorization(
    method: &str,
    host: &str,
    path: &str,
    query: &str,
    payload_sha256: &str,
    amz_date: &str,
    region: &str,
    key: &Key,
) -> String {
    let date = &amz_date[..8.min(amz_date.len())];
    let canonical = format!(
        "{method}\n{path}\n{query}\nhost:{host}\nx-amz-content-sha256:{payload_sha256}\nx-amz-date:{amz_date}\n\nhost;x-amz-content-sha256;x-amz-date\n{payload_sha256}"
    );
    let scope = format!("{date}/{region}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let k = hmac(format!("AWS4{}", key.secret).as_bytes(), date.as_bytes());
    let k = hmac(&k, region.as_bytes());
    let k = hmac(&k, b"s3");
    let k = hmac(&k, b"aws4_request");
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={}",
        key.id,
        hex(&hmac(&k, to_sign.as_bytes()))
    )
}

/// The headers of a signed request for `object` in `bucket` at `base`
/// ("http://host:port"), now: (name, value) pairs, and its URL.
pub fn signed(
    method: &str,
    base: &str,
    bucket: &str,
    object: &str,
    payload_sha256: &str,
    region: &str,
    key: &Key,
) -> (String, Vec<(&'static str, String)>) {
    let host = base
        .trim_end_matches('/')
        .split_once("://")
        .map_or(base, |(_, h)| h)
        .to_owned();
    let path = if object.is_empty() {
        format!("/{bucket}")
    } else {
        enc(&format!("/{bucket}/{object}"), true)
    };
    let date = amz_date(crate::now_ms());
    let auth = authorization(method, &host, &path, "", payload_sha256, &date, region, key);
    (
        format!("{}{path}", base.trim_end_matches('/')),
        vec![
            ("x-amz-date", date),
            ("x-amz-content-sha256", payload_sha256.to_owned()),
            ("authorization", auth),
        ],
    )
}

/// A new key for the store, made here (Garage imports it): "GK" and 24 hex
/// digits, and a 64-digit secret.
#[cfg(feature = "command-signing")]
pub fn new_key() -> Key {
    Key {
        id: format!("GK{}", random_hex(12)),
        secret: random_hex(32),
    }
}

/// `n` random bytes, as hex.
#[cfg(feature = "command-signing")]
pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b);
    hex(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc_4231() {
        // Test case 2.
        assert_eq!(
            hex(&hmac(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // A key longer than a block is hashed first (test case 6).
        assert_eq!(
            hex(&hmac(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn requests_are_signed_for_their_object_and_time() {
        assert_eq!(amz_date(1_793_408_723_000), "20261031T010523Z");
        assert_eq!(enc("/b/sites/a b/c~d", true), "/b/sites/a%20b/c~d");
        let key = Key {
            id: "GK1".into(),
            secret: "s".into(),
        };
        let a = authorization(
            "GET",
            "h:3900",
            "/b/o",
            "",
            EMPTY_SHA256,
            "20261031T010523Z",
            "garage",
            &key,
        );
        assert!(a.starts_with("AWS4-HMAC-SHA256 Credential=GK1/20261031/garage/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="));
        // Another object, time or key signs differently.
        assert_ne!(
            a,
            authorization(
                "GET",
                "h:3900",
                "/b/p",
                "",
                EMPTY_SHA256,
                "20261031T010523Z",
                "garage",
                &key
            )
        );
        assert_ne!(
            a,
            authorization(
                "GET",
                "h:3900",
                "/b/o",
                "",
                EMPTY_SHA256,
                "20261031T010524Z",
                "garage",
                &key
            )
        );
        let (url, headers) = signed(
            "PUT",
            "http://h:3900",
            "b",
            "sites/d 1/x.html",
            EMPTY_SHA256,
            "garage",
            &key,
        );
        assert_eq!(url, "http://h:3900/b/sites/d%201/x.html");
        assert_eq!(headers.len(), 3);
    }

    #[cfg(feature = "command-signing")]
    #[test]
    fn new_keys_have_garages_format() {
        let k = new_key();
        assert!(k.id.starts_with("GK") && k.id.len() == 26);
        assert_eq!(k.secret.len(), 64);
        assert_ne!(new_key(), k);
    }
}
