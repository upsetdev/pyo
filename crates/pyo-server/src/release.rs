//! Which release this binary is, and that release's signed release.json:
//! where it comes from, who checks its signature, and the sums in it.
//!
//! A release's release.json is signed by Pyo's release workflow at the tag
//! of exactly this version. A development build's is the one
//! .github/workflows/dev-images.yml signed on dev, for exactly this
//! commit, kept on ghcr.io in the OCI artifact `DEV_FILES:<commit>`. Nothing
//! in either is used before its signature checks out.

use std::path::Path;

use pyo_verify::version::Version;
use serde_json::Value;

use crate::sys::{Ctx, Get, Problem};

/// Where releases keep their files, unless `PYO_RELEASES` names a mirror.
pub const GITHUB_RELEASES: &str = "https://github.com/upsetdev/pyo/releases/download";
/// A development build's files on ghcr.io.
pub const DEV_FILES: &str = "upsetdev/pyo-dev/release";
pub const DEV_SIGNER: &str =
    "https://github.com/upsetdev/pyo/.github/workflows/dev-images.yml@refs/heads/dev";
const ISSUER: &str = "https://token.actions.githubusercontent.com";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

/// What this binary was built as.
#[derive(Debug, Clone, PartialEq)]
pub enum Build {
    Release(Version),
    /// A development build: `PYO_DEV_COMMIT` was set when it was compiled.
    Dev { version: Version, commit: String },
}

/// A full commit hash, or nothing.
pub fn dev_commit(value: Option<&str>) -> Option<&str> {
    value.filter(|c| c.len() == 40 && c.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

impl Build {
    pub fn own() -> Build {
        let version =
            Version::parse(env!("CARGO_PKG_VERSION")).expect("the crate's version is X.Y.Z");
        match dev_commit(option_env!("PYO_DEV_COMMIT")) {
            Some(commit) => Build::Dev {
                version,
                commit: commit.to_owned(),
            },
            None => Build::Release(version),
        }
    }

    pub fn version(&self) -> Version {
        match self {
            Build::Release(v) | Build::Dev { version: v, .. } => *v,
        }
    }

    /// Whose sums these are, for messages.
    pub fn sums_of(&self) -> String {
        match self {
            Build::Release(v) => format!("Pyo {v}"),
            Build::Dev { commit, .. } => format!("The development build {}", &commit[..12]),
        }
    }

    /// What `pyo-server version` prints: the version, and a development
    /// build's commit on a line of its own.
    pub fn describe(&self) -> String {
        match self {
            Build::Release(v) => v.to_string(),
            Build::Dev { version, commit } => format!("{version}\ncommit {commit}"),
        }
    }
}

/// Checks that release.json is the one Pyo signed.
pub trait Signed {
    /// Signed by the release workflow at the tag of exactly `version`.
    fn release(&self, manifest: &[u8], bundle: &[u8], version: &Version) -> Result<(), String>;
    /// Signed by the dev images workflow on dev.
    fn dev(&self, manifest: &[u8], bundle: &[u8]) -> Result<(), String>;
}

/// Sigstore's public instance, its trust root compiled into pyo-sigstore.
pub struct Sigstore;

impl Signed for Sigstore {
    fn release(&self, manifest: &[u8], bundle: &[u8], version: &Version) -> Result<(), String> {
        let bundle = std::str::from_utf8(bundle).map_err(|e| e.to_string())?;
        let signer = pyo_sigstore::release_signer_for(&version.to_string());
        pyo_sigstore::verify(manifest, bundle, &signer.signer()).map_err(|e| format!("{e:#}"))
    }

    fn dev(&self, manifest: &[u8], bundle: &[u8]) -> Result<(), String> {
        let bundle = std::str::from_utf8(bundle).map_err(|e| e.to_string())?;
        let signer = pyo_sigstore::Signer {
            identity_prefix: DEV_SIGNER,
            exact: true,
            issuer: ISSUER,
        };
        pyo_sigstore::verify(manifest, bundle, &signer).map_err(|e| format!("{e:#}"))
    }
}

/// A release.json whose signature checked out.
pub struct Files {
    json: Value,
    /// A development build's: the anonymous token its blobs are read with.
    dev_token: Option<String>,
}

fn is_sum(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Files {
    /// The SHA-256 under `key` for `name`: `sandbox`'s `x86_64`, or
    /// `server`'s `linux-x86_64`.
    pub fn sum(&self, key: &str, name: &str) -> Option<String> {
        self.json[key][name]
            .as_str()
            .filter(|s| is_sum(s))
            .map(str::to_owned)
    }

    /// A development build's file, by its sum, into `to`.
    pub fn blob(&self, ctx: &Ctx, sum: &str, to: &Path) -> Result<(), String> {
        let token = self.dev_token.as_deref().ok_or("not a development build")?;
        dev_get(ctx, token, &format!("blobs/sha256:{sum}"), Some(to)).map(|_| ())
    }

    #[cfg(test)]
    pub fn of(json: Value) -> Files {
        Files {
            json,
            dev_token: None,
        }
    }
}

/// Where a release keeps a file.
pub fn release_url(ctx: &Ctx, version: &Version, file: &str) -> String {
    format!("{}/v{version}/{file}", ctx.releases)
}

/// One of `DEV_FILES`' manifests or blobs. A blob redirects to GitHub's
/// storage, over HTTPS only.
fn dev_get(ctx: &Ctx, token: &str, path: &str, to: Option<&Path>) -> Result<Vec<u8>, String> {
    let url = format!("https://ghcr.io/v2/{DEV_FILES}/{path}");
    let mut get = Get::new(&url);
    get.bearer = Some(token);
    get.accept = Some(OCI_MANIFEST);
    ctx.get(&get, to)
}

/// This build's release.json, once its signature checks out.
pub fn signed(ctx: &Ctx) -> Result<Files, Problem> {
    match &ctx.build {
        Build::Release(version) => release_json(ctx, version),
        Build::Dev { commit, .. } => dev_release_json(ctx, commit),
    }
}

/// A release's release.json and its Sigstore bundle, from the release.
pub fn fetch_release_json(ctx: &Ctx, version: &Version) -> Result<(Vec<u8>, Vec<u8>), Problem> {
    let mut got = Vec::new();
    for f in ["release.json", "release.json.sigstore.json"] {
        ctx.ui.start("Downloading the release's checksums…");
        let url = release_url(ctx, version, f);
        let mut get = Get::new(&url);
        get.http = true;
        match ctx.get(&get, None) {
            Ok(bytes) => {
                ctx.ui.ok();
                got.push(bytes);
            }
            Err(why) => {
                return Err(Problem::with(
                    format!(
                        "Couldn't download {f} of Pyo {version}. Check this machine's internet connection and run the same command again."
                    ),
                    why,
                ));
            }
        }
    }
    let bundle = got.pop().unwrap_or_default();
    let manifest = got.pop().unwrap_or_default();
    Ok((manifest, bundle))
}

/// Checks a release's release.json for exactly `version`.
pub fn check_release_json(
    ctx: &Ctx,
    version: &Version,
    manifest: &[u8],
    bundle: &[u8],
) -> Result<Value, Problem> {
    ctx.ui.start("Checking the release's signature…");
    ctx.signed.release(manifest, bundle, version).map_err(|why| {
        Problem::with(
            "release.json's signature doesn't check out: it isn't the one Pyo's release workflow signed. Nothing was changed.",
            why,
        )
    })?;
    ctx.ui.ok();
    serde_json::from_slice(manifest).map_err(|e| {
        Problem::with(
            format!("release.json of Pyo {version} can't be read. Nothing was changed."),
            e.to_string(),
        )
    })
}

fn release_json(ctx: &Ctx, version: &Version) -> Result<Files, Problem> {
    let (manifest, bundle) = fetch_release_json(ctx, version)?;
    let json = check_release_json(ctx, version, &manifest, &bundle)?;
    Ok(Files {
        json,
        dev_token: None,
    })
}

/// The digest of the blob titled `title` in an OCI manifest.
fn titled(manifest: &Value, title: &str) -> Option<String> {
    manifest["layers"].as_array()?.iter().find_map(|l| {
        if l["annotations"]["org.opencontainers.image.title"] != title {
            return None;
        }
        l["digest"]
            .as_str()
            .filter(|d| d.strip_prefix("sha256:").is_some_and(is_sum))
            .map(str::to_owned)
    })
}

fn dev_release_json(ctx: &Ctx, commit: &str) -> Result<Files, Problem> {
    let short = &commit[..12];
    let none = format!(
        "ghcr.io has no sandbox files for the development build {short}. CI publishes them for commits on dev that pass. Use a build of a newer commit, or a release."
    );
    // No token: the files aren't there (or aren't public), or ghcr.io
    // didn't answer.
    let url = format!("https://ghcr.io/token?scope=repository:{DEV_FILES}:pull");
    let token = ctx
        .get(&Get::new(&url), None)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["token"].as_str().map(str::to_owned))
        .filter(|t| !t.is_empty())
        .ok_or_else(|| Problem::new(none.clone()))?;
    ctx.ui
        .start("Downloading the development build's checksums…");
    let manifest = dev_get(ctx, &token, &format!("manifests/{commit}"), None)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .ok_or_else(|| Problem::new(none.clone()))?;
    ctx.ui.ok();
    let mut got = Vec::new();
    for f in ["release.json", "release.json.sigstore.json"] {
        let digest = titled(&manifest, f).ok_or_else(|| {
            Problem::new(format!(
                "The development build {short} has no {f}. Use a build of a newer commit, or a release."
            ))
        })?;
        let bytes = dev_get(ctx, &token, &format!("blobs/{digest}"), None).map_err(|why| {
            Problem::with(
                format!(
                    "Couldn't download {f} of the development build {short}. Run the same command again."
                ),
                why,
            )
        })?;
        got.push(bytes);
    }
    let (manifest, bundle) = (&got[0], &got[1]);
    ctx.ui.start("Checking the development build's signature…");
    ctx.signed.dev(manifest, bundle).map_err(|why| {
        Problem::with(
            "The development build's signature doesn't check out: it isn't the one Pyo's dev images workflow signed. Nothing was changed.",
            why,
        )
    })?;
    ctx.ui.ok();
    let json: Value = serde_json::from_slice(manifest).unwrap_or(Value::Null);
    if json["commit"] != commit {
        return Err(Problem::new(format!(
            "The development build's files are for another commit than {short}. Nothing was changed."
        )));
    }
    Ok(Files {
        json,
        dev_token: Some(token),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_development_build_is_one_with_a_full_commit() {
        let c = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(dev_commit(Some(c)), Some(c));
        for bad in ["", "0123456789abcdef", &c.to_uppercase(), &format!("{c}0")] {
            assert_eq!(dev_commit(Some(bad)), None, "{bad}");
        }
        let v = Version::parse("0.53.0").unwrap();
        let dev = Build::Dev {
            version: v,
            commit: c.into(),
        };
        assert_eq!(dev.sums_of(), "The development build 0123456789ab");
        assert_eq!(dev.describe(), format!("0.53.0\ncommit {c}"));
        assert_eq!(Build::Release(v).sums_of(), "Pyo 0.53.0");
        assert_eq!(Build::Release(v).describe(), "0.53.0");
    }

    #[test]
    fn sums_are_read_strictly() {
        let sum = "ab".repeat(32);
        let f = Files::of(serde_json::json!({
            "sandbox": {"x86_64": sum, "aarch64": "AB".repeat(32)},
            "server": {"linux-x86_64": sum, "linux-aarch64": 7},
        }));
        assert_eq!(f.sum("sandbox", "x86_64"), Some(sum.clone()));
        assert_eq!(f.sum("sandbox", "aarch64"), None);
        assert_eq!(f.sum("server", "linux-x86_64"), Some(sum));
        assert_eq!(f.sum("server", "linux-aarch64"), None);
        assert_eq!(f.sum("sandboxGvisor", "x86_64"), None);
    }

    #[test]
    fn a_blob_is_found_by_its_title() {
        let d = format!("sha256:{}", "1".repeat(64));
        let m = serde_json::json!({"layers": [
            {"digest": "sha256:short", "annotations": {"org.opencontainers.image.title": "release.json.sigstore.json"}},
            {"digest": d, "annotations": {"org.opencontainers.image.title": "release.json"}},
        ]});
        assert_eq!(titled(&m, "release.json"), Some(d));
        assert_eq!(titled(&m, "release.json.sigstore.json"), None);
        assert_eq!(titled(&m, "sandbox.sh"), None);
    }
}
