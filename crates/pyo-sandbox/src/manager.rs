//! Sandboxes on this server: create, delete, pause, resume, lifetimes and
//! the report Pyo reads. Each runs as a Firecracker VM or, on servers
//! without KVM, under gVisor ([`Instance`]).
//!
//! The daemon enforces lifetimes itself, so sandboxes still end on time
//! while Pyo restarts. Each sandbox's record is written to `sandbox.json`
//! in its VM directory, so a restarted daemon adopts the VMs that still
//! run.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use pyo_proto::sandbox::{
    CapabilityReport, CapacityReport, DaemonError, ErrorCode, ExecRequest, ExecResult, Isolation,
    NetworkMode, OpenPort, Runtime, SANDBOX_PROTOCOL, SandboxSpec, SandboxState, SandboxStatus,
    ServerReport, TemplateReport, TemplateState,
};
use pyo_proto::sandbox::wire::{GROW_DISK_PROTOCOL, Request, Response, negotiate};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::capacity::{self, MemorySource};
use crate::config::Config;
use crate::envd;
use crate::firecracker::{DirHandle, Firecracker, Machine, Nic, SCRATCH, Vm};
use crate::gvisor::{self, Container, Gvisor};
use crate::network::{Lease, Network};
use crate::storage::{self, Layout, snapshot_key};

/// Name of the pause snapshot files in a VM directory.
const PAUSE: &str = "pause";
/// Name of the template snapshot files linked into a VM directory.
const TEMPLATE: &str = "template";
const BOOT_TIMEOUT: Duration = Duration::from_secs(10);
const ENVD_TIMEOUT: Duration = Duration::from_secs(3);
/// A machine-mode sandbox whose first process isn't systemd after boot.
const NO_SYSTEMD: &str = "This template can't start in machine mode. Its image needs systemd. Make the template again from an image that has it.";

/// Whether systemd took over as the VM's first process. envd goes on as a
/// plain sandbox when the template's image has no systemd, and a template
/// made before machine mode has an envd that doesn't know it.
async fn systemd_runs(vm: &Vm) -> bool {
    let Ok(mut conn) = envd::Conn::connect(&vm.vsock(), ENVD_TIMEOUT).await else {
        return false;
    };
    conn.read_file("/proc/1/comm", 64)
        .await
        .is_ok_and(|name| name.trim_ascii() == b"systemd")
}

/// Has envd grow the guest's filesystem to its disk, `mib` MiB.
async fn grow_guest(conn: &mut envd::Conn, mib: u32) -> anyhow::Result<()> {
    match conn.call(Request::GrowDisk { mib }).await? {
        Response::Ok => Ok(()),
        Response::Error { message, .. } => anyhow::bail!("growing the guest's filesystem: {message}"),
        other => anyhow::bail!("growing the guest's filesystem: unexpected answer {other:?}"),
    }
}

/// Has the guest write everything it holds for its disk out to it.
async fn sync_guest(inst: &Instance) -> anyhow::Result<()> {
    let mut conn = match inst {
        Instance::Vm(vm) => envd::Conn::connect(&vm.vsock(), ENVD_TIMEOUT).await?,
        Instance::Gvisor(c) => c.door.accept(ENVD_TIMEOUT).await?,
    };
    let req = ExecRequest {
        cmd: pyo_proto::sandbox::wire::Cmd::Argv(vec!["sync".into()]),
        cwd: None,
        env: Default::default(),
        stdin: None,
        timeout_ms: Some(60_000),
    };
    let r = conn.exec(&req, &Default::default()).await?;
    if r.exit_code != Some(0) {
        anyhow::bail!("sync failed: {}", r.stderr.trim());
    }
    Ok(())
}

fn inst_is_vm(i: &Instance) -> bool {
    matches!(i, Instance::Vm(_))
}

type Result<T> = std::result::Result<T, DaemonError>;

fn err(code: ErrorCode, msg: impl Into<String>) -> DaemonError {
    DaemonError::new(code, msg)
}

fn runtime(e: anyhow::Error) -> DaemonError {
    err(ErrorCode::Runtime, format!("{e:#}"))
}

/// What runs a sandbox.
#[derive(Debug)]
pub enum Instance {
    Vm(Vm),
    Gvisor(Container),
}

impl Instance {
    pub fn pid(&self) -> u32 {
        match self {
            Instance::Vm(v) => v.pid,
            Instance::Gvisor(c) => c.pid,
        }
    }

    pub fn exited(&mut self) -> bool {
        match self {
            Instance::Vm(v) => v.exited(),
            Instance::Gvisor(c) => c.exited(),
        }
    }

    pub async fn kill(&mut self) {
        match self {
            Instance::Vm(v) => v.kill().await,
            Instance::Gvisor(c) => c.kill().await,
        }
    }
}

/// How to reach a sandbox's envd, taken while holding its lock.
enum Dial {
    Vsock(DirHandle, PathBuf),
    Door(Arc<gvisor::Door>),
}

pub struct Sandbox {
    /// What it was asked for, with its size as it is now (see `resize`).
    spec: StdMutex<SandboxSpec>,
    status: StdMutex<SandboxStatus>,
    vm: Mutex<Option<Instance>>,
    /// The tap and addresses of a sandbox with network. Kept while paused.
    pub lease: Option<Lease>,
}

impl Sandbox {
    pub fn spec(&self) -> SandboxSpec {
        self.spec.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn status(&self) -> SandboxStatus {
        self.status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn update(&self, f: impl FnOnce(&mut SandboxStatus)) -> SandboxStatus {
        let mut s = self.status.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut s);
        s.clone()
    }
}

/// What `sandbox.json` holds.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    spec: SandboxSpec,
    status: SandboxStatus,
    pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lease: Option<Lease>,
}

pub struct Manager {
    pub cfg: Config,
    pub layout: Layout,
    pub fc: Firecracker,
    /// The guest kernel's id, part of every snapshot key.
    kernel_id: String,
    /// runsc, on gVisor servers.
    pub gv: Option<Gvisor>,
    capability: StdMutex<CapabilityReport>,
    sandboxes: StdMutex<HashMap<String, Arc<Sandbox>>>,
    net: Option<Arc<Network>>,
    /// The edge's certificate, when it serves HTTPS.
    edge_tls: StdMutex<Option<Arc<crate::edge::EdgeTls>>>,
    /// Template builds in progress (see `templates`).
    pub(crate) builds: StdMutex<HashMap<String, Arc<crate::templates::Build>>>,
    /// One template build at a time.
    pub(crate) build_gate: tokio::sync::Semaphore,
    /// Starting a build: two asks at once start one.
    pub(crate) starting: StdMutex<()>,
    /// Held to read templates' disks and snapshots (a sandbox start, a
    /// snapshot), and taken alone to replace them (`refresh_envd`).
    pub(crate) template_files: tokio::sync::RwLock<()>,
}

impl Manager {
    pub fn new(
        cfg: Config,
        layout: Layout,
        fc: Firecracker,
        capability: CapabilityReport,
    ) -> Manager {
        let kernel_id = storage::kernel_id(&fc.kernel);
        Manager {
            cfg,
            layout,
            fc,
            kernel_id,
            gv: None,
            capability: StdMutex::new(capability),
            sandboxes: StdMutex::new(HashMap::new()),
            net: None,
            edge_tls: StdMutex::new(None),
            builds: StdMutex::new(HashMap::new()),
            build_gate: tokio::sync::Semaphore::new(1),
            starting: StdMutex::new(()),
            template_files: tokio::sync::RwLock::new(()),
        }
    }

    /// runsc, which a gVisor server runs its sandboxes with.
    pub fn with_gvisor(mut self, gv: Option<Gvisor>) -> Manager {
        self.gv = gv;
        self
    }

    /// Sandbox networking. `adopt` puts its table in place, and the
    /// capability report says `network: true` once that worked.
    pub fn with_network(mut self, net: Option<Network>) -> Manager {
        self.net = net.map(Arc::new);
        self
    }

    /// The network, when sandboxes here can have one.
    fn network(&self) -> Option<&Arc<Network>> {
        self.net.as_ref().filter(|_| self.capability().network)
    }

    pub(crate) fn has_network(&self) -> bool {
        self.network().is_some()
    }

    /// What the server can run, with the edge's URL and certificate as
    /// they are now.
    pub fn capability(&self) -> CapabilityReport {
        let mut c = self
            .capability
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(t) = self.edge_tls() {
            c.edge_url = t.base_url();
            c.edge_cert = t.fingerprint();
        }
        c
    }

    /// The edge's certificate, once an edge with HTTPS listens.
    pub fn set_edge_tls(&self, tls: Arc<crate::edge::EdgeTls>) {
        *self.edge_tls.lock().unwrap_or_else(|p| p.into_inner()) = Some(tls);
    }

    pub fn edge_tls(&self) -> Option<Arc<crate::edge::EdgeTls>> {
        self.edge_tls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn all(&self) -> Vec<Arc<Sandbox>> {
        self.sandboxes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub fn find(&self, id: &str) -> Result<Arc<Sandbox>> {
        self.sandboxes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| {
                err(
                    ErrorCode::NotFound,
                    format!("There is no sandbox {id} on this server."),
                )
            })
    }

    fn memory_source(&self, id: &str, inst: &Instance) -> MemorySource {
        match inst {
            Instance::Vm(vm) => {
                MemorySource::for_vm(self.layout.jailed, &self.cfg.cgroup_parent, id, vm.pid)
            }
            // runsc puts the sentry and the gofer in the sandbox's cgroup.
            Instance::Gvisor(c) => {
                MemorySource::for_vm(true, &self.cfg.cgroup_parent, &c.id, c.pid)
            }
        }
    }

    pub fn status(&self, id: &str) -> Result<SandboxStatus> {
        let s = self.find(id)?;
        let mut st = s.status();
        if let Ok(vm) = s.vm.try_lock()
            && let Some(vm) = vm.as_ref()
        {
            st.memory_used = self.memory_source(id, vm).read();
        }
        Ok(st)
    }

    pub fn list(&self) -> Vec<SandboxStatus> {
        let mut v: Vec<SandboxStatus> = self
            .all()
            .iter()
            .filter_map(|s| self.status(&s.spec().id).ok())
            .collect();
        v.sort_by_key(|s| s.created_at);
        v
    }

    pub fn capacity(&self) -> CapacityReport {
        let mem = capacity::meminfo();
        let mut c = CapacityReport {
            memory_total: mem.total,
            memory_available: mem.available,
            memory_reserved: self.cfg.reserve_bytes(mem.total),
            ..Default::default()
        };
        // Disk: templates first, so files a sandbox shares with its
        // template (hard links) count under templates.
        let mut seen = std::collections::HashSet::new();
        c.disk_free = storage::free_bytes(&self.layout.root);
        c.disk_templates =
            crate::templates::disk_bytes(&self.layout.root.join("templates"), &mut seen);
        c.disk_sandboxes = crate::templates::disk_bytes(&self.layout.sandboxes(), &mut seen);
        for s in self.list() {
            match s.state {
                SandboxState::Paused => c.paused += 1,
                st if st.is_final() => {}
                _ => {
                    c.running += 1;
                    c.memory_committed += (s.memory_mib as u64) << 20;
                    c.cpus_committed += s.cpus;
                    c.memory_used += s.memory_used.unwrap_or(0);
                }
            }
        }
        c
    }

    pub fn report(&self) -> ServerReport {
        ServerReport {
            protocol: SANDBOX_PROTOCOL,
            daemon_version: env!("CARGO_PKG_VERSION").into(),
            server_id: self.cfg.server_id.clone(),
            capability: self.capability(),
            capacity: self.capacity(),
            sandboxes: self.list(),
            templates: self.templates(),
        }
    }

    /// The templates in the storage pool: their state, snapshots and size.
    pub fn templates(&self) -> Vec<TemplateReport> {
        storage::dir_names(&self.layout.root.join("templates"))
            .into_iter()
            .filter_map(|name| self.template_report(&name))
            .collect()
    }

    // ── Create ─────────────────────────────────────────────────────────────

    pub async fn create(&self, spec: SandboxSpec) -> Result<SandboxStatus> {
        spec.validate()
            .map_err(|m| err(ErrorCode::InvalidSpec, m))?;
        let cap = self.capability();
        if !cap.allows(spec.isolation) {
            let msg = match (spec.isolation, cap.runtime) {
                (Isolation::Vm, Runtime::Gvisor) => {
                    "This server has no KVM, so it can't run a VM sandbox.".into()
                }
                _ => cap.summary(),
            };
            return Err(err(ErrorCode::Unsupported, msg));
        }
        let on_gvisor = cap.runtime == Runtime::Gvisor;
        if spec.machine && on_gvisor {
            return Err(err(
                ErrorCode::Unsupported,
                "Machine mode needs a sandbox server with KVM.",
            ));
        }
        if on_gvisor && self.gv.is_none() {
            return Err(err(
                ErrorCode::Unsupported,
                "This server has no runsc, so it can't run gVisor sandboxes.",
            ));
        }
        let net = match spec.network {
            NetworkMode::Internet => Some(self.network().cloned().ok_or_else(|| {
                err(
                    ErrorCode::Unsupported,
                    "This server has no sandbox networking. Create the sandbox with network set to none.",
                )
            })?),
            NetworkMode::None => None,
        };
        // The template's disk and snapshot stay as they are until it runs.
        let _files = self.template_files.read().await;
        let rootfs = self.layout.template_rootfs(&spec.template);
        match self.template_report(&spec.template).map(|t| t.state) {
            Some(TemplateState::Ready) if rootfs.exists() => {}
            Some(TemplateState::Building) => {
                return Err(err(
                    ErrorCode::Conflict,
                    format!(
                        "The sandbox template {} is still being made on this server.",
                        spec.template
                    ),
                ));
            }
            _ => {
                return Err(err(
                    ErrorCode::NotFound,
                    format!(
                        "The sandbox template {} isn't on this server.",
                        spec.template
                    ),
                ));
            }
        }
        let key = self.snapshot_key(net.is_some(), spec.cpus, spec.memory_mib, spec.disk_mib);
        let mut snap_dir = self.layout.template_snapshot(&spec.template, &key);
        // Right after a kernel update, until it's made again: the older
        // snapshot, so starts stay as fast (see `refresh_snapshots`).
        if !on_gvisor
            && !snap_dir.join("vm.snap").exists()
            && let Some(old) = self.older_snapshot(&spec.template, &key)
        {
            snap_dir = self.layout.template_snapshot(&spec.template, &old);
        }
        // gVisor starts cold: its restores cost more and share no pages.
        // Machine mode too: the template's snapshot was taken with envd as
        // PID 1, and systemd has to boot.
        let from_snapshot = !on_gvisor && !spec.machine && snap_dir.join("vm.snap").exists();
        if self
            .sandboxes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&spec.id)
        {
            return Err(err(
                ErrorCode::Conflict,
                format!("Sandbox {} already exists.", spec.id),
            ));
        }
        let lease = match &net {
            Some(n) => Some(n.acquire().await.map_err(runtime)?),
            None => None,
        };
        // Gives the lease back when the create fails from here on.
        let give_back = |lease: Option<Lease>| {
            let net = net.clone();
            async move {
                if let (Some(n), Some(l)) = (net, lease) {
                    n.release(&l).await;
                }
            }
        };

        let now = crate::now_ms();
        let status = SandboxStatus {
            id: spec.id.clone(),
            team: spec.team.clone(),
            template: spec.template.clone(),
            state: SandboxState::Creating,
            runtime: if on_gvisor {
                Runtime::Gvisor
            } else {
                Runtime::Firecracker
            },
            cpus: spec.cpus,
            memory_mib: spec.memory_mib,
            disk_mib: spec.disk_mib,
            network: spec.network,
            labels: spec.labels.clone(),
            created_at: now,
            started_at: None,
            expires_at: pyo_proto::sandbox::expiry(now, spec.ttl_secs),
            start_ms: None,
            from_snapshot,
            memory_used: None,
            error: None,
            ports: Vec::new(),
        };
        let sbx = Arc::new(Sandbox {
            spec: StdMutex::new(spec.clone()),
            status: StdMutex::new(status),
            vm: Mutex::new(None),
            lease: lease.clone(),
        });
        let mut vm_slot = sbx.vm.lock().await;
        let admitted = {
            // Admission and insertion under one lock, so two creates can't
            // both take the last room.
            let mut all = self.sandboxes.lock().unwrap_or_else(|p| p.into_inner());
            if all.contains_key(&spec.id) {
                Err(err(
                    ErrorCode::Conflict,
                    format!("Sandbox {} already exists.", spec.id),
                ))
            } else {
                let committed: u64 = all
                    .values()
                    .map(|s| s.status())
                    .filter(|s| !s.state.is_final() && s.state != SandboxState::Paused)
                    .map(|s| (s.memory_mib as u64) << 20)
                    .sum();
                let mem = capacity::meminfo();
                capacity::admits(
                    mem,
                    self.cfg.reserve_bytes(mem.total),
                    self.cfg.memory_overcommit,
                    committed,
                    (spec.memory_mib as u64) << 20,
                    from_snapshot,
                )
                .map_err(|m| err(ErrorCode::NoCapacity, m))
                .map(|()| {
                    all.insert(spec.id.clone(), sbx.clone());
                })
            }
        };
        if let Err(e) = admitted {
            give_back(lease).await;
            return Err(e);
        }
        let nic = lease
            .as_ref()
            .zip(net.as_ref())
            .map(|(l, n)| (l, n.guest_network(l)));
        let nic = nic.as_ref().map(|(l, g)| Nic {
            tap: &l.tap,
            guest: Some(g),
        });

        let dir = self.layout.vm_dir(&spec.id);
        let started = if on_gvisor {
            self.gvisor_start(&spec, &dir, &rootfs, lease.as_ref(), false)
                .await
                .map(|(c, took)| (Instance::Gvisor(c), took))
        } else if from_snapshot {
            self.start_from_snapshot(&spec, &dir, &rootfs, &snap_dir, nic)
                .await
                .map(|(vm, took)| (Instance::Vm(vm), took))
        } else {
            self.cold_start(&spec, &dir, &rootfs, nic)
                .await
                .map(|(vm, took)| (Instance::Vm(vm), took))
        };
        match started {
            Ok((vm, took)) => {
                let pid = vm.pid();
                *vm_slot = Some(vm);
                let st = sbx.update(|s| {
                    let now = crate::now_ms();
                    s.state = SandboxState::Running;
                    s.started_at = Some(now);
                    s.expires_at = pyo_proto::sandbox::expiry(now, spec.ttl_secs);
                    s.start_ms = Some(took.as_millis() as u32);
                });
                self.persist(&sbx, Some(pid));
                tracing::info!(id = %spec.id, ms = took.as_millis() as u64, from_snapshot, "sandbox started");
                Ok(st)
            }
            Err(e) => {
                self.sandboxes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&spec.id);
                self.remove_files(&spec.id).await;
                give_back(lease).await;
                tracing::warn!(id = %spec.id, error = %format!("{e:#}"), "sandbox didn't start");
                Err(runtime(e))
            }
        }
    }

    /// Starts, or with `resume` restores, a sandbox under runsc.
    async fn gvisor_start(
        &self,
        spec: &SandboxSpec,
        dir: &Path,
        rootfs: &Path,
        lease: Option<&Lease>,
        resume: bool,
    ) -> anyhow::Result<(Container, Duration)> {
        let gv = self
            .gv
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this server has no runsc"))?;
        tokio::fs::create_dir_all(dir).await?;
        let template_root = gv.template_root(rootfs).await?;
        // A restart in place keeps the disk the sandbox has.
        let scratch = if resume || dir.join(gvisor::SCRATCH_IMG).exists() {
            None
        } else {
            Some(storage::empty_ext4(&self.layout.cache(), spec.disk_mib).await?)
        };
        let netns = lease
            .zip(self.net.as_ref())
            .and_then(|(l, n)| n.netns_path(l));
        let dns = self
            .net
            .as_ref()
            .map(|n| n.cfg.dns.clone())
            .unwrap_or_default();
        let id = storage::instance_id(&spec.id);
        let m = gvisor::Machine {
            id: &id,
            dir,
            template_root: &template_root,
            scratch: scratch.as_deref(),
            cpus: spec.cpus,
            memory_mib: spec.memory_mib,
            netns: netns.as_deref(),
            dns: &dns,
            cgroup_parent: &gv.cgroup_parent,
        };
        if resume {
            if let (Some(l), Some(n)) = (lease, &self.net) {
                n.readdress(l).await?;
            }
            gv.restore(&m, BOOT_TIMEOUT).await
        } else {
            gv.start(&m, BOOT_TIMEOUT).await
        }
    }

    /// Removes a sandbox's directory. On gVisor its container and mounts go
    /// first, so nothing reaches into the template's disk.
    async fn remove_files(&self, id: &str) {
        let top = self.layout.sandbox_top(id);
        if let Some(gv) = &self.gv {
            gv.teardown(&storage::instance_id(id), &top).await;
        }
        let _ = tokio::fs::remove_dir_all(top).await;
    }

    pub fn snapshot_key(&self, network: bool, cpus: u32, memory_mib: u32, disk_mib: u32) -> String {
        snapshot_key(
            &self.capability().firecracker_version,
            &self.kernel_id,
            self.fc.cpu_template.as_deref(),
            network,
            cpus,
            memory_mib,
            disk_mib,
        )
    }

    /// The start of this server's snapshot keys (Firecracker and kernel).
    pub fn snapshot_prefix(&self) -> String {
        storage::snapshot_prefix(&self.capability().firecracker_version, &self.kernel_id)
    }

    /// A template's snapshot from before a kernel update that restores in
    /// place of `key`, until `refresh_snapshots` makes it again.
    fn older_snapshot(&self, template: &str, key: &str) -> Option<String> {
        let rest = key.strip_prefix(&self.snapshot_prefix())?;
        let names = storage::dir_names(&self.layout.template_dir(template).join("snapshots"));
        let fc = storage::firecracker_prefix(&self.capability().firecracker_version);
        storage::older_kernel_key(&names, &fc, key, rest)
            .filter(|old| self.layout.template_snapshot(template, old).join("vm.snap").exists())
            .cloned()
    }

    /// Removes the template's snapshots of the same shape as the one just
    /// made, from before a Firecracker or kernel update. Each is as big as
    /// its machine's memory. Other shapes wait for their own.
    async fn prune_snapshots(&self, made: &Path) {
        let (Some(dir), Some(name)) = (made.parent(), made.file_name().and_then(|n| n.to_str())) else {
            return;
        };
        let Some(rest) = name.strip_prefix(&self.snapshot_prefix()) else { return };
        let same_shape = format!("-{rest}");
        for n in storage::dir_names(dir) {
            if n != name && n.starts_with("fc") && n.ends_with(&same_shape) {
                tracing::info!(snapshot = %n, "removing a snapshot from before an update");
                let _ = tokio::fs::remove_dir_all(dir.join(&n)).await;
            }
        }
    }

    /// After an update, in the background: puts this daemon's envd into
    /// templates made before it (`refresh_envd`), then makes snapshots from
    /// before a Firecracker or kernel update again.
    pub fn spawn_template_refresh(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            me.refresh_envd().await;
            if me.capability().runtime != Runtime::Gvisor {
                me.refresh_snapshots().await;
            }
        });
    }

    /// Makes each template snapshot from before a Firecracker or kernel
    /// update again, of the same shape, one at a time beside template
    /// builds. Until each is done, sandboxes restore the older one (same
    /// Firecracker), so starts don't slow down.
    async fn refresh_snapshots(&self) {
        let current = self.snapshot_prefix();
        for name in storage::dir_names(&self.layout.root.join("templates")) {
            if self.template_report(&name).map(|t| t.state) != Some(TemplateState::Ready) {
                continue;
            }
            let older: Vec<String> = storage::dir_names(&self.layout.template_dir(&name).join("snapshots"))
                .into_iter()
                .filter(|n| n.starts_with("fc") && !n.starts_with(&current) && !n.ends_with(".tmp"))
                .collect();
            for old in older {
                let Some((net, cpus, memory_mib, disk_mib)) = storage::snapshot_shape(&old) else { continue };
                let key = self.snapshot_key(net, cpus, memory_mib, disk_mib);
                if self.layout.template_snapshot(&name, &key).join("vm.snap").exists() {
                    continue;
                }
                let Ok(_turn) = self.build_gate.acquire().await else { return };
                let mode = if net { NetworkMode::Internet } else { NetworkMode::None };
                match self.snapshot_template(&name, cpus, memory_mib, disk_mib, Some(mode)).await {
                    Ok(_) => tracing::info!(template = %name, snapshot = %key, "made a template snapshot again after an update"),
                    Err(e) => tracing::warn!(
                        template = %name, snapshot = %old, error = %e.message,
                        "can't make the template snapshot again; sandboxes restore the older one"
                    ),
                }
            }
        }
    }

    async fn cold_start(
        &self,
        spec: &SandboxSpec,
        dir: &Path,
        rootfs: &Path,
        nic: Option<Nic<'_>>,
    ) -> anyhow::Result<(Vm, Duration)> {
        let scratch = storage::empty_ext4(&self.layout.cache(), spec.disk_mib).await?;
        let m = Machine {
            machine: spec.machine,
            id: &spec.id,
            dir,
            rootfs,
            scratch: Some(&scratch),
            cpus: spec.cpus,
            memory_mib: spec.memory_mib,
            nic,
        };
        let (mut vm, took) = self.fc.cold_boot(&m, BOOT_TIMEOUT).await?;
        if spec.machine && !systemd_runs(&vm).await {
            vm.kill().await;
            anyhow::bail!(NO_SYSTEMD);
        }
        Ok((vm, took))
    }

    async fn start_from_snapshot(
        &self,
        spec: &SandboxSpec,
        dir: &Path,
        rootfs: &Path,
        snap_dir: &Path,
        nic: Option<Nic<'_>>,
    ) -> anyhow::Result<(Vm, Duration)> {
        tokio::fs::create_dir_all(dir).await?;
        // The template snapshot is shared by every sandbox and never
        // copied. Only the writable layer is, and it's sparse.
        let dev = !self.layout.jailed;
        storage::link(
            &snap_dir.join("vm.snap"),
            &dir.join(format!("{TEMPLATE}.snap")),
            dev,
        )?;
        storage::link(
            &snap_dir.join("vm.mem"),
            &dir.join(format!("{TEMPLATE}.mem")),
            dev,
        )?;
        let scratch = snap_dir.join(SCRATCH);
        let m = Machine {
            machine: false,
            id: &spec.id,
            dir,
            rootfs,
            scratch: Some(&scratch),
            cpus: spec.cpus,
            memory_mib: spec.memory_mib,
            nic,
        };
        self.fc.restore(&m, TEMPLATE, BOOT_TIMEOUT).await
    }

    /// Boots a template once, waits for envd and snapshots it. New sandboxes
    /// of the same size restore from it.
    pub async fn snapshot_template(
        &self,
        template: &str,
        cpus: u32,
        memory_mib: u32,
        disk_mib: u32,
        network: Option<NetworkMode>,
    ) -> Result<(String, u64)> {
        if !pyo_proto::sandbox::is_template_name(template) {
            return Err(err(
                ErrorCode::InvalidSpec,
                format!("{template:?} isn't a sandbox template name."),
            ));
        }
        if self.capability().runtime != Runtime::Firecracker {
            return Err(err(
                ErrorCode::Unsupported,
                "Template snapshots need Firecracker.",
            ));
        }
        let _files = self.template_files.read().await;
        let rootfs = self.layout.template_rootfs(template);
        if !rootfs.exists() {
            return Err(err(
                ErrorCode::NotFound,
                format!("The sandbox template {template} isn't on this server."),
            ));
        }
        let net = match network {
            None | Some(NetworkMode::Internet) => self.network().cloned(),
            Some(NetworkMode::None) => None,
        };
        if network == Some(NetworkMode::Internet) && net.is_none() {
            return Err(err(
                ErrorCode::Unsupported,
                "This server has no sandbox networking, so it can't snapshot a template with network.",
            ));
        }
        let t0 = std::time::Instant::now();
        let key = self.snapshot_key(net.is_some(), cpus, memory_mib, disk_mib);
        let final_dir = self.layout.template_snapshot(template, &key);
        let build_id = format!("tmpl-{}", crate::now_ms());
        let dir = self.layout.vm_dir(&build_id);
        // The build VM gets a tap only so the snapshot has an interface.
        // Each restore points it at its own tap and sets its own address.
        let lease = match &net {
            Some(n) => Some(n.acquire().await.map_err(runtime)?),
            None => None,
        };
        let res = async {
            let scratch = storage::empty_ext4(&self.layout.cache(), disk_mib).await?;
            let m = Machine {
                machine: false,
                id: &build_id,
                dir: &dir,
                rootfs: &rootfs,
                scratch: Some(&scratch),
                cpus,
                memory_mib,
                nic: lease.as_ref().map(|l| Nic {
                    tap: &l.tap,
                    guest: None,
                }),
            };
            let (mut vm, _) = self.fc.cold_boot(&m, BOOT_TIMEOUT).await?;
            let snap = vm.snapshot("vm").await;
            vm.kill().await;
            snap?;
            let tmp = final_dir.with_extension("tmp");
            let _ = tokio::fs::remove_dir_all(&tmp).await;
            tokio::fs::create_dir_all(&tmp).await?;
            for f in ["vm.snap", "vm.mem", SCRATCH] {
                tokio::fs::rename(dir.join(f), tmp.join(f)).await?;
            }
            storage::dig_holes(&tmp.join("vm.mem")).await?;
            let _ = tokio::fs::remove_dir_all(&final_dir).await;
            tokio::fs::rename(&tmp, &final_dir).await?;
            self.prune_snapshots(&final_dir).await;
            anyhow::Ok(())
        }
        .await;
        let _ = tokio::fs::remove_dir_all(self.layout.sandbox_top(&build_id)).await;
        if let (Some(n), Some(l)) = (&net, &lease) {
            n.release(l).await;
        }
        res.map_err(runtime)?;
        Ok((key, t0.elapsed().as_millis() as u64))
    }

    // ── Lifecycle ──────────────────────────────────────────────────────────

    pub async fn delete(&self, id: &str) -> Result<()> {
        let sbx = self.find(id)?;
        let mut vm = sbx.vm.lock().await;
        if let Some(mut v) = vm.take() {
            v.kill().await;
        }
        // Its mounts and runsc state go before its network namespace.
        self.remove_files(id).await;
        if let (Some(l), Some(n)) = (&sbx.lease, &self.net) {
            n.release(l).await;
        }
        sbx.update(|s| s.state = SandboxState::Stopped);
        self.sandboxes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        tracing::info!(id, "sandbox deleted");
        Ok(())
    }

    /// Snapshots the VM to local disk and stops it, which frees its memory.
    ///
    /// TODO(garage): upload the snapshot to Garage (holes punched, then
    /// compressed), so a sandbox resumes on any server with the same CPU
    /// vendor and a dead server loses nothing. Look at diff snapshots for
    /// pause and UFFD lazy loading for resume.
    pub async fn pause(&self, id: &str) -> Result<SandboxStatus> {
        let sbx = self.find(id)?;
        if sbx.spec().machine {
            return Err(err(
                ErrorCode::Unsupported,
                "A sandbox in machine mode can't be paused. Delete it when you're done.",
            ));
        }
        let mut slot = sbx.vm.lock().await;
        if sbx.status().state != SandboxState::Running {
            return Err(err(
                ErrorCode::Conflict,
                "Only a running sandbox can be paused.",
            ));
        }
        let Some(inst) = slot.take() else {
            return Err(err(ErrorCode::Conflict, "The sandbox has no VM."));
        };
        sbx.update(|s| s.state = SandboxState::Pausing);
        let mut vm = match inst {
            Instance::Vm(vm) => vm,
            Instance::Gvisor(mut c) => {
                return match c.checkpoint().await {
                    Ok(()) => {
                        let st = sbx.update(|s| s.state = SandboxState::Paused);
                        self.persist(&sbx, None);
                        Ok(st)
                    }
                    Err(e) => {
                        *slot = Some(Instance::Gvisor(c));
                        sbx.update(|s| s.state = SandboxState::Running);
                        Err(runtime(e))
                    }
                };
            }
        };
        let snap = vm.snapshot(PAUSE).await;
        if let Err(e) = snap {
            let _ = vm.resume().await;
            *slot = Some(Instance::Vm(vm));
            sbx.update(|s| s.state = SandboxState::Running);
            return Err(runtime(e));
        }
        vm.kill().await;
        let _ = storage::dig_holes(&vm.dir.join(format!("{PAUSE}.mem"))).await;
        let st = sbx.update(|s| s.state = SandboxState::Paused);
        self.persist(&sbx, None);
        Ok(st)
    }

    pub async fn resume(&self, id: &str) -> Result<SandboxStatus> {
        let sbx = self.find(id)?;
        let mut slot = sbx.vm.lock().await;
        if sbx.status().state != SandboxState::Paused {
            return Err(err(
                ErrorCode::Conflict,
                "Only a paused sandbox can be resumed.",
            ));
        }
        sbx.update(|s| s.state = SandboxState::Resuming);
        let dir = self.layout.vm_dir(id);
        let spec = sbx.spec();
        let rootfs = self.layout.template_rootfs(&spec.template);
        if sbx.status().runtime == Runtime::Gvisor {
            return match self
                .gvisor_start(&spec, &dir, &rootfs, sbx.lease.as_ref(), true)
                .await
            {
                Ok((c, took)) => {
                    let pid = c.pid;
                    *slot = Some(Instance::Gvisor(c));
                    let st = sbx.update(|s| {
                        s.state = SandboxState::Running;
                        s.start_ms = Some(took.as_millis() as u32);
                    });
                    self.persist(&sbx, Some(pid));
                    Ok(st)
                }
                Err(e) => {
                    sbx.update(|s| s.state = SandboxState::Paused);
                    Err(runtime(e))
                }
            };
        }
        let guest = match (&sbx.lease, &self.net) {
            (Some(l), Some(n)) => Some(n.guest_network(l)),
            _ => None,
        };
        // The writable layer is already in place, so nothing is copied.
        let m = Machine {
            machine: false,
            id,
            dir: &dir,
            rootfs: &rootfs,
            scratch: None,
            cpus: spec.cpus,
            memory_mib: spec.memory_mib,
            nic: sbx.lease.as_ref().map(|l| Nic {
                tap: &l.tap,
                guest: guest.as_ref(),
            }),
        };
        match self.fc.restore(&m, PAUSE, BOOT_TIMEOUT).await {
            Ok((vm, took)) => {
                let pid = vm.pid;
                *slot = Some(Instance::Vm(vm));
                // The restored VM has the memory file mapped, so it can go.
                for ext in ["snap", "mem"] {
                    let _ = tokio::fs::remove_file(dir.join(format!("{PAUSE}.{ext}"))).await;
                }
                let st = sbx.update(|s| {
                    s.state = SandboxState::Running;
                    s.start_ms = Some(took.as_millis() as u32);
                });
                self.persist(&sbx, Some(pid));
                Ok(st)
            }
            Err(e) => {
                sbx.update(|s| s.state = SandboxState::Paused);
                Err(runtime(e))
            }
        }
    }

    /// The edge proxy's base URL, once it listens. Ports get their URLs
    /// from it.
    pub fn set_edge_url(&self, url: Option<String>) {
        self.capability
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .edge_url = url;
    }

    /// Serves a port on the edge proxy, or changes whether it's public.
    pub async fn open_port(&self, id: &str, port: u16, public: bool) -> Result<SandboxStatus> {
        if port == 0 {
            return Err(err(ErrorCode::InvalidSpec, "The port must be 1 to 65535."));
        }
        self.change_ports(id, |ports| {
            ports.retain(|p| p.port != port);
            ports.push(OpenPort { port, public });
            ports.sort_by_key(|p| p.port);
        })
        .await
    }

    pub async fn close_port(&self, id: &str, port: u16) -> Result<SandboxStatus> {
        self.change_ports(id, |ports| ports.retain(|p| p.port != port))
            .await
    }

    async fn change_ports(
        &self,
        id: &str,
        f: impl FnOnce(&mut Vec<OpenPort>),
    ) -> Result<SandboxStatus> {
        let sbx = self.find(id)?;
        let vm = sbx.vm.lock().await;
        if sbx.status().state.is_final() {
            return Err(err(ErrorCode::Conflict, "The sandbox has ended."));
        }
        let st = sbx.update(|s| f(&mut s.ports));
        self.persist(&sbx, vm.as_ref().map(Instance::pid));
        Ok(st)
    }

    /// Ends the sandbox `ttl_secs` from now, or never. Saved to its record,
    /// so a restarted daemon keeps it.
    pub async fn set_ttl(&self, id: &str, ttl_secs: Option<u64>) -> Result<SandboxStatus> {
        pyo_proto::sandbox::check_ttl(ttl_secs).map_err(|m| err(ErrorCode::InvalidSpec, m))?;
        let sbx = self.find(id)?;
        let vm = sbx.vm.lock().await;
        if sbx.status().state.is_final() {
            return Err(err(ErrorCode::Conflict, "The sandbox has ended."));
        }
        let st =
            sbx.update(|s| s.expires_at = pyo_proto::sandbox::expiry(crate::now_ms(), ttl_secs));
        self.persist(&sbx, vm.as_ref().map(Instance::pid));
        Ok(st)
    }

    // ── Resize ─────────────────────────────────────────────────────────────

    /// Changes a running sandbox's size. Left-out fields stay. A bigger
    /// disk grows while the sandbox runs. New CPUs or memory restart it on
    /// the same disk and address: its files stay, its processes and what's
    /// in memory end.
    pub async fn resize(
        &self,
        id: &str,
        cpus: Option<u32>,
        memory_mib: Option<u32>,
        disk_mib: Option<u32>,
    ) -> Result<SandboxStatus> {
        let sbx = self.find(id)?;
        let mut slot = sbx.vm.lock().await;
        match sbx.status().state {
            SandboxState::Running => {}
            SandboxState::Paused => {
                return Err(err(
                    ErrorCode::Conflict,
                    "Resume the sandbox first, then resize it.",
                ));
            }
            _ => {
                return Err(err(
                    ErrorCode::Conflict,
                    "Only a running sandbox can be resized.",
                ));
            }
        }
        let old = sbx.spec();
        let mut new = old.clone();
        new.cpus = cpus.unwrap_or(old.cpus);
        new.memory_mib = memory_mib.unwrap_or(old.memory_mib);
        new.disk_mib = disk_mib.unwrap_or(old.disk_mib);
        new.validate()
            .map_err(|m| err(ErrorCode::InvalidSpec, m))?;
        if new.disk_mib < old.disk_mib {
            return Err(err(
                ErrorCode::InvalidSpec,
                format!("The disk can only grow. It has {} MiB.", old.disk_mib),
            ));
        }
        let restart = new.cpus != old.cpus || new.memory_mib != old.memory_mib;
        let grow = new.disk_mib > old.disk_mib;
        if !restart && !grow {
            return Ok(sbx.status());
        }
        let Some(inst) = slot.as_ref() else {
            return Err(err(ErrorCode::Conflict, "The sandbox has no VM."));
        };
        // Refused before anything changes: an envd from before growDisk
        // can't grow the guest's filesystem.
        if grow && let Instance::Vm(vm) = inst {
            let conn = envd::Conn::connect(&vm.vsock(), ENVD_TIMEOUT)
                .await
                .map_err(runtime)?;
            if negotiate(&conn.hello).unwrap_or(0) < GROW_DISK_PROTOCOL {
                return Err(err(
                    ErrorCode::Unsupported,
                    "This sandbox started before Pyo could grow disks. Make a new sandbox with a bigger disk.",
                ));
            }
        }
        if restart && new.memory_mib > old.memory_mib {
            let committed: u64 = self
                .sandboxes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .values()
                .filter(|s| s.spec().id != id)
                .map(|s| s.status())
                .filter(|s| !s.state.is_final() && s.state != SandboxState::Paused)
                .map(|s| (s.memory_mib as u64) << 20)
                .sum();
            let mem = capacity::meminfo();
            capacity::admits(
                mem,
                self.cfg.reserve_bytes(mem.total),
                self.cfg.memory_overcommit,
                committed,
                (new.memory_mib as u64) << 20,
                false,
            )
            .map_err(|m| err(ErrorCode::NoCapacity, m))?;
        }

        let dir = self.layout.vm_dir(id);
        if !restart {
            let res = match inst {
                Instance::Vm(vm) => async {
                    vm.grow_scratch(new.disk_mib).await?;
                    let mut conn = envd::Conn::connect(&vm.vsock(), ENVD_TIMEOUT).await?;
                    grow_guest(&mut conn, new.disk_mib).await
                }
                .await,
                Instance::Gvisor(_) => gvisor::grow_scratch(&dir, new.disk_mib).await,
            };
            res.map_err(runtime)?;
            *sbx.spec.lock().unwrap_or_else(|p| p.into_inner()) = new.clone();
            let st = sbx.update(|s| s.disk_mib = new.disk_mib);
            self.persist(&sbx, Some(inst.pid()));
            tracing::info!(id, disk_mib = new.disk_mib, "sandbox disk grown");
            return Ok(st);
        }

        // A restart: stop it, grow the disk while nothing uses it, start it
        // again at the new size. When that fails, at the old size. The
        // guest writes its files out first: stopping it loses what's only
        // in its memory.
        sync_guest(inst)
            .await
            .map_err(|e| runtime(e.context("writing the sandbox's files to its disk before the restart")))?;
        let mut inst = slot.take().expect("checked above");
        sbx.update(|s| s.state = SandboxState::Resuming);
        match &mut inst {
            Instance::Vm(vm) => vm.kill().await,
            Instance::Gvisor(c) => c.kill().await,
        }
        let grown = if !grow {
            Ok(())
        } else if inst_is_vm(&inst) {
            storage::grow_file(&dir.join(SCRATCH), new.disk_mib).map_err(anyhow::Error::from)
        } else {
            gvisor::grow_scratch(&dir, new.disk_mib).await
        };
        let started = match grown {
            Ok(()) => self.restart_in_place(&sbx, &new, &dir, grow).await,
            Err(e) => Err(e),
        };
        let (inst, took, size) = match started {
            Ok((i, took)) => (i, took, new),
            Err(e) => {
                tracing::warn!(id, error = %format!("{e:#}"), "sandbox didn't restart at its new size");
                match self.restart_in_place(&sbx, &old, &dir, false).await {
                    Ok((i, _)) => {
                        *slot = Some(i);
                        let pid = slot.as_ref().map(Instance::pid);
                        sbx.update(|s| s.state = SandboxState::Running);
                        self.persist(&sbx, pid);
                        return Err(err(
                            ErrorCode::Runtime,
                            "The sandbox couldn't start at its new size. It's running at its old size. Try resizing again.",
                        ));
                    }
                    Err(e2) => {
                        tracing::warn!(id, error = %format!("{e2:#}"), "sandbox didn't restart at its old size");
                        let st = sbx.update(|s| {
                            s.state = SandboxState::Failed;
                            s.error = Some("The sandbox couldn't restart after resizing. Ask the server admin to check the sandbox logs.".into());
                        });
                        self.persist(&sbx, None);
                        return Err(err(ErrorCode::Runtime, st.error.unwrap_or_default()));
                    }
                }
            }
        };
        let pid = inst.pid();
        *slot = Some(inst);
        *sbx.spec.lock().unwrap_or_else(|p| p.into_inner()) = size.clone();
        let st = sbx.update(|s| {
            s.state = SandboxState::Running;
            s.cpus = size.cpus;
            s.memory_mib = size.memory_mib;
            s.disk_mib = size.disk_mib;
            s.start_ms = Some(took.as_millis() as u32);
            s.from_snapshot = false;
        });
        self.persist(&sbx, Some(pid));
        tracing::info!(
            id,
            cpus = size.cpus,
            memory_mib = size.memory_mib,
            disk_mib = size.disk_mib,
            ms = took.as_millis() as u64,
            "sandbox restarted at its new size"
        );
        Ok(st)
    }

    /// Starts a stopped sandbox again in its own directory, on its disk and
    /// network address, at `spec`'s size. With `grow`, its guest's
    /// filesystem grows to the disk after the boot.
    async fn restart_in_place(
        &self,
        sbx: &Sandbox,
        spec: &SandboxSpec,
        dir: &Path,
        grow: bool,
    ) -> anyhow::Result<(Instance, Duration)> {
        let rootfs = self.layout.template_rootfs(&spec.template);
        if sbx.status().runtime == Runtime::Gvisor {
            let (c, took) = self
                .gvisor_start(spec, dir, &rootfs, sbx.lease.as_ref(), false)
                .await?;
            return Ok((Instance::Gvisor(c), took));
        }
        let guest = match (&sbx.lease, &self.net) {
            (Some(l), Some(n)) => Some(n.guest_network(l)),
            _ => None,
        };
        let scratch = dir.join(SCRATCH);
        let m = Machine {
            machine: spec.machine,
            id: &spec.id,
            dir,
            rootfs: &rootfs,
            scratch: Some(&scratch),
            cpus: spec.cpus,
            memory_mib: spec.memory_mib,
            nic: sbx.lease.as_ref().map(|l| Nic {
                tap: &l.tap,
                guest: guest.as_ref(),
            }),
        };
        let (mut vm, took) = self.fc.cold_boot(&m, BOOT_TIMEOUT).await?;
        let checked = async {
            if spec.machine && !systemd_runs(&vm).await {
                anyhow::bail!(NO_SYSTEMD);
            }
            if grow {
                let mut conn = envd::Conn::connect(&vm.vsock(), ENVD_TIMEOUT).await?;
                grow_guest(&mut conn, spec.disk_mib).await?;
            }
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = checked {
            vm.kill().await;
            return Err(e);
        }
        Ok((Instance::Vm(vm), took))
    }

    /// A new connection to the sandbox's envd.
    pub async fn envd(&self, id: &str) -> Result<(Arc<Sandbox>, envd::Conn)> {
        let sbx = self.find(id)?;
        let dial = {
            let vm = sbx.vm.lock().await;
            match (sbx.status().state, vm.as_ref()) {
                (SandboxState::Running, Some(Instance::Vm(vm))) => {
                    let (pin, path) = vm.vsock_pinned().map_err(runtime)?;
                    Dial::Vsock(pin, path)
                }
                (SandboxState::Running, Some(Instance::Gvisor(c))) => Dial::Door(c.door.clone()),
                (SandboxState::Paused, _) => {
                    return Err(err(
                        ErrorCode::Conflict,
                        "The sandbox is paused. Resume it first.",
                    ));
                }
                _ => return Err(err(ErrorCode::Conflict, "The sandbox isn't running.")),
            }
        };
        let conn = match dial {
            Dial::Vsock(_pin, vsock) => envd::Conn::connect(&vsock, ENVD_TIMEOUT).await,
            Dial::Door(door) => door.accept(ENVD_TIMEOUT).await,
        }
        .map_err(runtime)?;
        Ok((sbx, conn))
    }

    pub async fn exec(&self, id: &str, req: &ExecRequest) -> Result<ExecResult> {
        let (sbx, mut conn) = self.envd(id).await?;
        conn.exec(req, &sbx.spec().env).await.map_err(runtime)
    }

    // ── Upkeep ─────────────────────────────────────────────────────────────

    /// Deletes sandboxes past their lifetime and marks VMs that died.
    pub async fn sweep(&self) {
        let now = crate::now_ms();
        for sbx in self.all() {
            let st = sbx.status();
            if st.expires_at.is_some_and(|t| now >= t) {
                tracing::info!(id = %st.id, "sandbox lifetime is over");
                let _ = self.delete(&st.id).await;
                continue;
            }
            if st.state == SandboxState::Running
                && let Ok(mut vm) = sbx.vm.try_lock()
                && vm.as_mut().is_some_and(|v| v.exited())
            {
                *vm = None;
                sbx.update(|s| {
                    s.state = SandboxState::Failed;
                    s.error = Some("The sandbox VM stopped on its own.".into());
                });
                tracing::warn!(id = %st.id, "sandbox VM exited");
            }
        }
    }

    pub fn spawn_sweeper(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                me.sweep().await;
            }
        });
    }

    fn persist(&self, sbx: &Sandbox, pid: Option<u32>) {
        let rec = Record {
            spec: sbx.spec(),
            status: sbx.status(),
            pid,
            lease: sbx.lease.clone(),
        };
        let path = self.layout.vm_dir(&sbx.spec().id).join("sandbox.json");
        if let Err(e) = std::fs::write(&path, serde_json::to_vec_pretty(&rec).unwrap_or_default()) {
            tracing::warn!(error = %e, path = %path.display(), "can't save the sandbox record");
        }
    }

    /// Takes over the sandboxes a previous daemon left. Running VMs whose
    /// process is still there and paused sandboxes are kept. The rest is
    /// cleaned up. Then puts the network table in place for the kept ones,
    /// which removes the taps of the rest.
    pub async fn adopt(&self) -> usize {
        self.adopt_templates().await;
        let mut leases = Vec::new();
        let adopted = self.adopt_vms(&mut leases).await;
        if let Some(net) = &self.net {
            match net.sync(&leases).await {
                Ok(()) => {
                    self.capability
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .network = true;
                    tracing::info!(pool = %net.cfg.pool, "sandbox networking is on");
                }
                Err(e) => {
                    let detail = format!("{e:#}");
                    tracing::warn!(error = %detail, "sandbox networking is off");
                    self.capability
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .checks
                        .push(pyo_proto::sandbox::Check {
                            name: "networkSetup".into(),
                            ok: false,
                            detail,
                        });
                }
            }
        }
        adopted
    }

    async fn adopt_vms(&self, leases: &mut Vec<(Lease, bool)>) -> usize {
        let Ok(mut rd) = tokio::fs::read_dir(self.layout.sandboxes()).await else {
            return 0;
        };
        let mut adopted = 0;
        while let Ok(Some(e)) = rd.next_entry().await {
            // The directory is named by the instance ID (see storage).
            let name = e.file_name().to_string_lossy().into_owned();
            let dir = self.layout.vm_dir(&name);
            let rec: Option<Record> = std::fs::read(dir.join("sandbox.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
            // A sandbox of the other runtime can't be kept: KVM came or went.
            let runtime_now = self.capability().runtime;
            let keep = match &rec {
                Some(r) if r.status.runtime != runtime_now => None,
                Some(r) if r.status.state == SandboxState::Paused => Some(None),
                Some(r) if runtime_now == Runtime::Gvisor => match &self.gv {
                    Some(gv) => gv
                        .adopt(&name, &dir, r.lease.is_some())
                        .await
                        .map(|c| Some(Instance::Gvisor(c))),
                    None => None,
                },
                Some(r) => match r.pid {
                    Some(pid) if crate::firecracker::is_firecracker(pid) => {
                        Vm::adopt(&r.spec.id, &dir, pid)
                            .ok()
                            .map(|vm| Some(Instance::Vm(vm)))
                    }
                    _ => None,
                },
                None => None,
            };
            match (rec, keep) {
                (Some(r), Some(vm)) if storage::instance_id(&r.spec.id) == name => {
                    let id = r.spec.id.clone();
                    if let Some(l) = &r.lease {
                        leases.push((l.clone(), vm.is_some()));
                    }
                    let sbx = Arc::new(Sandbox {
                        spec: StdMutex::new(r.spec),
                        status: StdMutex::new(r.status),
                        vm: Mutex::new(vm),
                        lease: r.lease,
                    });
                    self.sandboxes
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(id.clone(), sbx);
                    adopted += 1;
                }
                _ => {
                    if let Some(gv) = &self.gv {
                        gv.teardown(&name, &self.layout.sandbox_top(&name)).await;
                    }
                    let _ = tokio::fs::remove_dir_all(self.layout.sandbox_top(&name)).await;
                }
            }
        }
        adopted
    }

    /// Stops every VM. For tests and for turning sandboxes off.
    pub async fn delete_all(&self) {
        for s in self.all() {
            let _ = self.delete(&s.spec().id).await;
        }
    }

    pub fn root(&self) -> PathBuf {
        self.layout.root.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A manager over `root`, on a server that runs `runtime`.
    fn manager(root: &Path, runtime: Runtime) -> Manager {
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "serverId": "srv1",
            "listen": "127.0.0.1:0",
            "firecracker": "/nonexistent/firecracker",
            "kernel": "/nonexistent/vmlinux",
            "envd": "/nonexistent/pyo-envd",
            "keys": [],
            "root": root,
        }))
        .unwrap();
        let fc = Firecracker {
            firecracker: "/nonexistent/firecracker".into(),
            kernel: "/nonexistent/vmlinux".into(),
            jailer: None,
            cpu_template: None,
            serial: false,
        };
        let capability = CapabilityReport {
            runtime,
            ..Default::default()
        };
        Manager::new(cfg, Layout::new(root, false), fc, capability)
    }

    /// A manager over `root`, with a paused sandbox left there by a
    /// previous daemon. A paused sandbox has no process, so it's adopted
    /// without a VM.
    async fn with_paused(root: &Path, id: &str) -> Manager {
        let layout = Layout::new(root, false);
        let dir = layout.vm_dir(id);
        if !dir.join("sandbox.json").exists() {
            std::fs::create_dir_all(&dir).unwrap();
            let mut spec = SandboxSpec::new(id, "tm_one", "node-22");
            spec.ttl_secs = Some(60);
            let status = SandboxStatus {
                id: id.into(),
                team: "tm_one".into(),
                template: "node-22".into(),
                state: SandboxState::Paused,
                runtime: Runtime::Firecracker,
                cpus: 1,
                memory_mib: 512,
                disk_mib: 2048,
                network: NetworkMode::None,
                labels: Default::default(),
                created_at: 1,
                started_at: Some(1),
                expires_at: pyo_proto::sandbox::expiry(crate::now_ms(), spec.ttl_secs),
                start_ms: None,
                from_snapshot: false,
                memory_used: None,
                error: None,
                ports: Vec::new(),
            };
            let rec = Record {
                spec,
                status,
                pid: None,
                lease: None,
            };
            std::fs::write(dir.join("sandbox.json"), serde_json::to_vec(&rec).unwrap()).unwrap();
        }
        let mgr = manager(root, Runtime::Firecracker);
        assert_eq!(mgr.adopt().await, 1);
        mgr
    }

    #[tokio::test]
    async fn machine_mode_needs_kvm() {
        let root = std::env::temp_dir().join(format!("pyo-sbx-machine-{}", std::process::id()));
        let mgr = manager(&root, Runtime::Gvisor);
        let mut spec = SandboxSpec::new("sbx_abcdefghijklmnop", "tm_one", "node-22");
        spec.memory_mib = 4096;
        spec.machine = true;
        let e = mgr.create(spec).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Unsupported);
        assert_eq!(e.message, "Machine mode needs a sandbox server with KVM.");
    }

    #[tokio::test]
    async fn a_new_lifetime_outlives_a_daemon_restart() {
        let root = std::env::temp_dir().join(format!("pyo-sbx-ttl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let id = "sbx_abcdefghijklmnop";

        // A year, then no lifetime at all: each is kept across restarts.
        let mgr = with_paused(&root, id).await;
        let year = pyo_proto::sandbox::MAX_TTL_SECS;
        let st = mgr.set_ttl(id, Some(year)).await.unwrap();
        let want = st.expires_at.unwrap();
        assert!(want > crate::now_ms() + (year - 60) * 1000);
        let mgr = with_paused(&root, id).await;
        assert_eq!(mgr.status(id).unwrap().expires_at, Some(want));

        assert_eq!(mgr.set_ttl(id, None).await.unwrap().expires_at, None);
        let mgr = with_paused(&root, id).await;
        assert_eq!(mgr.status(id).unwrap().expires_at, None);
        mgr.sweep().await;
        assert!(mgr.find(id).is_ok(), "no lifetime: the sweeper keeps it");

        assert!(mgr.set_ttl(id, Some(0)).await.is_err());
        assert!(mgr.set_ttl(id, Some(year + 1)).await.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
