//! The storage pool on a sandbox server.
//!
//! ```text
//! <root>/
//!   templates/<name>/rootfs.ext4         read-only root, shared by every sandbox
//!   templates/<name>/template.json       how the server made it (see templates)
//!   templates/<name>/build/              layers and the unpacked root, while building
//!   templates/<name>/snapshots/<key>/    vm.snap, vm.mem (holes punched), scratch.ext4
//!   cache/scratch-<MiB>.ext4             an empty writable layer per size, sparse
//!   cache/testboot.ext4                  the detection test boot's root
//!   sandboxes/<id>/                      one VM in dev mode (see below)
//!   jail/firecracker/<id>/root/          one VM under the jailer, the chroot
//! ```
//!
//! A VM directory holds `rootfs.ext4` and `vmlinux` (links), its own sparse
//! `scratch.ext4`, the Firecracker sockets `api.sock` and `v.sock`, its
//! config `vm.json`, `fc.log` and `sandbox.json` (the daemon's record).
//! Firecracker sees only relative paths, so one snapshot restores into any
//! VM directory and picks up that directory's own writable layer and
//! sockets. The root disk and template snapshots are never copied per
//! sandbox. Only the writable layer is, and it's sparse.
//!
//! Plain ext4 is fine. Reflinks (XFS or btrfs) only start to matter once
//! writable layers get big, for pause and fork.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, bail};
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct Layout {
    pub root: PathBuf,
    pub jailed: bool,
}

impl Layout {
    pub fn new(root: impl Into<PathBuf>, jailed: bool) -> Layout {
        Layout {
            root: root.into(),
            jailed,
        }
    }

    pub fn template_dir(&self, name: &str) -> PathBuf {
        self.root.join("templates").join(name)
    }

    pub fn template_rootfs(&self, name: &str) -> PathBuf {
        self.template_dir(name).join("rootfs.ext4")
    }

    pub fn template_snapshot(&self, name: &str, key: &str) -> PathBuf {
        self.template_dir(name).join("snapshots").join(key)
    }

    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    pub fn sandboxes(&self) -> PathBuf {
        if self.jailed {
            self.root.join("jail").join("firecracker")
        } else {
            self.root.join("sandboxes")
        }
    }

    /// Where a VM's files live. Under the jailer it's the chroot.
    pub fn vm_dir(&self, id: &str) -> PathBuf {
        if self.jailed {
            self.sandbox_top(id).join("root")
        } else {
            self.sandbox_top(id)
        }
    }

    /// What to delete when the sandbox goes.
    pub fn sandbox_top(&self, id: &str) -> PathBuf {
        self.sandboxes().join(instance_id(id))
    }

    /// Every directory the daemon writes to.
    pub async fn create(&self) -> anyhow::Result<()> {
        for d in [self.root.join("templates"), self.cache(), self.sandboxes()] {
            tokio::fs::create_dir_all(&d)
                .await
                .with_context(|| format!("creating {}", d.display()))?;
        }
        Ok(())
    }
}

/// The name Firecracker and the jailer know a VM by, which is also its
/// directory name. They take only letters, digits and `-`, so the `_` of a
/// sandbox ID becomes `-`.
pub fn instance_id(id: &str) -> String {
    id.replace('_', "-")
}

/// Which guest kernel a server boots: the start of its file's SHA-256.
/// A snapshot holds the kernel's memory, so a new kernel needs new
/// snapshots. "unknown" when the file can't be read.
pub fn kernel_id(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    match std::fs::read(path) {
        Ok(b) => Sha256::digest(&b).iter().take(4).map(|x| format!("{x:02x}")).collect(),
        Err(_) => "unknown".into(),
    }
}

/// The start of every snapshot key on this Firecracker version: only
/// snapshots that start with it restore here.
pub fn firecracker_prefix(fc_version: &str) -> String {
    let v: String = fc_version
        .trim_start_matches('v')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' })
        .collect();
    format!("fc{v}-")
}

/// The start of every snapshot key on this Firecracker and kernel. Keys
/// of a template that don't start with it are from before an update.
pub fn snapshot_prefix(fc_version: &str, kernel: &str) -> String {
    let k: String = kernel.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!("{}k{k}-", firecracker_prefix(fc_version))
}

/// A snapshot from before a kernel update that still restores here (same
/// Firecracker), standing in for `key` until it's made again: its key
/// without a kernel, or with another one. `rest` is what follows the
/// current prefix in `key` (CPU template, network and size).
pub fn older_kernel_key<'a>(names: &'a [String], fc_prefix: &str, current: &str, rest: &str) -> Option<&'a String> {
    names.iter().find(|n| {
        n.as_str() != current
            && n.strip_prefix(fc_prefix).is_some_and(|after| {
                after == rest
                    || after
                        .strip_prefix('k')
                        .and_then(|k| k.split_once('-'))
                        .is_some_and(|(id, tail)| tail == rest && id.chars().all(|c| c.is_ascii_alphanumeric()))
            })
    })
}

/// What a snapshot key restores: network or not, CPUs, memory and disk.
/// None for a key that isn't one.
pub fn snapshot_shape(key: &str) -> Option<(bool, u32, u32, u32)> {
    let mut parts = key.rsplitn(4, '-');
    let disk = parts.next()?.strip_suffix('d')?.parse().ok()?;
    let mem = parts.next()?.strip_suffix('m')?.parse().ok()?;
    let cpus = parts.next()?.strip_suffix('c')?.parse().ok()?;
    let head = parts.next()?;
    Some((head.ends_with(pyo_proto::sandbox::SNAPSHOT_NET_TAG), cpus, mem, disk))
}

/// Snapshot key: snapshots only restore on the same Firecracker version,
/// guest kernel and CPU template, and with the same machine size.
pub fn snapshot_key(
    fc_version: &str,
    kernel: &str,
    cpu_template: Option<&str>,
    network: bool,
    cpus: u32,
    memory_mib: u32,
    disk_mib: u32,
) -> String {
    format!(
        "{}{}{}{}",
        snapshot_prefix(fc_version, kernel),
        cpu_template.unwrap_or("none").to_lowercase(),
        if network {
            pyo_proto::sandbox::SNAPSHOT_NET_TAG
        } else {
            ""
        },
        pyo_proto::sandbox::snapshot_size_tag(cpus, memory_mib, disk_mib)
    )
}

/// Links `src` to `dst`: a hard link, so it also works inside a jail. Falls
/// back to a symlink across filesystems in dev mode.
pub fn link(src: &Path, dst: &Path, allow_symlink: bool) -> anyhow::Result<()> {
    let _ = std::fs::remove_file(dst);
    match std::fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(_) if allow_symlink => std::os::unix::fs::symlink(src, dst)
            .with_context(|| format!("linking {} to {}", dst.display(), src.display())),
        Err(e) => {
            Err(e).with_context(|| format!("hard linking {} to {}", dst.display(), src.display()))
        }
    }
}

/// Copies a sparse file and keeps its holes. Uses a reflink when the
/// filesystem has them.
pub async fn copy_sparse(src: &Path, dst: &Path) -> anyhow::Result<()> {
    run(Command::new("cp")
        .arg("--sparse=always")
        .arg("--reflink=auto")
        .arg(src)
        .arg(dst))
    .await
}

/// An empty ext4 image of `mib` MiB, as a sparse file. Made once per size
/// and copied after that.
pub async fn empty_ext4(cache: &Path, mib: u32) -> anyhow::Result<PathBuf> {
    let path = cache.join(format!("scratch-{mib}.ext4"));
    if path.exists() {
        return Ok(path);
    }
    let tmp = cache.join(format!(".scratch-{mib}.{}.tmp", std::process::id()));
    let _ = tokio::fs::remove_file(&tmp).await;
    run(Command::new(mkfs())
        .args([
            "-q",
            "-F",
            "-L",
            "scratch",
            "-E",
            "lazy_itable_init=1,lazy_journal_init=1",
        ])
        .arg(&tmp)
        .arg(format!("{mib}M")))
    .await?;
    tokio::fs::rename(&tmp, &path).await?;
    Ok(path)
}

/// A read-only ext4 image made from a directory, without root.
pub async fn ext4_from_dir(dir: &Path, out: &Path, mib: u32, label: &str) -> anyhow::Result<()> {
    run(Command::new(mkfs())
        .args(["-q", "-F", "-L", label, "-d"])
        .arg(dir)
        .arg(out)
        .arg(format!("{mib}M")))
    .await
}

/// Makes a disk image `mib` MiB, sparse, when it's smaller. Never shrinks it.
pub fn grow_file(path: &Path, mib: u32) -> std::io::Result<()> {
    let f = std::fs::OpenOptions::new().write(true).open(path)?;
    let want = (mib as u64) << 20;
    if f.metadata()?.len() < want {
        f.set_len(want)?;
    }
    Ok(())
}

/// Punches holes where a file is all zeroes. A 256 MiB snapshot memory
/// file goes to about 67 MiB.
pub async fn dig_holes(path: &Path) -> anyhow::Result<()> {
    run(Command::new("fallocate").arg("--dig-holes").arg(path)).await
}

pub fn mkfs() -> &'static str {
    for p in ["/usr/sbin/mkfs.ext4", "/sbin/mkfs.ext4"] {
        if Path::new(p).exists() {
            return p;
        }
    }
    "mkfs.ext4"
}

async fn run(cmd: &mut Command) -> anyhow::Result<()> {
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .await
        .context("starting a storage command")?;
    if !out.status.success() {
        bail!(
            "{:?} failed: {}",
            cmd.as_std(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The directories in `p`, sorted, without unfinished ones (`.tmp`).
pub fn dir_names(p: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.ends_with(".tmp"))
        .collect();
    v.sort();
    v
}

/// Bytes the filesystem holding `path` has free.
pub fn free_bytes(path: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return 0;
    };
    // SAFETY: statvfs fills the struct for a valid path.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut s) != 0 {
            return 0;
        }
        s.f_bavail as u64 * s.f_frsize as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let dev = Layout::new("/p", false);
        assert_eq!(dev.vm_dir("sbx_a"), PathBuf::from("/p/sandboxes/sbx-a"));
        assert_eq!(instance_id("testboot-1"), "testboot-1");
        assert_eq!(
            dev.template_rootfs("node-22"),
            PathBuf::from("/p/templates/node-22/rootfs.ext4")
        );
        let jail = Layout::new("/p", true);
        assert_eq!(
            jail.vm_dir("sbx_a"),
            PathBuf::from("/p/jail/firecracker/sbx-a/root")
        );
        assert_eq!(
            jail.sandbox_top("sbx_a"),
            PathBuf::from("/p/jail/firecracker/sbx-a")
        );
    }

    #[test]
    fn snapshot_keys() {
        assert_eq!(
            snapshot_key("v1.18.0", "1a2b3c4d", None, false, 1, 512, 2048),
            "fc1.18.0-k1a2b3c4d-none-1c-512m-2048d"
        );
        assert_eq!(
            snapshot_key("1.18.0", "1a2b3c4d", Some("T2"), true, 2, 1024, 64),
            "fc1.18.0-k1a2b3c4d-t2-net-2c-1024m-64d"
        );
        assert_eq!(
            snapshot_key("1.18/../x", "../k", None, false, 1, 1, 1),
            "fc1.18_.._x-kk-none-1c-1m-1d"
        );
        // Keys from before the kernel was in them don't match the prefix.
        let p = snapshot_prefix("v1.18.0", "1a2b3c4d");
        assert!(snapshot_key("1.18.0", "1a2b3c4d", None, true, 1, 512, 2048).starts_with(&p));
        assert!(!"fc1.18.0-none-net-1c-512m-2048d".starts_with(&p));
        assert!(!"fc1.18.0-k99999999-none-1c-512m-2048d".starts_with(&p));
        assert_eq!(kernel_id(Path::new("/nonexistent/vmlinux")), "unknown");
    }

    #[test]
    fn older_kernel_snapshots_stand_in() {
        let fc = firecracker_prefix("v1.18.0");
        let current = snapshot_key("1.18.0", "newk", None, true, 1, 512, 2048);
        let rest = current.strip_prefix(&snapshot_prefix("1.18.0", "newk")).unwrap().to_owned();
        assert_eq!(rest, "none-net-1c-512m-2048d");
        let names: Vec<String> = [
            "fc1.17.0-none-net-1c-512m-2048d", // another Firecracker: never
            "fc1.18.0-none-1c-512m-2048d",     // no network: another shape
            "fc1.18.0-none-net-1c-512m-2048d", // before kernels were in keys
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(older_kernel_key(&names, &fc, &current, &rest).unwrap(), "fc1.18.0-none-net-1c-512m-2048d");
        let names = vec!["fc1.18.0-koldk-none-net-1c-512m-2048d".to_owned(), current.clone()];
        assert_eq!(older_kernel_key(&names, &fc, &current, &rest).unwrap(), "fc1.18.0-koldk-none-net-1c-512m-2048d");
        assert!(older_kernel_key(std::slice::from_ref(&current), &fc, &current, &rest).is_none());
        assert_eq!(snapshot_shape("fc1.18.0-none-net-2c-1024m-4096d"), Some((true, 2, 1024, 4096)));
        assert_eq!(snapshot_shape("fc1.18.0-kab12-t2-1c-512m-2048d"), Some((false, 1, 512, 2048)));
        assert_eq!(snapshot_shape("fc1.18.0-none-net-1c-512m-2048d.tmp"), None);
        assert_eq!(snapshot_shape("junk"), None);
    }
}
