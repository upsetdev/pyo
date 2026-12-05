//! S3 requests to a cluster's stores: Pyo Storage (system.rs `STORAGE_*`)
//! and the old static sites' store (`STATIC_STORE_*`). Signature Version 4
//! over host, x-amz-content-sha256 and x-amz-date, path-style, as pyo-api's
//! backup.rs signs for Pyo's own store, and presigned GETs for an import's
//! Job. The builder puts a site's files with it, `pyo-static` reads them,
//! and the agent moves and deletes them and keeps imports' dumps.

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

/// [`signed`] with a query: its pairs, not encoded yet. For listing a
/// bucket and multipart uploads.
#[allow(clippy::too_many_arguments)]
pub fn signed_query(
    method: &str,
    base: &str,
    bucket: &str,
    object: &str,
    query: &[(&str, &str)],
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
    let query = canonical_query(query);
    let date = amz_date(crate::now_ms());
    let auth = authorization(method, &host, &path, &query, payload_sha256, &date, region, key);
    let url = if query.is_empty() {
        format!("{}{path}", base.trim_end_matches('/'))
    } else {
        format!("{}{path}?{query}", base.trim_end_matches('/'))
    };
    (
        url,
        vec![
            ("x-amz-date", date),
            ("x-amz-content-sha256", payload_sha256.to_owned()),
            ("authorization", auth),
        ],
    )
}

/// A query's pairs encoded and sorted, as SigV4 signs them.
fn canonical_query(query: &[(&str, &str)]) -> String {
    let mut q: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (enc(k, false), enc(v, false)))
        .collect();
    q.sort();
    q.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// The longest a presigned URL may last (SigV4's limit).
pub const PRESIGN_MAX_SECS: u64 = 7 * 24 * 3600;

/// A presigned GET of `object` in `bucket` at `base`, good for
/// `expires_secs` from `now_ms`: whoever has the URL reads the object, and
/// sends no Authorization header (the store refuses two ways to sign).
pub fn presigned_get(
    base: &str,
    bucket: &str,
    object: &str,
    region: &str,
    key: &Key,
    now_ms: i64,
    expires_secs: u64,
) -> String {
    let host = base
        .trim_end_matches('/')
        .split_once("://")
        .map_or(base, |(_, h)| h)
        .to_owned();
    let path = enc(&format!("/{bucket}/{object}"), true);
    format!(
        "{}{path}?{}",
        base.trim_end_matches('/'),
        presign_query(&host, &path, region, key, &amz_date(now_ms), expires_secs)
    )
}

/// The query of a presigned GET of `path` on `host`, with its signature.
fn presign_query(
    host: &str,
    path: &str,
    region: &str,
    key: &Key,
    amz_date: &str,
    expires_secs: u64,
) -> String {
    let date = &amz_date[..8.min(amz_date.len())];
    let scope = format!("{date}/{region}/s3/aws4_request");
    let credential = format!("{}/{scope}", key.id);
    let expires = expires_secs.min(PRESIGN_MAX_SECS).to_string();
    let query = canonical_query(&[
        ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
        ("X-Amz-Credential", &credential),
        ("X-Amz-Date", amz_date),
        ("X-Amz-Expires", &expires),
        ("X-Amz-SignedHeaders", "host"),
    ]);
    let canonical = format!("GET\n{path}\n{query}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let k = hmac(format!("AWS4{}", key.secret).as_bytes(), date.as_bytes());
    let k = hmac(&k, region.as_bytes());
    let k = hmac(&k, b"s3");
    let k = hmac(&k, b"aws4_request");
    format!(
        "{query}&X-Amz-Signature={}",
        hex(&hmac(&k, to_sign.as_bytes()))
    )
}

/// One object of a bucket's listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub key: String,
    pub size: u64,
    /// Without its quotes. An object uploaded in parts has "-" in it.
    pub etag: String,
}

/// A text of an XML answer, its entities read.
fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// What's between `<tag>` and `</tag>` in `xml`, the first time.
fn element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(&xml[start..end])
}

/// A ListObjectsV2 answer: its objects, and the token for the next page
/// when there's more.
pub fn parse_listing(xml: &str) -> (Vec<Listed>, Option<String>) {
    let mut out = vec![];
    for part in xml.split("<Contents>").skip(1) {
        let part = part.split("</Contents>").next().unwrap_or("");
        let Some(key) = element(part, "Key") else {
            continue;
        };
        out.push(Listed {
            key: unescape(key),
            size: element(part, "Size")
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0),
            etag: unescape(element(part, "ETag").unwrap_or(""))
                .trim_matches('"')
                .to_owned(),
        });
    }
    let more = element(xml, "IsTruncated").is_some_and(|t| t.trim() == "true");
    let next = element(xml, "NextContinuationToken")
        .map(unescape)
        .filter(|t| more && !t.is_empty());
    (out, next)
}

/// A multipart upload's id, from the answer that started it.
pub fn upload_id_of(xml: &str) -> Option<String> {
    element(xml, "UploadId")
        .map(unescape)
        .filter(|u| !u.is_empty())
}

/// The body that joins a multipart upload's parts (their ETags, in order).
pub fn complete_body(etags: &[String]) -> String {
    let mut out = String::from("<CompleteMultipartUpload>");
    for (i, etag) in etags.iter().enumerate() {
        out.push_str(&format!(
            "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
            i + 1,
            etag.replace('&', "&amp;").replace('<', "&lt;")
        ));
    }
    out.push_str("</CompleteMultipartUpload>");
    out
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

    /// AWS's own example of a presigned GET (S3's SigV4 query string
    /// docs), here path-style on its host.
    #[test]
    fn presigned_urls_match_aws_example() {
        let key = Key {
            id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        };
        let q = presign_query(
            "examplebucket.s3.amazonaws.com",
            "/test.txt",
            "us-east-1",
            &key,
            "20130524T000000Z",
            86400,
        );
        assert!(q.ends_with(
            "X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        ));
        assert!(q.starts_with("X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host"));
        let url = presigned_get(
            "http://h:3900",
            "pyo-imports",
            "imports/upl_1",
            "garage",
            &key,
            1_793_408_723_000,
            u64::MAX,
        );
        assert!(url.starts_with("http://h:3900/pyo-imports/imports/upl_1?X-Amz-Algorithm="));
        // Never longer than SigV4 allows.
        assert!(url.contains("X-Amz-Expires=604800&"));
    }

    #[test]
    fn listings_and_multipart_answers_are_read() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult><Name>pyo-sites</Name><IsTruncated>true</IsTruncated><Contents><Key>sites/d1/a &amp; b.html</Key><LastModified>x</LastModified><ETag>&quot;9b2cf535f27731c974343645a3985328&quot;</ETag><Size>12</Size></Contents><Contents><Key>sites/d1/big.bin</Key><ETag>"abc-3"</ETag><Size>99</Size></Contents><NextContinuationToken>tok/1=</NextContinuationToken></ListBucketResult>"#;
        let (objects, next) = parse_listing(xml);
        assert_eq!(
            objects,
            [
                Listed {
                    key: "sites/d1/a & b.html".into(),
                    size: 12,
                    etag: "9b2cf535f27731c974343645a3985328".into()
                },
                Listed {
                    key: "sites/d1/big.bin".into(),
                    size: 99,
                    etag: "abc-3".into()
                }
            ]
        );
        assert_eq!(next.as_deref(), Some("tok/1="));
        let last = xml.replace("<IsTruncated>true", "<IsTruncated>false");
        assert_eq!(parse_listing(&last).1, None);
        assert!(parse_listing("<ListBucketResult/>").0.is_empty());
        assert_eq!(
            upload_id_of("<InitiateMultipartUploadResult><UploadId>u1</UploadId></InitiateMultipartUploadResult>").as_deref(),
            Some("u1")
        );
        assert_eq!(upload_id_of("<x/>"), None);
        assert_eq!(
            complete_body(&["\"e1\"".into(), "\"e2\"".into()]),
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>\"e1\"</ETag></Part><Part><PartNumber>2</PartNumber><ETag>\"e2\"</ETag></Part></CompleteMultipartUpload>"
        );
        let (url, headers) = signed_query(
            "GET",
            "http://h:3900",
            "b",
            "",
            &[("list-type", "2"), ("continuation-token", "a/b=")],
            EMPTY_SHA256,
            "garage",
            &Key { id: "GK1".into(), secret: "s".into() },
        );
        assert_eq!(url, "http://h:3900/b?continuation-token=a%2Fb%3D&list-type=2");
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
