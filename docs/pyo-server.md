# pyo-server

Design for `pyo-server`, the command line that replaces the setup scripts on the machine being set up. Status: stages 1 to 3 and stage 4's `install` and uninstall built for 0.53.0 (2026-12-01). Not built: stage 4's host part (`pyo-server host`, the take-over of the machine Pyo runs on through `host-units.sh`) and stage 5.

Decided 2026-12-01 by the owner:

- In 0.53.0, the machine Pyo runs on keeps its scripts: `install.sh`, `connect-this-machine.sh`, `tailnet-this-machine.sh` and their timers are unchanged, and Pyo's commands for that machine stay `connect.sh`. `pyo-server install` ships but isn't the public install line yet.
- Stage 4's host part comes after 0.53.0.
- The open questions take their recommended answers.

Decided 2026-11-29 by the owner:

- Build `pyo-server`, a Rust command line tool that replaces `install.sh`, `connect.sh`, `join.sh` and `sandbox.sh` on the machine being set up.
- The name is `pyo-server`.
- `pyo` (`crates/pyo-cli`) stays the tool for a laptop and CI.
- A sandbox server and a cluster's server stay separate commands and separate flows.

Everything else in this document is a proposal. [Changes from the starting proposal](#changes-from-the-starting-proposal) lists where it departs from what was proposed to the owner, and why.

## Contents

1. [Goal and non-goals](#1-goal-and-non-goals)
2. [Inventory](#2-inventory)
3. [Design](#3-design)
4. [The bootstrap and the trust chain](#4-the-bootstrap-and-the-trust-chain)
5. [The token](#5-the-token)
6. [Compatibility and migration](#6-compatibility-and-migration)
7. [The four contexts](#7-the-four-contexts)
8. [Stages](#8-stages)
9. [Test plan](#9-test-plan)
10. [Risks](#10-risks)
11. [Docs and release notes](#11-docs-and-release-notes)
12. [Open questions](#12-open-questions)
13. [Changes from the starting proposal](#changes-from-the-starting-proposal)

## 1. Goal and non-goals

### Goal

- One static binary, `pyo-server`, does what the four scripts do today, with the same result on the machine.
- The dashboard still shows one line to paste.
- Each shared step exists once. Today about 20 blocks are copied between the scripts and held equal by `scripts_share_the_pinned_installers` in `crates/pyo-api/src/join.rs`.
- Steps are tested as Rust code with a fake machine, not as bash functions with stubbed commands.
- A command carries one token instead of up to eight flags.
- Output stays short and plain with live progress. Errors say what is wrong and what to do next.
- A server set up by a script is taken over without a new join.
- A user does nothing at the release that introduces it.

### Non-goals

- No change to what ends up on the machine: the same files, units, timers, firewall rules, packages and k3s settings. Section 2 is the list.
- No new automatic updates on customers' servers. On a Pyo without the self-update role only the verifier (`pyo-verify`) acts by itself, and that stays so. `RELEASING.md` "Automatic updates without the self-update role" says Pyo has no switch that makes the verifier run, and not to add one.
- `pyo-verify` is not merged into `pyo-server`. See [open question 6](#12-open-questions).
- `pyo` and `deploy/cli.sh` are not changed.
- The development scripts (`scripts/pyo-up.sh`, `scripts/setup-host.sh`, `scripts/join-node.sh`) are not replaced in stages 1 to 4. See [open question 7](#12-open-questions).
- No Windows or macOS build. The scripts run on Linux only.
- No support for a new processor. `install.sh`, `connect.sh` and `join.sh` refuse anything but x86-64 today, and `pyo-server` refuses the same way. Only `sandbox` runs on arm64, as `sandbox.sh` does.

## 2. Inventory

This is the checklist the port is tested against. Each table was read from the script named, on branch `dev` at commit `b4816b3`, except `sandbox.sh`, read from branch `feat/sandbox-without-tailscale-daemon`.

Not read in full: `scripts/pyo-up.sh`, `scripts/setup-host.sh` and `scripts/join-node.sh`. Only their headers and their shared blocks were read. Not read at all: the pyo-web repository, which builds pyo.dev. What this document says about pyo.dev comes from `RELEASING.md` "Install scripts on pyo.dev".

### 2.1 The scripts and where they come from

| Script | Lines | Runs on | Served from |
|---|---|---|---|
| `deploy/install.sh` | 2,444 | The first machine of a self-hosted Pyo | `https://pyo.dev/install.sh` (the latest release's), `https://pyo.dev/v/<version>/install.sh`, the GitHub release |
| `crates/pyo-api/assets/connect.sh` | 1,997 | A cluster's first server | `<pyo>/install/connect.sh` (`serve_connect`), pyo.dev, the GitHub release |
| `crates/pyo-api/assets/join.sh` | 940 | Another server of a cluster | `<pyo>/install/join.sh` (`serve`), pyo.dev, the GitHub release |
| `deploy/sandbox.sh` | 1,072 on `dev`, 1,137 on the branch | A sandbox server | `<pyo>/install/sandbox.sh` (`serve_sandbox`), pyo.dev, the GitHub release, and for a development build `raw.githubusercontent.com/upsetdev/pyo/<commit>/deploy/sandbox.sh` (`SandboxFiles::script_base`) |
| `host-units.sh` | made at run time | The machine Pyo runs on | `<pyo>/install/host-units.sh`. `HOST_UNITS` in `join.rs` cuts `host_units()` out of `install.sh` |
| `crates/pyo-api/src/cloud/boot.sh` | 78 | A Hetzner server's first boot | Inside the server's user data (`cloud::user_data`) |
| `deploy/cli.sh` | 121 | A laptop or CI | pyo.dev, the GitHub release. Not replaced |

Which address a command names is decided in `join.rs`:

- `scripts_url(reach)`: `PYO_SCRIPTS_URL` when set, else Pyo itself at `<url>/install` when another machine can reach it over HTTPS or a private address, else `published_scripts_url()`.
- `scripts_url_before_tailnet()`: `PYO_SCRIPTS_URL` when set, else `published_scripts_url()`. Used by every command that carries a Tailscale key, because the machine is not on the tailnet yet.
- `published_scripts_url()`: `https://pyo.dev/v/<version>`, or the GitHub release for a release candidate.
- `local_scripts_url()`: `http://127.0.0.1:8000/install`, for "This machine". A service with public port 8000 takes that address too, so everything on Pyo's own server connects to the ClusterIP of the Service `pyo` instead (curl's `--connect-to`, `pyo_curl` in the scripts and `Kube::pyo_here` in pyo-server), or not at all.
- `pinned(base, args)` adds `--version <this Pyo's version>` when the base is a mirror.

### 2.2 Copied blocks

Marked `# >>> pyo:<name>` and `# <<< pyo:<name>`.

| Block | `install.sh` | `connect.sh` | `join.sh` | `sandbox.sh` | Also in | What it is |
|---|---|---|---|---|---|---|
| `progress` | yes | yes | yes | yes | `scripts/pyo-up.sh` | The step checklist: `say`, `ok_line`, `dot_line`, `progress_start`, `progress_tick`, `progress_end`, `wait_until`, `quietly` |
| `release` | | yes | yes | yes | | `run_release`: with `--version` of another release, runs that release's script from `https://pyo.dev/v/<version>/` |
| `become-root` | | yes | yes | | | Runs the script again through sudo |
| `k3s-pin` | | yes | yes | | `scripts/join-node.sh` | The four lines of `deploy/k3s.env` |
| `k3s` | yes | yes | yes | | `scripts/setup-host.sh`, `scripts/join-node.sh` | `k3s_fetch`, `k3s_install` |
| `small-machine` | yes | yes | yes | | `scripts/setup-host.sh`, `scripts/join-node.sh` | `small_machine`, `k3s_memory_refresh`, and the helper `/usr/local/lib/pyo-memory.sh` |
| `repos` | | yes | yes | yes | `scripts/join-node.sh` | `signing_key`, `tailscale_install`, the two key fingerprints |
| `tailnet-lock` | | yes | yes | yes | | `tailnet_lock_wait` |
| `k3s-tailnet` | yes | yes | yes | | | `k3s_tailnet_config` |
| `tailnet-host` | | yes | yes | yes | | `tailnet_host`, `tailnet_hostport` |
| `web-ports` | yes | yes | | | | `web_ports_busy` and its helpers |
| `registries` | yes | yes | yes | | | `registries_yaml`, `registries_merge` |
| `own-pyo` | yes | yes | | | `scripts/pyo-up.sh`, `addresses.sh` | `pyo_ip`, `pyo_curl` |
| `upgrader-rbac` | yes | | | | `crates/pyo-agent/src/upgrade.rs` (as JSON, compared by a test) | The upgrader's ServiceAccount, Role and RoleBinding |
| `connect-args`, `connect-lock`, `auto-update`, `install-url`, `tailnet-switch`, `foreign-operators`, `agent-manifest`, `agent-apply` | | yes | | | | Only in `connect.sh`. Marked so the tests in `join.rs` can cut them out and run them |

Copied without markers:

- The AppArmor profile is in `install.sh`, `connect.sh` and `join.sh`. `scripts_carry_the_apparmor_profile` holds each equal to `crates/pyo-api/assets/cri-containerd.apparmor.d`.
- `nvidia_gpu` is in `connect.sh` and `join.sh`. No test compares the two copies.
- `host_units`, `bootstrap_key` and `pyo_addresses` are in `install.sh` and `scripts/pyo-up.sh`. `install_and_pyo_up_share_the_host_setup` holds them equal.

### 2.3 `deploy/install.sh`

**Flags and environment**

| Flag | Environment | Meaning |
|---|---|---|
| `--version X` | `PYO_VERSION` | A release instead of the latest |
| `--yes`, `-y` | `PYO_YES` | Don't ask before an update with notices, or before an uninstall |
| `--uninstall` | | Remove Pyo |
| `--purge` | | With `--uninstall`: delete the volumes' data too |
| `--keep-k3s` | | With `--uninstall`: keep k3s |
| `--remove-k3s` | | With `--uninstall`: remove a k3s Pyo installed even when other things run in it |
| `--dry-run` | | With `--uninstall`: only say what it would do |
| `-h`, `--help` | | Usage |
| | `PYO_UPDATE_SOURCE` | Where releases are looked up. Default `https://api.github.com/repos/upsetdev/pyo`. Anything else is a mirror and the only place asked |
| | `PYO_TELEMETRY=off` | Don't count the install, and start Pyo with usage counts off |
| | `NO_COLOR` | No colors |
| | `PYO_MEMINFO`, `PYO_ADDRESSES_SH`, `K3S_UNIT`, `K3S_TAILNET_CONFIG`, `REGISTRIES_FILE` | Paths the tests replace |

**Steps, in the order of `main`**

| # | Step | Function | What it does |
|---|---|---|---|
| 1 | Arguments | `defaults`, `parse_args` | Checks the version's form. `--purge`, `--keep-k3s`, `--remove-k3s` and `--dry-run` need `--uninstall` |
| 2 | Root | `become_root` | Without root: `exec sudo env … bash -c "<settings> <every function> main"`. The variables in `SETTINGS` and every `PYO_*` variable go along |
| 3 | Uninstall | `uninstall_pyo` | Only with `--uninstall`. See below |
| 4 | Machine | `check_system` | Linux, x86-64, and the tools `curl sed grep awk sort ss` |
| 5 | Release lookup | `fetch_release`, `release_meta` | The latest: `https://api.pyo.dev/v1/releases/latest`, then GitHub. `--version`: GitHub's `releases/tags/v<version>`, then `https://api.pyo.dev/v1/releases/tags/v<version>`. Three tries each. A 404 is not tried again |
| 6 | `release.json` | `fetch_release_file` | From the release's asset address, else `https://api.pyo.dev/v1/releases/download/<tag>/release.json`. Refused at 4 MiB or more |
| 7 | Signature | `verify_release`, `find_cosign` | `cosign verify-blob` with the bundle `release.json.sigstore.json`, identity regexp `RELEASE_SIGNER`, issuer `RELEASE_ISSUER`. cosign is the machine's own, else `cosign-linux-amd64` v3.1.4 checked against `COSIGN_SHA256_AMD64` |
| 8 | Read it | `fetch_release` | With `sed`: `version`, `images.agent` (must be pinned by digest), `minFrom`, `manualOnly`, `beforeYouUpdate` |
| 9 | Installed already | `installed`, `current_version` | k3s is there and `pyo-system` has the Deployment `pyo`. The version is its image tag |
| 10 | Update rules | `check_update` | The same version: refresh k3s settings and host scripts, print the addresses, stop. Older than the running one: refused. `minFrom` checked. Notices printed, then `Update now? [y/N]` on `/dev/tty` unless `--yes` |
| 11 | Ports | `check_ports` | Fresh install only. 8000, 5005, 5006 and, without k3s, 6443 must be free. 80 or 443 in use is a yellow line, not an error |
| 12 | k3s | `install_k3s` | See "k3s" below |
| 13 | Images | `pull_release_images`, `pull_image`, `registry_check` | Waits for containerd (120 s). Each image of the manifests is pulled with `k3s crictl pull`, after an anonymous token and a `HEAD` at ghcr.io or Docker Hub. Three tries per registry, 2, 4 and 8 s apart, or Docker Hub's `Retry-After` up to 60 s. ClickHouse is skipped when it stays stopped (`clickhouse_off`) |
| 14 | Host scripts | `host_units` | See "Written on the machine" |
| 15 | Upgrader | `run_upgrader` | Namespace `pyo-system`. Secret `pyo-admin` (16 random bytes as hex) unless there. ConfigMap `pyo-install` with `telemetry=off`, fresh install only. `/etc/pyo/bootstrap-key` and Secret `pyo-bootstrap`. ConfigMap `pyo-upgrade-install-<time>` with `release.json`. The upgrader's RBAC. A Job with the agent image and `upgrade /release/release.json`. Waits up to 380 rounds of 5 s. Reads the log line `pyoUpgradeOutcome` |
| 16 | Dashboard | `dashboard_up` | Waits up to 300 s for `http://127.0.0.1:8000/api/v1/meta` |
| 17 | Count | `count_install` | Fresh install only, unless telemetry is off: `POST https://api.pyo.dev/v1/installs` with the version, `linux` and the processor |
| 18 | Agent | `update_local_agent` | Update only: sets the image of `deployment/pyo-agent`, waits 180 s for the rollout |
| 19 | Connect or refresh | `connect-this-machine.sh` | Fresh: connects this machine as a cluster. Update: `connect-this-machine.sh refresh` |
| 20 | Addresses | `pyo_addresses` | Waits up to 90 s for the HTTPS certificate, then prints Public, Tailnet, Network and Local |
| 21 | Sign-in | `print_sign_in`, `first_sign_in_pending` | The first login while nobody signed in. Asks `/install/first-sign-in?key=` |

**k3s (`install_k3s`)**

| Case | What happens |
|---|---|
| k3s is installed | `k3s_memory_refresh later`, `registries_merge`, one restart when either changed |
| No k3s | The pins come from `release.json`'s `k3s` (`k3s_pin`). `k3s_fetch`: k3s's installer from `raw.githubusercontent.com/k3s-io/k3s/<pinned tag>/install.sh` against `installerSha256`, the binary from the k3s GitHub release against `amd64Sha256`. `apparmor_workaround`. `/etc/rancher/k3s/config.yaml` with `secrets-encryption: true` and `secrets-encryption-provider: secretbox`. `k3s_tailnet_config` when the machine is on a tailnet already. `registries_merge --local`. `small_machine`. `k3s_install server --disable traefik`. The marker `/etc/pyo/k3s-installed` |
| Both | Waits 180 s for `k3s kubectl get nodes` |

**Written on the machine**

| Path | Mode | By |
|---|---|---|
| `/usr/local/bin/k3s` and what k3s's installer adds | | `k3s_install` |
| `/etc/rancher/k3s/config.yaml` | | `install_k3s` |
| `/etc/rancher/k3s/registries.yaml` | 0600 | `registries_merge` |
| `/etc/rancher/k3s/config.yaml.d/40-pyo-tailnet.yaml` | | `k3s_tailnet_config` |
| `/etc/systemd/system/tailscaled.service.d/pyo-k3s.conf` | | `k3s_tailnet_config`, then `systemctl daemon-reload`. `RuntimeDirectoryPreserve=yes` and `ExecStartPost=` `systemctl try-restart --no-block k3s.service k3s-agent.service`. A Tailscale update restarts tailscaled, which makes `tailscale0` anew. Flannel runs over it and loses its routes to the other servers until k3s restarts. The tailnet pods mount `/var/run/tailscale`, which tailscaled keeps across the restart |
| `/etc/rancher/k3s/config.yaml.d/50-pyo-memory.yaml` | | `pyo-memory.sh k3s-config`, at each k3s start |
| `/usr/local/lib/pyo-memory.sh` | 0755 | `small_machine` |
| `/etc/systemd/system/k3s.service.d/pyo-memory.conf` | | `small_machine` |
| `/etc/systemd/system/pyo-zram.service` | | `small_machine`, enabled |
| `/run/pyo-k3s.env`, `/run/pyo-zram` | | The helper, at boot |
| `/etc/apparmor.d/cri-containerd.apparmor.d` | 0644 | `apparmor_workaround`, only on Ubuntu with kernel 6.17 or newer and `apparmor_restrict_unprivileged_unconfined=1`, and never over someone else's profile |
| `/usr/local/lib/pyo/connect-this-machine.sh`, `tailnet-this-machine.sh`, `pyo-reset-login` | 0755 | `host_units` |
| `/usr/local/lib/pyo/addresses.sh` | 0644 | `host_units` |
| `/usr/local/bin/pyo-reset-login` | symlink | `host_units` |
| `/etc/systemd/system/pyo-connect.service`, `pyo-connect.timer` | | `host_units`. Every minute. It disables itself once this machine is connected and its admission policy is there |
| `/etc/systemd/system/pyo-tailnet.service`, `pyo-tailnet.timer` | | `host_units`. Every minute, for good |
| `/etc/pyo/bootstrap-key` | 0600, directory 0700 | `bootstrap_key`. 32 random bytes as hex |
| `/etc/pyo/k3s-installed` | | `install_k3s` |
| `/etc/pyo/refresh-tried`, `refresh-failed`, `refresh-runs` | | `connect-this-machine.sh` |
| `/etc/pyo/k3s-tailnet-failed`, `/etc/pyo/host-units` | | `tailnet-this-machine.sh` |
| `/run/pyo-connect.lock`, `/run/pyo-tailnet.lock` | | The two host scripts |

`install.sh` installs no package and adds no firewall rule itself. `connect.sh`, run by `connect-this-machine.sh`, does both.

**The three host scripts**

| Script | Run by | What it does |
|---|---|---|
| `connect-this-machine.sh` | `pyo-connect.timer`, `tailnet-this-machine.sh`, `install.sh` | Takes `/run/pyo-connect.lock`. Asks `GET /install/this-machine?key=`. State `connect`: runs the command Pyo answers with. State `connected`: runs `curl http://127.0.0.1:8000/install/connect.sh \| bash` when Pyo says `"refresh":true` (mode `auto`), or when asked (mode `refresh`), or when the admission policy is missing. Reports with `POST /install/this-machine/refresh`. Mode `auto` runs once per Pyo version and install, again an hour after a failure, and at most 4 times a day |
| `tailnet-this-machine.sh` | `pyo-tailnet.timer` | Takes `/run/pyo-tailnet.lock`. Reports this machine's Tailscale address and name with `POST /install/this-machine/tailnet`. On `"state":"join"` it runs `connect.sh --tailnet-only` with the key Pyo hands over in `TS_AUTHKEY`. Then it fetches `/install/host-units.sh` and runs it when its SHA-256 differs from `/etc/pyo/host-units`. Then it runs `connect-this-machine.sh auto` |
| `pyo-reset-login [EMAIL]` | An admin | `POST /install/reset-login` with the bootstrap key, then prints one-time links with `addresses.sh` |

`addresses.sh` (about 245 lines, sourced) finds this machine's public IP from its network cards, six clouds' metadata services (AWS, Google Cloud, Azure, Alibaba, Tencent, Scaleway) and the agent's node annotation. It reads the certificate `pyo-tls---dashboard` in `pyo-gateway`, and deletes it to ask again when Let's Encrypt refused it 15 minutes ago or more.

**What it needs from Pyo and from outside**

| What | Where |
|---|---|
| Pyo on this machine | `/api/v1/meta`, `/install/first-sign-in`, `/install/this-machine`, `/install/this-machine/refresh`, `/install/this-machine/tailnet`, `/install/connect.sh`, `/install/host-units.sh`, `/install/reset-login`. Each `/install/` call but the two scripts carries the bootstrap key |
| Releases | `api.pyo.dev`, `api.github.com`, GitHub's release assets |
| k3s | `raw.githubusercontent.com`, `github.com/k3s-io/k3s/releases` |
| cosign | `github.com/sigstore/cosign/releases` |
| Images | `ghcr.io`, `auth.docker.io`, `registry-1.docker.io` |
| Install count | `api.pyo.dev/v1/installs` |

**Update.** The same command again. An update from the dashboard does not run `install.sh`: the agent runs the upgrader (`crates/pyo-agent/src/upgrade.rs`), and the host scripts follow through `/install/host-units.sh` within a minute (`RELEASING.md` "The server Pyo runs on").

**Uninstall (`uninstall_pyo`)**

| # | What |
|---|---|
| 1 | Finds what is there: k3s, the marker, Pyo's AppArmor profile, the timers |
| 2 | `k3s_foreign`: lists what runs in k3s that is neither Pyo's nor k3s's own. A k3s Pyo installed is removed only when that list is empty, or with `--remove-k3s` |
| 3 | Prints what will go, then asks `Type yes to uninstall Pyo:` on `/dev/tty` unless `--yes` or `--dry-run` |
| 4 | Stops and removes the four units, `/usr/local/lib/pyo`, `/usr/local/bin/pyo-reset-login` |
| 5 | k3s is Pyo's: moves `/var/lib/rancher/k3s/storage` to `/var/lib/pyo-kept/<time>/storage` unless `--purge`, runs `k3s-killall.sh` and `k3s-uninstall.sh`, removes the memory drop-ins, the helper, `pyo-zram.service`, Pyo's AppArmor profile, and the ufw rules commented `Pyo ingress` or `k3s over Tailscale` |
| 6 | k3s stays: downloads `connect.sh` of the same release (`fetch_connect`) and runs it with `--uninstall --with-pyo --yes`, plus `--keep-data` unless `--purge` |
| 7 | Removes `/etc/pyo`, or all of it but the marker when k3s stayed because of foreign things |
| 8 | Says where the kept files are, which other servers to uninstall, and that Tailscale stays |

### 2.4 `crates/pyo-api/assets/connect.sh`

**Flags and environment**

| Flag | Meaning |
|---|---|
| `--api URL` | Where the agent reaches Pyo |
| `--token T` | The connect token. Hex. One hour, one agent (`install.rs` `new_connect_token`, `CONNECT_TOKEN_HOURS`) |
| `--install-url URL` | Where the server gets the agent's manifest and the gateway's CRDs when that differs from `--api` (a hosted Pyo). Kept in `/etc/pyo/install-url` |
| `--tailscale-key K` | Joins the tailnet first. Also `TS_AUTHKEY` |
| `--registry HOST:PORT`, `--registry-token T` | Pyo's registry door and the cluster's pull login. The token is hex |
| `--local-registry` | A registry in this cluster instead |
| `--tailnet-only` | Only join the tailnet, and move k3s onto it |
| `--tailnet SUFFIX` | With `--tailnet-only`: leave another tailnet for this one |
| `--auto-update`, `--no-auto-update` | Set up or remove the verifier. Without either, the choice in `/etc/pyo/auto-update` stays |
| `--uninstall`, `--keep-data`, `--yes`, `--dry-run`, `--with-pyo` | Remove what Pyo put into the cluster |
| `--version X` | Run that release's `connect.sh` instead (`run_release`) |
| `KUBECONFIG` | With `--uninstall`: use `kubectl` and that cluster |

**Steps, in file order**

| # | Step | Function | What it does |
|---|---|---|---|
| 1 | Release | `run_release` | With `--version` of another release, downloads `https://pyo.dev/v/<version>/connect.sh` and runs it |
| 2 | Root | `become_root` | Through sudo. Not for `--uninstall` with `KUBECONFIG` or without k3s |
| 3 | Arguments | `pyo:connect-args` | |
| 4 | Uninstall | `uninstall` | Only with `--uninstall`. See below |
| 5 | Lock | `connect_lock` | `flock` on `/run/pyo-connect.lock` as file 9. Waits for another setup. The verifier takes the same lock (`crates/pyo-verify/src/run.rs` `LOCK`). Not taken with `--tailnet-only` |
| 6 | Refresh | `agent_settings` | Without `--api` and `--token` on a machine with k3s: reads `PYO_API_URL` and `PYO_AGENT_TOKEN` from the Secret `pyo-agent`. An in-cluster address becomes `http://127.0.0.1:8000`. The kept install address is used |
| 7 | Checks | `api_ok` | `--api` and `--install-url` must be `https://`, or `http://` to a private, loopback, tailnet or cluster address. Root, Linux, x86-64, `curl`. The token must be hex |
| 8 | Tailscale | `tailscale_install`, `tailnet_switch`, `tailnet_lock_wait` | When there is a key, or `--tailnet-only`, or Tailscale is installed. Installs it from Tailscale's repository. `systemctl enable --now tailscaled`. Logs out first when `--tailnet` names another tailnet. `tailscale up --authkey <key> --hostname <hostname> --timeout 120s`. With Tailnet Lock on, prints `tailscale lock sign <key>` and waits up to an hour |
| 9 | Tailnet only | `k3s_move_to_tailnet`, `k3s_unit_unpin`, `k3s_ready` | With `--tailnet-only` and k3s active: writes the tailnet drop-in. Takes `--node-ip`, `--advertise-address` and `--flannel-iface` out of `k3s.service`'s `ExecStart`, because they win over the drop-in, and runs `systemctl daemon-reload`. Restarts k3s, waits for the node's address and every rollout in `pyo-system`, annotates `flannel.alpha.coreos.com/public-ip`. Does nothing when the drop-in is current, the unit has none of those flags and the node already has its tailnet address. When k3s does not come back, it restores the drop-in and the unit, restarts k3s and exits 3. `pyo-server tailnet` does the same (`host/k3s.rs` `without_address_flags`) |
| 10 | Automatic updates | `auto_update_choice`, `auto_update_off` | Keeps the flag in `/etc/pyo/auto-update`. Removes the verifier with `--no-auto-update`. Nothing on the machine Pyo runs on |
| 11 | Install address | `install_url_keep` | Keeps or removes `/etc/pyo/install-url` |
| 12 | Names to addresses | `tailnet_url`, `tailnet_hostport` | A `*.ts.net` name in `--api`, the install address or `--registry` becomes its IPv4 from `tailscale ip -4 <name>`, else from DNS |
| 13 | Ports 80 and 443 | `web_ports_busy` | First connect only. When taken, the manifest request gets `&webPorts=busy`, and Pyo turns public traffic off for the cluster (`install.rs` `web_ports_busy`) |
| 14 | Foreign operators | `no_foreign_operators` | Stops when cert-manager or Envoy Gateway is there and not Pyo's |
| 15 | Manifest | `pyo:agent-manifest` | `GET <install address>/install/agent.yaml?token=<token>`. 404, 409, 410 and no answer each have their own message |
| 16 | Firewall | | With ufw active: `ufw allow 80/tcp` and `443/tcp` commented `Pyo ingress` unless the ports are taken, and `ufw allow in on tailscale0` commented `k3s over Tailscale` when on a tailnet |
| 17 | AppArmor | `apparmor_workaround` | As in `install.sh` |
| 18 | GPU | `nvidia_gpu` | Finds an NVIDIA device in `/sys/bus/pci/devices`. Without a working `nvidia-smi`: label `pyo/gpu=no-driver`. Installs the NVIDIA Container Toolkit from NVIDIA's repository when missing. Labels `pyo/gpu=nvidia`, `pyo/gpu-model`, `pyo/gpu-memory-mib`. The driver is never installed |
| 19 | Registries | `registries_merge` | `--door <registry> <token>`, or `--local`, or only the ghcr.io fallback |
| 20 | k3s | `k3s_fetch`, `small_machine`, `k3s_install` | No k3s: the pinned k3s from the `pyo:k3s-pin` block. `config.yaml` with secrets encryption, `disable: traefik` and the GPU labels. The tailnet drop-in. `k3s_install server`. k3s there: `k3s_memory_refresh later`, and one restart when the registries, the GPU toolkit or the memory settings changed |
| 21 | Wait | `k3s_up` | 180 s. Then step 14 again, and the GPU labels on an existing node |
| 22 | Gateway CRDs | `gateway_crds` | `GET <install address>/install/gateway-crds.yaml`, with `?gatewayApi=1` when the cluster has no Gateway API or Pyo's own copy. Server-side apply. Restarts `envoy-gateway` when it ran without its CRDs |
| 23 | Local registry | `local_registry` | With `--local-registry`: a PVC of 20Gi, the registry (`registry:3.1.3` pinned by digest), its Service, the door's Service, and the DaemonSet `pyo-registry-host` (`alpine/socat:1.8.1.3` pinned by digest) |
| 24 | Agent | `apply_agent` | Server-side apply of the manifest, tried for 5 minutes with a delay that doubles from 5 s to 30 s. Kubernetes older than 1.30 goes on without the admission policy. Then waits 180 s for `deployment/pyo-agent` |
| 25 | Verifier | `auto_update_on` | With automatic updates on: downloads `pyo-verify-linux-<arch>` from the GitHub release named on the `pyo:verify-pin` lines, checks its SHA-256 against the pin, runs `pyo-verify install --url <install address>`, with `--channel rc` for a release candidate. A script without pins installs none. Nothing here fails the connect |
| 26 | Done | | `Connected <hostname>. It shows up in Pyo in a few seconds.` |

**Packages and repositories**

| Package | Repository | Key |
|---|---|---|
| `tailscale` | `https://pkgs.tailscale.com/stable/<ubuntu or debian>` with apt, `…/<fedora or rhel/N>` with dnf or yum | Fingerprint `2596A99EAAB33821893C0A79458CA832957F5868` (`TAILSCALE_KEY`). `signing_key` imports the downloaded key into a temporary keyring, checks the fingerprint and exports only that key. Files: `/usr/share/keyrings/tailscale-archive-keyring.gpg` and `/etc/apt/sources.list.d/tailscale.list`, or `/etc/pki/rpm-gpg/RPM-GPG-KEY-tailscale` and `/etc/yum.repos.d/tailscale.repo` |
| `nvidia-container-toolkit` | `https://nvidia.github.io/libnvidia-container/stable/deb/$(ARCH)` or `…/stable/rpm/$basearch` | Fingerprint `C95B321B61E88C1809C4F759DDCAE044F796ECB0` (`NVIDIA_KEY`). Files: `/usr/share/keyrings/nvidia-container-toolkit-keyring.gpg` and `/etc/apt/sources.list.d/nvidia-container-toolkit.list`, or `/etc/pki/rpm-gpg/RPM-GPG-KEY-nvidia-container-toolkit` and `/etc/yum.repos.d/nvidia-container-toolkit.repo`. The rpm repository has `repo_gpgcheck=1` and `gpgcheck=0` |
| `gnupg` or `gnupg2` | The system's | Installed only when `gpg` is missing |

**Downloads and how each is checked**

| Download | Check |
|---|---|
| k3s's installer | SHA-256 pinned in the script (`PYO_K3S_INSTALLER_SHA256`) |
| k3s | SHA-256 pinned in the script |
| The verifier | SHA-256 on the `pyo:verify-pin` lines, which `scripts/release-manifest.ts` writes in the published copy |
| The agent's manifest, the gateway's CRDs | None. They come from Pyo over HTTPS or a private address |
| Tailscale and the NVIDIA toolkit | The package manager, with the pinned key |

`connect.sh` never runs cosign.

**Written on the machine.** Everything `install.sh` writes for k3s, plus `/etc/pyo/auto-update`, `/etc/pyo/install-url`, `/usr/local/bin/pyo-verify` with the verifier's own units and config, the package repository files above, and the ufw rules.

**Update.** The same script without `--api` and `--token` (`refresh_command`). Pyo shows it under **Refresh this cluster**. On a Pyo without the self-update role it carries `--install-url` and `--auto-update` or `--no-auto-update` (`auto_update_flag`). The dashboard swaps the flag in the text when the checkbox changes (`dash/src/components/pyo/AgentInstall.tsx`).

**Uninstall (`uninstall`)**

| # | What |
|---|---|
| 0 | With `--keep-data`: sets the volumes of the namespaces it removes to `Retain` |
| 1 | Removes the verifier, `/etc/pyo/auto-update` and `/etc/pyo/install-url`. Deletes the agent, then its admission policy and binding |
| 2 | Deletes `databases.pyo.dev` and the project namespaces. With `--keep-data`, only the agent's `pyo-agent-write` bindings in them |
| 3 | Each system bundle: its webhooks, policies, role bindings, namespace, CRDs and cluster roles (label `pyo.dev/bundle`) |
| 4 | Pyo Gateway: its routes and Gateways, the GatewayClass `pyo`, the HelmChart `envoy-gateway`, the namespace `pyo-gateway`, and Envoy Gateway's CRDs unless another Envoy Gateway runs |
| 5 | Pyo's ClusterIssuers. cert-manager when Pyo installed it and nothing else uses it |
| 6 | Pyo's objects in `kube-system`, the agent's cluster roles, the namespace `pyo-system` |
| 7 | Released volumes of the removed namespaces |

It refuses on the cluster Pyo runs on unless `--with-pyo`, which only `install.sh --uninstall` passes. It asks `Type yes to remove it:` on `/dev/tty`. k3s itself always stays.

### 2.5 `crates/pyo-api/assets/join.sh`

**Flags.** `--server HOST`, `--token ID.SECRET`, `--name NAME`, `--k3s VERSION`, `--tailscale-key KEY` (also `TS_AUTHKEY`), `--builder`, `--registry HOST:PORT`, `--registry-token TOKEN`, `--version X`.

**Steps, in file order**

| # | Step | What it does |
|---|---|---|
| 1 | Release | `run_release join.sh` |
| 2 | Root | `become_root` |
| 3 | Checks | The four needed flags. `--k3s` matches `v<a>.<b>.<c>+k3s<n>`. Root, Linux, x86-64, `curl` |
| 4 | Tailscale | Always. Installs it, `tailscale up --authkey <key> --hostname <name> --timeout 120s`, waits for Tailnet Lock, reads the IPv4 |
| 5 | Names to addresses | `--server` and `--registry` through `tailnet_host` |
| 6 | Firewall | With ufw active: `allow in on tailscale0` (`k3s over Tailscale`), `80/tcp` and `443/tcp` (`Pyo ingress`) |
| 7 | GPU | `nvidia_gpu` |
| 8 | k3s download | `k3s_fetch` for the cluster's version. The pinned SHA-256 when it is the pinned version. For another version, the SHA-256 from that k3s release's `sha256sum-amd64.txt` on GitHub, which is not signed |
| 9 | Registries | `registries_merge --door`, or only the ghcr.io fallback |
| 10 | k3s config | The tailnet drop-in. `config.yaml` with `node-name`, the label `pyo/via=tailscale`, the GPU labels, and for `--builder` the label and taint `pyo/builder=true` |
| 11 | AppArmor | `apparmor_workaround` |
| 12 | Memory | `small_machine` with `K3S_UNIT=k3s-agent` |
| 13 | Join | `K3S_URL=https://<server>:6443` and `K3S_TOKEN` in the environment, `k3s_install agent` |

**What it needs from Pyo.** Nothing at run time. The join token is a k3s bootstrap token. Pyo makes its two halves and queues `Command::CreateJoinToken` with a lifetime of 3,600 s for the cluster's agent (`ops.rs` `join_parts`). The new server talks to the control plane on the tailnet, never to Pyo.

**Update.** None. `docs/registry-fallback.md` "Servers joined before 0.52.1" says nothing of Pyo's runs on a joined server after `join.sh`, and gives a hand-run snippet for that reason.

**Uninstall.** None of its own. `install.sh --uninstall` tells the admin to run `/usr/local/bin/k3s-agent-uninstall.sh` on each other server.

### 2.6 `deploy/sandbox.sh`

Read from `feat/sandbox-without-tailscale-daemon`. The sandbox stage starts from this version. On `dev` the script has no `--no-tailscale`.

**Flags and environment**

| Flag | Environment | Meaning |
|---|---|---|
| `--pyo-url URL` | | Pyo's address. HTTPS, or `http://` to a tailnet IPv4 address, or any `http://` with `--dev` |
| `--command-key KEYS` | | Up to 8 base64url keys, comma separated |
| `--server ID` | | The server's ID in Pyo |
| `--name NAME` | | Its name on the tailnet |
| `--code CODE` | | The one-time join code. Hex. 15 minutes (`sandbox/join.rs` `CODE_TTL`) |
| `--tailscale-key KEY` | `TS_AUTHKEY` | Joins the tailnet |
| `--no-tailscale` | | Joins with the code alone |
| `--version X` | `PYO_VERSION` | The release whose files it installs |
| `--dev-commit C` | | A development build's files instead |
| `--bundle X`, `--bundle-sha256 S` | `PYO_SANDBOX_BUNDLE`, `PYO_SANDBOX_BUNDLE_SHA256` | The files from a file or URL |
| `--gvisor-bundle X` | `PYO_SANDBOX_GVISOR_BUNDLE` | gVisor's files from a file or URL |
| `--dev` | `PYO_SANDBOX_DEV` | Skip the checksum |
| `--edge-domain D`, `--edge-cert F`, `--edge-key F` | `PYO_SANDBOX_EDGE_DOMAIN` | The edge proxy on 80 and 443 |
| `--uninstall` | | Remove it |
| `--pyo` | | Refused with "press Update" (`needs_update`) |
| | `PYO_RELEASES` | Where release files come from. Default GitHub's release downloads |

**Steps, in the order of `main`**

| # | Step | Function | What it does |
|---|---|---|---|
| 1 | Arguments | `parse_args` | Checks each value's form. A run without a code on a joined server is an update (`joined`: `/etc/pyo-sandbox/config.json` is there) |
| 2 | Root | `become_root` | As `install.sh`, with `TS_AUTHKEY` |
| 3 | Uninstall | `uninstall` | Only with `--uninstall` |
| 4 | Old servers | `outbound`, `needs_update` | A server that joined at Pyo's door before 0.52.0 is told to press **Update** |
| 5 | Machine | `check_system` | Linux, x86-64 or arm64, the tools `curl tar sha256sum systemctl mkfs.ext4 debugfs`. Refuses a machine with k3s |
| 6 | Files | `fetch_bundle`, `signed_sums` | A release: `release.json` and its bundle from the release, `cosign verify-blob` (the machine's cosign, else v3.1.4 pinned by SHA-256 for both processors), then `pyo-sandbox-linux-<arch>.tar.gz` against `release.json`'s `sandbox` sum. A development build: see below. Must hold `pyo-sandbox`, `pyo-envd`, `firecracker`, `jailer`, `vmlinux` |
| 7 | Tailnet | `join_tailnet`, `tailnet_self` | Not with `--no-tailscale`. Installs Tailscale, `tailscale up --authkey <key> --hostname <name>`, waits for Tailnet Lock. The machine must carry `tag:pyo`. Reads its host name and MagicDNS name |
| 8 | Certificate | `tailnet_cert` | `tailscale cert` into `/etc/pyo-sandbox/tailnet/cert.pem` and `key.pem` |
| 9 | User | `make_user` | The system user `pyo-sandbox`, no home, no shell |
| 10 | Install files | `install_files` | Each file beside its place, then renamed over it |
| 11 | gVisor refresh | `add_gvisor` | When `runsc` is installed already |
| 12 | Detection | `detect`, `detect_once` | `pyo-sandbox detect --config <a config with no keys>`. Without Firecracker and without `runsc`, it fetches gVisor (`sandboxGvisor` sum) and detects again. Stops when neither runs. The code is not used yet |
| 13 | Join | `join_outbound`, `join_file` | Only with a code. Writes `/etc/pyo-sandbox/join.json` (0600) with Pyo's URL, the server ID, the code, the command keys, the tailnet address and names or `"relay": true`, the jail user and the detection report. Runs `pyo-sandbox join --config … --join …`, which posts to `/api/sandbox-agent/v1/join` and writes the config. Removes the join file |
| 14 | Local settings | `write_local_config` | `/etc/pyo-sandbox/local.json`: pool `198.18.0.0/16`, DNS `1.1.1.1` and `8.8.8.8`, no blocked ranges, and the edge when asked. Kept on later runs unless `--edge-domain` is given |
| 15 | Unit | `write_unit` | `pyo-sandbox.service`: `ExecStart=/usr/local/bin/pyo-sandbox serve --config /etc/pyo-sandbox/config.json`, `Restart=always`, `KillMode=process`, `LimitNOFILE=1048576`, `TasksMax=infinity` |
| 16 | Certificate timer | `write_cert_units`, `remove_cert_units` | `pyo-sandbox-cert.service` and `.timer`, every 12 hours. Removed without Tailscale |
| 17 | Firewall | `firewall` | With ufw active: `allow in on tailscale0 to any port 7443 proto tcp` commented `Pyo sandbox daemon over Tailscale` (deleted without Tailscale), the old port 7070 rule deleted, and `80/tcp` and `443/tcp` commented `Pyo sandbox edge` when the edge is on |
| 18 | Start | `start_daemon`, `daemon_up` | `systemctl enable` and `restart`. Waits 60 s for `https://<name>:7443/v1/health`, or without Tailscale for `/var/lib/pyo-sandbox/reported` to hold the daemon's PID. On failure it prints the last 20 journal lines |

**A development build's files (`dev_release_json`, `dev_get`).** An anonymous token from `ghcr.io/token`, the OCI manifest `upsetdev/pyo-dev/release:<commit>`, the blobs named `release.json` and `release.json.sigstore.json`, `cosign verify-blob` with the exact identity `DEV_SIGNER`, a check that the file names this commit, then the tarball as the blob `sha256:<sum>`.

**Written on the machine**

| Path | What |
|---|---|
| `/usr/local/bin/pyo-sandbox` | The daemon |
| `/usr/local/lib/pyo-sandbox/` | `pyo-envd`, `firecracker`, `jailer`, `vmlinux`, and `runsc` with `gvisor-bin/` on a server without KVM |
| `/etc/pyo-sandbox/` | `config.json` and the daemon's key and state (written by the daemon), `local.json`, `tailnet/`, `edge/` |
| `/var/lib/pyo-sandbox/` | Sandboxes, templates, `reported` |
| `/etc/systemd/system/pyo-sandbox.service`, `pyo-sandbox-cert.service`, `pyo-sandbox-cert.timer` | |
| The user `pyo-sandbox` | |
| Tailscale's package and repository files | As in `connect.sh` |

**Update.** The same script with `--version` and no code. Sandboxes keep running, because the unit has `KillMode=process`.

**Uninstall (`uninstall`).** Stops the units. Kills `firecracker` processes whose working directory is under `/var/lib/pyo-sandbox`. Deletes gVisor's containers. Unmounts everything under the data directory. Deletes the network namespaces `pyosbx<n>`. Deletes the nftables table `inet pyo_sandbox` and the iptables rules commented `pyo-sandbox` in `FORWARD` and `DOCKER-USER`. Removes the units, the binary and the three directories. Deletes its ufw rules. Tailscale stays. The user `pyo-sandbox` is not removed.

### 2.7 `boot.sh`, a Hetzner server's first boot

`crates/pyo-api/src/cloud/boot.sh`, written into the user data by `cloud::user_data` with two one-time values in `/run/pyo-boot`: a Tailscale key and a code.

| # | What |
|---|---|
| 1 | Logs to `/var/log/pyo-join.log` |
| 2 | Installs Tailscale with `curl -fsSL https://tailscale.com/install.sh \| sh`. This is the one place a setup script runs an unpinned installer. `scripts_share_the_pinned_installers` forbids `tailscale.com/install.sh` in the other scripts and does not look at `boot.sh` |
| 3 | `tailscale up --auth-key=file:/run/pyo-boot/tailscale-key --hostname=<name>` |
| 4 | Trades the code at Pyo's tailnet door: `POST <door>/cloud/bootstrap?server=…&cluster=…&role=join\|connect\|sandbox`, for up to 15 minutes (`cloud/bootstrap.rs` `handle`, `CODE_TTL`) |
| 5 | Reads the answer as lines, `script=<url>` then `arg=<value>` each (`Material::render`) |
| 6 | Checks that the script's name fits the role, downloads it, and sources it with the arguments set in the same shell, so they are never on a command line or in a file |

For a sandbox server the answer gets a fresh join code as it is handed over (`bootstrap.rs` `answer`, `sandbox_code`).

### 2.8 How the commands are built

| Command | Built by | Carries |
|---|---|---|
| Connect a cluster | `ops.rs` `connect_command`, `join.rs` `connect_command_with`, `connect_args` | `--api`, `--token`, and by case `--tailscale-key`, `--registry` with `--registry-token`, `--local-registry`, `--install-url`, `--auto-update` or `--no-auto-update`, `--version` |
| This machine | `ops.rs` `Op::CreateCluster`, `install.rs` `this_machine` | `--api http://127.0.0.1:8000`, `--token` |
| Refresh this cluster | `join.rs` `refresh_command`, `install.rs` `command` | Nothing, or `--install-url` and the auto-update flag |
| Join a server | `ops.rs` `join_command`, `join_parts`, `join.rs` `command`, `args` | `--server`, `--token`, `--name`, `--k3s`, `--tailscale-key`, and by case `--builder`, `--registry` with `--registry-token`, `--version` |
| Put the first server on the tailnet | `join.rs` `tailnet_only_command`, `tailnet_move_command` | `--tailnet-only`, `--tailscale-key`, and `--tailnet` for a move |
| Add a sandbox server | `sandbox/outbound/mod.rs` `Joining::command` | `--pyo-url`, `--server`, `--name`, `--code`, `--tailscale-key`, `--command-key`, `--version` or `--dev-commit`, and `--edge-domain` |

Not confirmed: who puts `--no-tailscale` into a command. `Joining::command` writes `--tailscale-key` in every case, on `dev` and on `feat/sandbox-without-tailscale-daemon`. The design on `feat/sandbox-without-tailscale` ("Joining and adding") says the command gets `--no-tailscale` for a server without Tailscale. That API change was not found on the branches read. Stage 1 needs it.

### 2.9 What is already Rust

| Crate | What it has | Use for `pyo-server` |
|---|---|---|
| `pyo-sigstore` | `verify`, `verify_logged`, `RELEASE_SIGNER`, `release_signer_for(version)`. Offline. Fulcio's and Rekor's keys compiled in. Dependencies: `aws-lc-rs`, `x509-parser`, `sha2`, `base64`, `hex`, `serde_json`, `anyhow` | Checks `release.json` without cosign |
| `pyo-verify` | A library and a binary. `sys.rs`: the traits `Runner`, `Transport`, `Clock`, `Handover`, the struct `Env` with a root directory, `Problem { plain, detail }`, `write_atomic`. `fetch.rs`: size limits, redirects only to listed hosts, `api.pyo.dev`'s copies of `release.json`. `update.rs`: replaces its own binary from a signed release and keeps `.previous`. `install.rs`: its units. No async runtime, no HTTP client: it runs `curl` and `k3s kubectl` | The pattern for the whole tool, and code to reuse |
| `pyo-sandbox` | `pyo-sandbox join` (`outbound/join.rs`, the join file `JoinFile`), `pyo-sandbox detect` (`detect.rs`) | Called as programs, as `sandbox.sh` calls them |
| `pyo-proto` | `Release`, `sandbox::CapabilityReport`, `memory::SMALL_MIB`, `rbac` | Types. The upgrader's RBAC can come from one place |
| `pyo-agent` | `upgrade.rs`: the upgrader the Job runs. With the self-update role the agent brings its own roles and admission policy up to date (`install.rs` `self_update`) | Unchanged. `connect.sh` still brings what the agent cannot write itself: Envoy Gateway's CRDs, host settings, the first install of the roles |
| `pyo-cli` | `upgrade.rs`: `pyo upgrade` downloads `pyo-<os>-<arch>` and checks it against its `.sha256` from the same release. No signature check | Its build matrix (`.github/workflows/cli.yml`) is the model for the arm64 build |

### 2.10 Where the scripts are tested today

| Test | What it does |
|---|---|
| `scripts/install.test.sh` | 177 checks. Sources `install.sh`'s functions with `kubectl` and `curl` stubbed |
| `scripts/sandbox.test.sh` | 151 checks on `dev`, 177 on the branch. The same way |
| Tests in `crates/pyo-api/src/join.rs` | About 75 tests. Many cut a block out of `connect.sh` and run it in `bash` with stubs |
| CI job "install.sh on a fresh machine" (`ci.yml`) | Runs this branch's `install.sh` as a sudo user on a runner, then again as root, and checks that Pyo answers. It also checks that `connect.sh` and `join.sh` get root from a sudo user |
| CI job "Pyo's images when ghcr.io is down" | `scripts/registry-fallback-e2e.sh`, which sources `install.sh`'s functions on a real k3s |
| `scripts/update-traffic-e2e.sh` | Installs a release with its `install.sh` in multipass VMs and updates it. No workflow runs it |
| CI jobs "Sandbox end to end" and "Sandbox on gVisor" | `cargo test` of the daemon and the API on a runner with KVM. They do not run `sandbox.sh` |

Found no workflow step that runs `sandbox.sh` or `join.sh` on a machine from start to end.

## 3. Design

### 3.1 The crate

`crates/pyo-server`, one binary `pyo-server`. It is built like `pyo-verify` and `pyo-sandbox`: static, musl, for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`.

It follows `pyo-verify`'s rules, for the same reason: it runs as root on machines Pyo does not own.

- No async runtime.
- No HTTP client of its own. It runs `curl`, as the scripts and `pyo-verify` do. The machine's certificate store and proxy settings keep working as today.
- No Kubernetes client. It runs `k3s kubectl` and `k3s crictl`, with `-o json` and `serde_json` where the scripts use `jsonpath` and `sed`.
- Everything outside the process goes through traits, so tests need no root, network or k3s.

```text
crates/pyo-server/
  src/main.rs          the commands (clap, as pyo-cli and pyo-sandbox use it)
  src/ui.rs            the step checklist: the pyo:progress block in Rust
  src/sys.rs           Runner, Transport, Clock, the root directory, the log
  src/steps.rs         a step: its line, its check, its action
  src/release.rs       looking a release up, checking release.json, its sums
  src/host/            one module per shared step
    tailscale.rs       repos, signing_key, tailscale_install, up, Tailnet Lock, tailnet_host
    k3s.rs             k3s_fetch, k3s_install, the tailnet drop-in, small_machine
    registries.rs      registries_merge
    apparmor.rs        apparmor_workaround
    gpu.rs             nvidia_gpu
    firewall.rs        the ufw rules, by comment
    webports.rs        web_ports_busy
    kube.rs            k3s kubectl, as JSON
  src/cmd/
    sandbox.rs  join.rs  connect.rs  install.rs
    update.rs   status.rs  uninstall.rs  host.rs
  assets/              pyo-memory.sh, the units, the AppArmor profile
```

What moves into shared code:

| What | Where it goes | Why |
|---|---|---|
| The token's type, its encoding and decoding | `pyo-proto`, a new module `setup` behind a feature | The API writes tokens and `pyo-server` reads them. One type keeps them from drifting |
| `Runner`, `Transport`, `Problem`, `write_atomic`, `fetch.rs`, `update.rs` | Stay in `pyo-verify`. `pyo-server` depends on `pyo-verify`'s library | No code of the verifier moves, so the verifier needs no new review. See [open question 6](#12-open-questions) |
| The AppArmor profile | `crates/pyo-server/assets/`, once `connect.sh` and `join.sh` are wrappers | One copy |
| The upgrader's RBAC | `pyo-proto`, read by `pyo-agent` and `pyo-server` | Ends the `pyo:upgrader-rbac` copy |
| k3s's pin | `deploy/k3s.env`, compiled in with `include_str!` | Ends the `pyo:k3s-pin` copies |

Not measured: the binary's size. `pyo-verify` has the same heaviest dependency (`aws-lc-rs` through `pyo-sigstore`). Measure it in stage 1 and put the number in `RELEASING.md`.

### 3.2 Commands

```text
pyo-server sandbox [TOKEN] [--edge-domain D] [--edge-cert F] [--edge-key F]
                   [--bundle FILE|URL [--bundle-sha256 SUM]] [--gvisor-bundle FILE|URL] [--dev]
pyo-server join    [TOKEN]
pyo-server connect [TOKEN] [--auto-update | --no-auto-update]
pyo-server tailnet TOKEN
pyo-server install [--version X] [--yes]
pyo-server update  [--version X] [--yes]
pyo-server status  [--json]
pyo-server uninstall [--purge] [--keep-data] [--keep-k3s | --remove-k3s] [--dry-run] [--yes]
pyo-server reset-login [EMAIL]
pyo-server token show TOKEN
pyo-server version
```

Every command that takes a token also takes it three other ways, so it need not be an argument: the environment variable `PYO_SERVER_TOKEN`, `--token-file FILE`, or `-` to read one line from the terminal without showing it.

| Command | Replaces | With a token | Without a token |
|---|---|---|---|
| `sandbox` | `sandbox.sh` | Makes this machine a sandbox server | On a joined server: updates the daemon to this `pyo-server`'s release. Elsewhere: an error that says where to get the command |
| `join` | `join.sh` | Joins this machine to a cluster | An error. A joined server has nothing to refresh today. See [open question 8](#12-open-questions) |
| `connect` | `connect.sh` | Makes this machine a cluster's first server | On a connected server: the refresh under **Refresh this cluster** |
| `tailnet` | `connect.sh --tailnet-only [--tailnet S]` | Puts this server on the tailnet and moves k3s onto it. Exits 3 when k3s was put back | |
| `install` | `install.sh` | | Installs Pyo, or updates it |
| `update` | The script run again | | Brings `pyo-server` itself to the release Pyo runs, then runs this machine's own refresh. See 4.5 |
| `status` | Nothing | | What this machine is, its release, what runs, the last run |
| `uninstall` | `install.sh --uninstall`, `connect.sh --uninstall`, `sandbox.sh --uninstall` | | Finds what this machine is and removes that. The flags of the three scripts keep their meaning |
| `reset-login` | `pyo-reset-login` | | The same. `/usr/local/bin/pyo-reset-login` stays as a link to it |
| `token show` | Nothing | | Prints what a token carries, secrets masked |

`--auto-update` and `--no-auto-update` stay flags outside the token. `join.rs` `auto_update_flag` says why: what decides is the command the customer runs as root, never Pyo. A flag inside a token would be Pyo deciding.

The flags after `sandbox`'s token are this server's own settings. They are not Pyo's to send, except `--edge-domain`, which the token may also carry because `Joining::command` sends it today.

Hidden, for the wrappers and the timers only:

- The scripts' old flags (`--pyo-url`, `--code`, `--api`, `--token`, `--server`, `--k3s` and the rest). They fill the same structure a token fills. See 6.2.
- `pyo-server host tick`: what the two host timers run on the machine Pyo runs on. Stage 4.
- `pyo-server boot`: a Hetzner server's first boot. Stage 3.

### 3.3 What a run prints

The checklist of the `pyo:progress` block, with the same marks and the same rules:

- On a terminal the running step ticks on one line with its time: `→ Downloading k3s… 0:12`.
- It then stays as `✓ Downloaded k3s 0:12` (the time only from 5 seconds), `✗ Downloading k3s`, or `● Starting the dashboard` for a step that goes on by itself.
- Off a terminal (a pipe, a CI log, cloud-init): no colors, no line drawn over. Each step's line once, again with its time every 20 seconds, then how it ended.
- `NO_COLOR` turns colors off.

The texts are the scripts' texts. A changed text is a change to review, because the docs and the release notes quote them.

```text
$ curl -fsSL https://pyo.example/install/server.sh | bash -s -- sandbox pyos1_eyJ2Ijox…
✓ Downloaded pyo-server 0.53.0
✓ Downloaded the sandbox files 0:07
✓ Installed Tailscale 0:19
✓ Joined your tailnet
✓ Got an HTTPS certificate for sbx-1.tail1234.ts.net
● Firecracker on KVM. A test VM booted in 142 ms.
✓ Joined Pyo as sbx-1
✓ Started the sandbox daemon
✓ sbx-1 is a sandbox server now. It shows up in Pyo in a few seconds.
```

A failure is one `✗` line for the step, then one `Error:` line that says what is wrong and what to do next, then where the log is:

```text
✗ Getting an HTTPS certificate for sbx-1.tail1234.ts.net
Error: Couldn't get an HTTPS certificate for sbx-1.tail1234.ts.net. Turn on HTTPS certificates in your tailnet's DNS settings, then run the same command again.
The full log is /var/log/pyo-server.log.
```

Rules for errors:

- Each one is a `Problem`: a plain line for the person, and a detail for the log only (`pyo-verify`'s `sys.rs`).
- No exit code, HTTP status, Kubernetes message or Rust error text reaches the terminal alone.
- Every message ends with the next step: "run the same command again", "copy a fresh command from Pyo", or the setting to change.
- A token problem names the cause: cut off when pasted, for another command, expired, used.

Exit codes: 0 done, 1 failed, 2 wrong usage, 3 `tailnet` put k3s back (as `connect.sh` exits today).

`status` prints a few lines:

```text
$ sudo pyo-server status
● Sandbox server sbx-1, Pyo 0.53.0
● The sandbox daemon is running (Firecracker on KVM)
● On your tailnet as sbx-1.tail1234.ts.net
  Last run: sandbox, 2026-11-29 10:14 UTC, done
```

### 3.4 Steps, running them again, and resuming

A step has a line to show, a check that says whether it is already done, and an action. A command is a list of steps.

- A run does every step whose check says it is not done. There is no journal that skips steps. The machine's real state decides, as in the scripts today.
- "Run the same command again" stays the way to resume. It works because of the next two rules.
- Secrets that work once are used as late as possible. `sandbox.sh` already does this: the code is used only after the download, the tailnet and the detection.
- A secret that was used is not needed again. On the tailnet already: the Tailscale key is not used. The agent is installed and running: the connect token is not used.
- One case changes. Today a `sandbox.sh` run that fails after the join, run again with the same command, fails at the join because the code is burnt. `pyo-server sandbox` finds `/etc/pyo-sandbox/config.json` for the same server ID and goes on from the next step.
- Every command that changes the machine takes `/run/pyo-connect.lock`, the lock `connect.sh`, the host timers and `pyo-verify run` share. A second run waits and says so. `tailnet` does not take it, as `connect.sh --tailnet-only` does not today. Why it does not was not confirmed, so the port keeps it.
- Files are written beside their place and renamed over it (`write_atomic`), as the scripts do with `.new` files.
- A service restarts only when its file changed. `registries_merge` and `k3s_memory_refresh` already work this way, and the tests `existing_k3s_restarts_only_for_a_new_registry_login` and `existing_k3s_restarts_only_for_a_new_memory_reserve` pin it.

`pyo-server` keeps one small file, `/var/lib/pyo-server/state.json`: what this machine is, the release, Pyo's address, and the last run with the step it ended on. No secret is in it. `status` reads it. A run that follows a failed one prints `Going on after "Installing k3s".` from it.

### 3.5 What stays a system tool and what becomes Rust

| Step | Today | In `pyo-server` |
|---|---|---|
| Downloads and calls to Pyo | `curl` | `curl`, through `Transport`. Secrets go in a config on curl's standard input (`curl -K -`), never in its arguments |
| SHA-256 | `sha256sum` | Rust (`sha2`) |
| `release.json`'s signature | `cosign` | Rust (`pyo-sigstore`), for exactly the release's tag (`release_signer_for`) |
| Reading JSON | `sed`, `grep`, `awk` | `serde_json`. `release.json` no longer needs to be pretty-printed for `pyo-server`. Old `install.sh` copies still need it, so `release-manifest.ts` keeps its format |
| Unpacking the sandbox files | `tar` | Rust (`flate2`, `tar`, both in the workspace already) |
| `registries.yaml` | 65 lines of `awk` | Rust, the same line-based reader. A YAML library would drop the comments and reorder what is not Pyo's |
| k3s's install | k3s's own `install.sh`, checked by SHA-256 | The same installer, run with `sh` |
| k3s's memory helper | `/usr/local/lib/pyo-memory.sh` | The same file, from `assets/`. k3s's unit runs it at every boot, and a boot must not depend on `pyo-server` |
| Tailscale | `tailscale`, `systemctl` | The same. The key goes in a root-only file and `--auth-key=file:<path>`, as `boot.sh` does. `connect.sh`, `join.sh` and `sandbox.sh` pass it as an argument today |
| Packages | `apt-get`, `dnf`, `yum` | The same |
| Signing keys | `gpg` in a temporary keyring | The same |
| Firewall | `ufw` | The same |
| AppArmor | `apparmor_parser` | The same |
| GPU | `nvidia-smi`, `/sys` | `/sys` in Rust, `nvidia-smi` as a tool |
| Kubernetes | `k3s kubectl`, `k3s crictl` | The same |
| The sandbox join and detection | `pyo-sandbox join`, `pyo-sandbox detect` | The same programs |
| Sandbox uninstall | `pgrep`, `umount`, `ip`, `nft`, `iptables` | `/proc` in Rust, the rest as tools |
| Root | `sudo` re-exec | The bootstrap gets root. `pyo-server` itself only says "Run this as root (sudo)." |
| Units | Here-documents | Files in `assets/` |
| Progress | The `pyo:progress` block | `ui.rs` |

### 3.6 Logging

- `/var/log/pyo-server.log`, mode 0600, appended. Each run starts with the time, the command and the release.
- It holds each step's line and time, and the full output of every tool run, also when the step went well. The scripts throw that output away unless the step fails (`quietly`).
- No secret goes in. Values from a token are written as their name and length. Tools get secrets on standard input, in the environment or in a root-only file.
- On a terminal nothing from the log shows unless a step fails. Then its last lines show, as `quietly` does.
- `--verbose` shows each tool's output as it runs. That is for a developer, not for the docs.
- A Hetzner first boot writes the same log. `/var/log/pyo-join.log` stays for `boot.sh`'s own lines.

## 4. The bootstrap and the trust chain

### 4.1 Today's chain

| Flow | First thing trusted | Then |
|---|---|---|
| `install.sh` | The script, from pyo.dev over HTTPS. pyo.dev's build checks `release.json`'s signature and serves a script only when its SHA-256 is in it (`RELEASING.md`) | cosign, pinned by SHA-256. Then `release.json` by its signature. Then k3s by SHA-256 and the images by digest |
| `connect.sh`, `join.sh` | The script, from Pyo itself, pyo.dev, a GitHub release or a mirror | k3s and the verifier by SHA-256 pinned in the script. No signature is checked on the machine |
| `sandbox.sh` | The script, from the same places or from `raw.githubusercontent.com` at a commit | cosign, pinned by SHA-256. Then `release.json` by its signature. Then the files by SHA-256 |

In every flow the script is the root of trust. Whoever serves it runs code as root on the machine. A signature check inside the script protects the downloads the script makes. It does not protect against the script's own server, because that server could serve a script without the check.

### 4.2 The bootstrap script

`deploy/server.sh`. It downloads `pyo-server` for its release, checks it, puts it in `/usr/local/bin` and runs it with the arguments it got.

```sh
curl -fsSL https://pyo.dev/v/0.53.0/server.sh | bash -s -- sandbox <token>
```

| # | Step |
|---|---|
| 1 | Everything is in functions and only the last line runs anything, so a download that stops halfway does nothing. As `install.sh`, `sandbox.sh` and `cli.sh` |
| 2 | Root. Without it, it runs itself again through sudo the way `install.sh`'s `become_root` does, with the token in the environment |
| 3 | Linux, x86-64 or arm64, and the tools `curl`, `sha256sum`, `install`, `mktemp` |
| 4 | Which release: the one stamped on its `pyo:release-version` line, or `--version X`, or `--dev-commit C` |
| 5 | `pyo-server` is already in `/usr/local/bin` at that release: skip to step 9 |
| 6 | Downloads `pyo-server-linux-<arch>` from the release (`PYO_RELEASES` names a mirror, as in `sandbox.sh`). Four tries. A size limit |
| 7 | Checks it. See 4.3 |
| 8 | Writes it as `/usr/local/bin/.pyo-server.new`, then renames it. Not in `/tmp`, which may not run programs (`connect.sh` says the same of the verifier) |
| 9 | Runs `/usr/local/bin/pyo-server <arguments>`, with the token moved from the arguments to `PYO_SERVER_TOKEN` |

Its size: about 250 lines, not 150. `cli.sh` is 121 lines and has no sudo, no signature check and no development builds. The bootstrap needs all three.

The bootstrap does not read the token. It does not install Tailscale, k3s or anything but `pyo-server`.

### 4.3 How the bootstrap checks the binary

`scripts/release-manifest.ts` already writes two kinds of line into the scripts a release publishes: the release's version (`pyo:release-version`) and the verifier's sums (`pyo:verify-pin`). The bootstrap gets both kinds for `pyo-server`:

```sh
PYO_SERVER_SHA256_X86_64="" # pyo:server-pin x86_64
PYO_SERVER_SHA256_AARCH64="" # pyo:server-pin aarch64
```

`release.json` gets a new key, `server`, with the same two sums, as `verifier` has today.

Three ways to check were weighed:

| | What the bootstrap does | What it trusts | Cost |
|---|---|---|---|
| **A. Pins only** | Checks the binary against the SHA-256 stamped in the script. A copy without pins (Pyo's own at `<pyo>/install/server.sh`) first fetches the stamped copy of its release from pyo.dev | The script's server. For pyo.dev that includes its build, which checked `release.json`'s signature | One more request for Pyo's own copy, and pyo.dev must be up for it. Development builds still need another way |
| **B. cosign always** | Downloads cosign pinned by SHA-256, checks `release.json`'s signature, takes the sum from it. Today's way in `install.sh` and `sandbox.sh` | The script's server, then Sigstore | A cosign download on every first run. cosign's size was not measured |
| **C. Pins when stamped, cosign when not** | The release's published copy: the pin. Any copy without pins, and every development build: cosign, as B | The same as A for a stamped copy and the same as B for the others | The bootstrap carries both paths |

Recommended: **C**.

- A stamped pin and a signature check are equally strong once the script is trusted. Both come from the same script. So A's pin trusts no more than B's signature check does.
- C keeps today's check everywhere today's check exists. `install.sh` and `sandbox.sh` use cosign today, and Pyo's own copies have no pins.
- C never needs pyo.dev for a command that fetches its script from Pyo. That matters for a self-hosted Pyo on a tailnet.
- The public install line (`https://pyo.dev/install.sh`) is always stamped, so it stops downloading cosign.
- The cosign path is needed for development builds in any case, so C costs a few lines over A.

One thing gets stricter than today. The scripts accept `release.json` signed at any `v*` tag (`RELEASE_SIGNER` is a regexp). The bootstrap asks cosign for the exact identity of the wanted tag, as `pyo-sigstore`'s `release_signer_for` does, so a signed `release.json` of another release does not pass.

After the bootstrap, nothing on the machine uses cosign. `pyo-server` checks `release.json` itself with `pyo-sigstore`, and checks the sandbox files, the verifier and its own next version against it.

`pyo-server` also compares its own file's SHA-256 with `release.json`'s `server` sum on each run and warns when they differ. This catches a mixed-up binary. It is no defence against a bad one, which would not run the check.

### 4.4 A development build

A development build has `PYO_DEV_COMMIT` set at compile time (`docs/dev-images.md`). Its release is not published, so pyo.dev has nothing for it.

- `.github/workflows/dev-build.yml` builds `pyo-server` for both processors, and `dev-images.yml` adds them to the OCI artifact `ghcr.io/upsetdev/pyo-dev/release:<commit>`, beside the sandbox tarballs. The commit's `release.json` lists their sums under `server`.
- A development build's commands fetch the bootstrap from `raw.githubusercontent.com/upsetdev/pyo/<commit>/deploy/server.sh` and pass `--dev-commit <commit>`. This is `SandboxFiles::script_base` and `SandboxFiles::arg`, for every command instead of only the sandbox one.
- The bootstrap does what `sandbox.sh`'s `dev_release_json` does: an anonymous token from ghcr.io, the manifest, `release.json` and its bundle, cosign with the exact identity `DEV_SIGNER`, the commit check, then the binary as a blob by its sum.
- A local build (`scripts/pyo-up.sh`) takes the files CI published for the commit `pyo-up.sh` picks, as the sandbox files do today. Local changes to `pyo-server` are not in them. `--bin FILE --dev` on the bootstrap runs a binary built by hand, unchecked, as `sandbox.sh --bundle FILE --dev` does.

### 4.5 Updating the binary

`pyo-server update` does what `pyo-verify run` does in its steps 3 to 7 (`crates/pyo-verify/src/run.rs`), and reuses `fetch.rs` and `update.rs`:

1. Finds the wanted release: `--version X`, else what Pyo names at `GET /install/version`. `pyo-server` kept Pyo's address in `/var/lib/pyo-server/state.json`, or reads it where the scripts do (the agent's Secret, `/etc/pyo/install-url`, `/etc/pyo-sandbox/config.json`).
2. Never goes back to an older release.
3. Downloads that release's `release.json` and its bundle, from GitHub or `api.pyo.dev`'s copy, and checks the signature for exactly that tag with `pyo-sigstore`.
4. Downloads `pyo-server-linux-<arch>` and checks it against `release.json`'s `server` sum.
5. Writes it beside itself, asks it for its version, renames it over itself, keeps the old one as `pyo-server.previous`.
6. Starts the new binary in its place, which runs this machine's refresh: `sandbox`, `connect` or the host's, each without a token.

Who runs it:

| Machine | Who starts an update | Notes |
|---|---|---|
| The machine Pyo runs on | The `pyo-tailnet` timer, every minute, as today. After an update from the dashboard, `pyo-server host tick` sees that Pyo's release is newer than its own and runs `update` | Today the timer takes the new host scripts from Pyo on `127.0.0.1`. After this change it takes a binary from GitHub. See [risk 6](#10-risks) and [open question 4](#12-open-questions) |
| A cluster's first server, self-hosted | An admin, with the command under **Refresh this cluster**. It becomes the bootstrap line with `connect` and no token, which also works on a server that has no `pyo-server` yet. `sudo pyo-server update` does the same on one that has | The agent still brings its own roles up to date by itself, where it has the self-update role |
| A cluster's first server, hosted | The team, with the same command. Or the verifier by itself, which this design does not change | A hosted Pyo names a release and nothing more. `pyo-server` takes only a release the workflow signed and never an older one. It adds no timer on a team's server |
| A joined server | Nobody. As today | See [open question 8](#12-open-questions) |
| A sandbox server | An admin, with `sudo pyo-server update` | Not confirmed: whether `/install/version` answers at the address a sandbox server keeps (`pyoUrl`, which on a hosted Pyo is `PYO_AGENT_API_URL`). If not, `update` needs `--version`, or the dashboard shows it with the release filled in |

The verifier's soak (a release must be 24 hours old) and its hold switches stay the verifier's. `pyo-server update` is run by a person or, on Pyo's own machine, follows an update an admin started.

### 4.6 Supply-chain rules

| Rule | How it is kept |
|---|---|
| Pinned versions | k3s from `deploy/k3s.env`, compiled in. cosign's version and both SHA-256 in the bootstrap, as in `sandbox.sh`. Firecracker in `crates/pyo-sandbox/scripts/firecracker.env`, unchanged |
| Checksums from the official release | `release-manifest.ts` computes `server` from the very files the release uploads, as it does for `verifier`. The release workflow checks before signing that the sums are the files', and before publishing that the draft's assets match. Nothing is typed by hand |
| Signatures | `release.json` is signed by `release.yml` at the tag, keyless. `pyo-server`'s sums are inside it |
| No unpinned installer | Stage 3 removes `curl https://tailscale.com/install.sh \| sh` from `boot.sh`. The Rust `tailscale_install` with the pinned key replaces it |
| New dependencies | `pyo-server` adds no crate that is not in `Cargo.lock` already. `cargo-deny` and the lockfile CVE scan in `ci.yml` cover it |
| Releases two weeks old | Unchanged. No pin moves with this work |

## 5. The token

### 5.1 Two facts that shape it

1. **A machine needs the Tailscale key before it can reach a Pyo that is only on a tailnet.** This is why `scripts_url_before_tailnet` exists, and why a Hetzner server's user data holds two values, a Tailscale key and a code. A token that is only a secret to trade at Pyo cannot carry that key.
2. **`join.sh` never talks to Pyo.** A server of a team with its own tailnet may have no way to reach Pyo at all, and joining works today. A token that must be traded at Pyo would break that.

So the token cannot be only a one-time secret that Pyo exchanges for the details. It has to carry the details.

### 5.2 Format

```text
pyos1_<payload>.<check>
```

- The prefix names the command and the format's version: `pyos1_` sandbox, `pyoj1_` join, `pyoc1_` connect, `pyot1_` tailnet. A token given to the wrong command gets "This is a sandbox server's token. Run it with pyo-server sandbox."
- `<payload>` is JSON in base64url without padding. Field names are camelCase, as in `pyo-proto`.
- `<check>` is the first 8 hex digits of the payload's SHA-256. A token cut off when pasted is told apart from a wrong one.
- It is not encrypted and not signed. Anyone with the token can read it with `pyo-server token show`. It is as secret as the flags are today.
- An unknown field is ignored. A newer format gets a new number, and an older `pyo-server` says "This command is from a newer Pyo. Copy it again." The bootstrap always fetches the release the command names, so this only happens when a token is used with a binary run by hand.

### 5.3 What it carries

| Field | sandbox | join | connect | tailnet | Today's flag |
|---|---|---|---|---|---|
| `pyoUrl` | yes | | | | `--pyo-url` |
| `api` | | | yes | | `--api` |
| `installUrl` | | | hosted | | `--install-url` |
| `serverId` | yes | | | | `--server` (sandbox) |
| `name` | yes | yes | | | `--name` |
| `code` | yes | | | | `--code` |
| `connectToken` | | | yes | | `--token` (connect) |
| `server` | | yes | | | `--server` (join) |
| `k3sToken` | | yes | | | `--token` (join) |
| `k3sVersion` | | yes | | | `--k3s` |
| `builder` | | when so | | | `--builder` |
| `commandKeys` | yes | | | | `--command-key` |
| `tailscaleKey` | with Tailscale | when there is one | when there is one | yes | `--tailscale-key` |
| `relay` | without Tailscale | | | | `--no-tailscale` |
| `tailnet` | | | | for a move | `--tailnet` |
| `registry` (`host`, `token`) | | when there is one | when there is one | | `--registry`, `--registry-token` |
| `localRegistry` | | | when so | | `--local-registry` |
| `edgeDomain` | when set | | | | `--edge-domain` |
| `expiresAt` | yes | yes | yes | yes | None. The dashboard shows it today |

Not in the token:

- The release. The bootstrap's address names it, and for a development build the bootstrap's `--dev-commit`.
- `--auto-update` and `--no-auto-update`. See 3.2.

`expiresAt` only lets `pyo-server` say "This command expired at 10:29. Copy a new one from Pyo." before it changes anything. Pyo and k3s still decide.

### 5.4 Lifetime and single use

The token wraps the secrets Pyo makes today. Its lifetime and its single use are theirs.

| Token | The secret inside | Lifetime | Used up | Kept by Pyo |
|---|---|---|---|---|
| connect | The connect token (`install.rs` `new_connect_token`) | 1 hour | When the agent reports in (`agent_reported`). Before that, the same command works again after a failed try (`token_for_manifest`) | Its SHA-256 on the cluster's row |
| sandbox | The join code (`sandbox/join.rs` `new_code`, `keep`) | 15 minutes | On the first ask, whatever comes of it | Its SHA-256 in `pyo.sandbox_join_codes` |
| join | The k3s bootstrap token (`ops.rs` `join_parts`) | 1 hour | Not after one use. k3s takes it until it expires. Pyo refuses a second server of the same name | Nothing. The agent makes the token in the cluster |
| all | The Tailscale key (`tailscale::join_key`) | Tailscale's | Single use | Nothing after it is handed out, as far as the code read shows |

Pyo stores nothing new. There is no new table and no new endpoint.

Two parts of a token outlive it, as they outlive the flags today:

- `registry.token`, the cluster's pull login at Pyo's registry door. It is long-lived: `ops.rs` `registry_token` makes it on first use and gives the same one to every server after that.
- `commandKeys`, which are public keys.

### 5.5 Keeping it out of the shell history and the process list

| Where | Today | With `pyo-server` |
|---|---|---|
| The shell history | Every secret, each as its own flag | The token, when it is pasted as an argument |
| `bash`'s arguments | Every secret, for the whole run | The token, while the bootstrap runs. The bootstrap then puts it in `PYO_SERVER_TOKEN`, and `pyo-server`'s own arguments never hold it |
| Tools' arguments | The Tailscale key (`tailscale up --authkey <key>`), the connect token in a `curl` address | Nothing. The key goes in a root-only file, `curl` reads its address from standard input |
| The environment | `K3S_TOKEN`, `TS_AUTHKEY` | `PYO_SERVER_TOKEN`, readable only by root in `/proc/<pid>/environ`. `K3S_TOKEN` as today |
| Files | `/etc/pyo-sandbox/join.json` (0600), removed after the join | The same |
| The log | Nothing is logged | Names and lengths only |

A pasted one-line command cannot keep its token out of the shell history. What limits the harm is the same as today: the secrets inside work once or for an hour.

For anyone who wants none of it on a command line, the same command works without a token and asks for it:

```sh
curl -fsSL https://pyo.example/install/server.sh | bash -s -- sandbox -
Paste the command's token:
```

The dashboard keeps showing the one line with the token in it. See [open question 3](#12-open-questions).

### 5.6 Compared with keeping the flags

| | Flags, as today | One token that carries the details | One token traded at Pyo |
|---|---|---|---|
| The command | Up to 8 flags, each quoted for the shell | One value | One value, shorter |
| A cut-off paste | Fails late or oddly | Caught before anything runs | A wrong token |
| A new detail | A new flag in the script, the API and the tests | A new field. Old tools ignore it | A new field in Pyo's answer |
| Works before the machine is on the tailnet | Yes | Yes | No, unless the Tailscale key rides along |
| Works when the machine cannot reach Pyo (join) | Yes | Yes | No |
| New state in Pyo | None | None | A table, an endpoint, rate limits |
| Long-lived secrets in the pasted text | The registry login | The registry login | None |
| Can be read before it is run | Yes, it is plain text | Yes, with `token show` | No |
| Compatible with today's join codes and connect tokens | It is them | It wraps them | New secrets beside them |

Recommended: **one token that carries the details**, in every stage.

Later, the registry login can leave the connect token: a server that connects always reaches Pyo for the agent's manifest, so Pyo could hand the login over with it. That is a change to stage 3's API and not needed for the rest. It is [open question 2](#12-open-questions).

## 6. Compatibility and migration

### 6.1 Commands already shown

| Where the command is | What it fetches | What happens |
|---|---|---|
| Copied from this Pyo before it updated | `https://pyo.dev/v/<old version>/<script>`, which never changes, or `<pyo>/install/<script>`, which is now the new Pyo's | The first runs the old script. The second gets the wrapper, which takes the old flags (6.2). The secrets expired within the hour anyway |
| Shown by an older Pyo that has not updated | Its own `/install/<script>`, or `pyo.dev/v/<its version>/` | Unchanged. An older Pyo serves and names its own scripts |
| Shown by Pyo 0.4.2 or earlier | `https://pyo.dev/<script>` with `--version <its version>` | The latest script must still run that release's own script. The wrapper keeps the `pyo:release` block for this |
| In the docs and the README | `curl -fsSL https://pyo.dev/install.sh \| bash`, with `--version`, `--uninstall` and its flags | Keeps working for good. `install.sh` stays as a name. From stage 4 it is the bootstrap that runs `pyo-server install` |
| A mirror (`PYO_SCRIPTS_URL`) | The mirror's copy, with `--version` added by `pinned` | The bootstrap takes `--version` and fetches that release's `pyo-server` |

### 6.2 The wrappers

A wrapper is the bootstrap with a command filled in. `release-manifest.ts` writes `sandbox.sh`, `join.sh`, `connect.sh` and `install.sh` from `deploy/server.sh`, each with one more stamped line that names its command. It lists each one's SHA-256 under `scripts`, as today.

- `curl … /sandbox.sh | bash -s -- --pyo-url … --code …` downloads `pyo-server` and runs `pyo-server sandbox --pyo-url … --code …`.
- `pyo-server` takes the scripts' old flags for this. They are hidden from `--help` and fill the same structure a token fills, so there is one code path.
- `--uninstall` maps to `pyo-server uninstall`, and `--tailnet-only` to `pyo-server tailnet`.
- `run_release` stays in the wrapper: a `--version` older than the first release with `pyo-server` for that command runs that release's own script from pyo.dev.

Each command moves in two releases, so there is a way back:

| Release | The script | Pyo's commands |
|---|---|---|
| The stage's first | Unchanged, still published, its tests still run | Name the bootstrap and a token. A server-side setting, `PYO_SETUP_SCRIPTS=1` on the API, makes Pyo show the script's command again. Commands for the machine Pyo runs on, fetched from Pyo there, stay `connect.sh` until stage 4 |
| The next | Becomes a wrapper. Its bash tests are deleted | Name the bootstrap and a token. The setting is gone |

When the names go:

- `install.sh`: never. It is the public install line.
- `connect.sh`, `join.sh`, `sandbox.sh`: two minor releases after they became wrappers, new releases stop publishing them. `pyo.dev/v/<version>/` keeps each older release's own file. `https://pyo.dev/<script>`, the latest, then answers with a short script that says to copy the command from Pyo again. Not confirmed: whether pyo-web can serve that. It is in the other repository.

### 6.3 Servers the scripts set up

`pyo-server` writes the same paths with the same content, so it takes a server over by running on it.

| Server | How it is taken over | What it reads |
|---|---|---|
| A sandbox server | `pyo-server sandbox` without a token, or `pyo-server update`. Through the wrapper, the same line an admin runs today to update the daemon | `/etc/pyo-sandbox/config.json` for the server ID, Pyo's address and whether it works without Tailscale |
| A cluster's first server | `pyo-server connect` without a token: the command under **Refresh this cluster** | The Secret `pyo-agent`, `/etc/pyo/auto-update`, `/etc/pyo/install-url` |
| A joined server | Nothing to do. Nothing of Pyo's runs on it | |
| The machine Pyo runs on | By itself. See below | `/etc/pyo/bootstrap-key`, `/etc/pyo/k3s-installed`, the refresh files |

Taking over changes nothing that is already right. A test for each stage runs the script on a machine, then `pyo-server`, and expects no file to change and no service to restart, except the ones the script itself restarts on every run (`sandbox.sh` restarts the daemon each time).

**The machine Pyo runs on.** It already has a way to change its own host scripts: `tailnet-this-machine.sh` fetches `/install/host-units.sh` every minute and runs it when it changed. Stage 4 uses that once:

1. The new Pyo's `host-units.sh` fetches the bootstrap, which installs `pyo-server`.
2. It rewrites the two units to run `pyo-server host tick` and `pyo-server host connect`.
3. It removes `connect-this-machine.sh`, `tailnet-this-machine.sh` and `addresses.sh`, and points `/usr/local/bin/pyo-reset-login` at `pyo-server`.
4. From then on `pyo-server host tick` keeps `pyo-server` at Pyo's release (4.5) and does what the two scripts did.

A server set up with Pyo 0.4.1 or earlier and never by `install.sh` since has no such timer (`RELEASING.md`). It keeps showing "Update needed" with the command, as today. The command is then the bootstrap.

`scripts/pyo-up.sh` sources `addresses.sh` and shares `host_units` with `install.sh`. Stage 4 has to keep `pyo-up.sh` working: it keeps its own copy of the three functions, and the test that compared them goes. See [open question 7](#12-open-questions).

### 6.4 Hetzner first boot

- Stages 1 and 2 change nothing here. `boot.sh` still gets `script=` and `arg=` lines and sources the script. The script it names is the wrapper, which takes the old flags. The arguments reach `pyo-server` through the environment, not a command line, so `boot.sh`'s promise holds.
- Stage 3 replaces the body of `boot.sh`. The user data keeps its two files. `boot.sh` fetches the bootstrap from this release's published address and runs `pyo-server boot`, which installs Tailscale with the pinned key, joins with the key file, trades the code at Pyo's tailnet door, and gets one token back instead of the lines. `Material` becomes a token and a command name.
- Pyo's answer keeps the `script=` and `arg=` lines, so a server whose `boot.sh` is the old one still boots. It adds `command=`, `token=` and, for `connect` with the automatic updates flag, `autoUpdate=`. With `PYO_SETUP_SCRIPTS=1` Pyo writes the old `boot.sh` and leaves the new lines out.
- `boot.sh` is written into the user data by the Pyo that makes the server, and the code lasts 15 minutes. So the Pyo that wrote it is the Pyo that answers, and both sides change in one release.
- The test `user_data_holds_only_the_two_one_time_values_and_the_ssh_key` stays as it is.

### 6.5 The registry fallback

- `registries_merge` is ported with its tests (`registries_merge_keeps_what_was_there`, `the_docker_hub_fallback_is_for_pyos_images_only`, `existing_k3s_restarts_only_for_a_new_registry_login`) and the cases in `docs/registry-fallback.md`.
- `install`'s pre-pull (`pull_image`, `registry_check`) is ported with the messages it prints.
- `scripts/registry-fallback-e2e.sh` sources `install.sh`'s functions. Stage 4 turns it into a test of `pyo-server` on a real k3s, in the same CI job.

### 6.6 The release manifest and its checks

| File | Change |
|---|---|
| `release.json` | New key `server`: `{"linux-x86_64": "<sha256>", "linux-aarch64": "<sha256>"}`. `scripts` gains `server.sh`. `Release` in `pyo-proto` does not refuse unknown keys, and `verifier`, `scripts` and `sandboxGvisor` were added the same way |
| `scripts/release-manifest.ts` | A `--server <dir>` flag read like `--verifier`: each file must be a Linux program for its processor. It stamps the `pyo:server-pin` lines in `server.sh` and in each wrapper. It keeps writing `release.json` pretty-printed, because older `install.sh` copies read it with `sed` |
| `.github/workflows/release.yml` | A `server` job for arm64, as the `verifier` job. A `server` target in `deploy/images/pyo.Dockerfile` for x86-64, as `verify`. The checks the verifier has: it says the release's version, it is static, its sums are in `release.json` and in the bootstrap, the draft's assets match. Two more assets: `pyo-server-linux-x86_64` and `pyo-server-linux-aarch64` |
| `.github/workflows/dev-images.yml` | Builds both and adds them to the commit's artifact and its `release.json` |
| `crates/pyo-api/src/join.rs` | `serve_server` at `/install/server.sh`, with this Pyo's release written on the `pyo:release-version` line as it is served. Command builders that write a token |
| pyo-web | Serves `server.sh` at `/server.sh` and `/v/<version>/server.sh`. It already serves only what `release.json`'s `scripts` lists |

**The order for a hosted Pyo** is the one for the verifier: publish the release and wait until pyo.dev serves `https://pyo.dev/v/<version>/server.sh`, then deploy the hosted Pyo at that release. Its commands name that address.

### 6.7 What a user does at the release

Nothing, in every stage.

- A server that is set up keeps running. No stage restarts or rejoins anything by itself.
- A command copied before the update either runs the old script or the wrapper.
- Each release's notes say so in their first line.

## 7. The four contexts

| | Self-hosted | Hosted |
|---|---|---|
| **Team** | `connect`, `join`, `tailnet`, `sandbox`, `update`, `status`, `uninstall`. A team's owner or admin gets a connect or join token (`Op::CreateCluster` and `Op::JoinServer` need `Role::Admin`). A sandbox token needs the team's manage right (`sandbox::require` with `Need::Manage`). The bootstrap comes from Pyo itself when the machine can reach it, else from pyo.dev | The same commands. `connect` carries `installUrl`, and the command shows `--auto-update` or `--no-auto-update`, swapped by the dashboard's checkbox. The bootstrap comes from pyo.dev (`PYO_SCRIPTS_URL=https://pyo.dev`, `RELEASING.md`), always stamped. `pyo-server` adds no timer. The verifier is unchanged |
| **Installation-wide** | `install`, `reset-login` and the host timers, on the machine Pyo runs on. Whoever has root there. "This machine" needs no token typed: `pyo-server host connect` gets it from Pyo on `127.0.0.1` with the bootstrap key, as `connect-this-machine.sh` does. The installation's own sandbox servers (no team): only the installation's admin gets the token (`require_install_admin`) | None. `install` does not exist there for teams, and "This machine" is refused (`ops.rs`, "Connect one of your own servers. Pyo doesn't run on them here."). There are no installation-wide sandbox servers. A hosted Pyo's own control plane is not covered here. `docs/registry-fallback.md` says `install.sh` and `connect.sh` run on its servers |

What differs between self-hosted and hosted installs, in one place:

| | Self-hosted | Hosted |
|---|---|---|
| Who can make `pyo-server` do something later | An admin on the machine. On Pyo's own machine also the host timer | Only the team, on its server. A hosted Pyo names a release at `/install/version` and nothing else |
| Where the agent's roles come from after the first connect | The agent itself, with the self-update role | `pyo-server connect` or `update` run by the team, or the verifier |
| Tailscale for a sandbox server | The team's, or Pyo's own, or none | The team's, or none |
| The token's Tailscale key | From the cluster's own tailnet or Pyo's | From the team's holder cluster (`team_holder`) |

## 8. Stages

Each stage ships on its own. Estimates are working days for one person, and include the tests, the CI job, the release candidate on throwaway machines and the notes for pyo-docs. They rest on the line and test counts in section 2.

| Stage | Scope | Days |
|---|---|---|
| 1. Sandbox | The crate, the bootstrap, the pipeline, the token, `sandbox`, `status`, `update`, `uninstall` for a sandbox server | 9 to 11 |
| 2. Join | The Tailscale and k3s modules for a cluster, `join` | 4 to 5 |
| 3. Connect | `connect`, `tailnet`, `uninstall` for a cluster, the verifier's setup, Hetzner first boot | 7 to 9 |
| 4. Install | `install`, the host timers, `reset-login`, `uninstall` for Pyo's machine | 9 to 12 |
| 5. Clean up | The last wrappers, the copied blocks left in the development scripts | 1 to 2 |
| | **Total** | **30 to 39** |

The starting estimate was 15 to 25 days in all and 3 to 5 for the sandbox stage. See [Changes from the starting proposal](#changes-from-the-starting-proposal) for the difference.

A check after stage 2: compare the days spent with the estimate before starting stage 3. Stages 1 and 2 build every shared module, so they show the real speed.

### Stage 1: sandbox

Starts once `--no-tailscale` is merged, script and API.

| | |
|---|---|
| **Scope** | `crates/pyo-server` with `ui`, `sys`, `steps`, `release`, the log and the state file. `host/tailscale.rs` (repos, keys, install, up, Tailnet Lock, names) and `host/firewall.rs`. `cmd/sandbox.rs`: every row of 2.6. `status`, `update`, `uninstall` for a sandbox server. `deploy/server.sh`. The token in `pyo-proto` and `Joining::command`'s token form. `/install/server.sh`. The release and dev-images pipelines, `release-manifest.ts`, the pyo-web change. The setting that brings the script's command back |
| **Tests** | The 177 checks of `scripts/sandbox.test.sh` as Rust tests on a fake machine. A test that a token and the old flags give the same run. The bootstrap's own tests in bash, stubbed, as `sandbox.test.sh` does. A CI job on a runner with KVM: a sandbox server without Tailscale, from the bootstrap to a sandbox that runs. Throwaway machines: with Tailscale, on arm64, on a server without KVM, a script-made server taken over |
| **Estimate** | The crate's base, 2 days. The bootstrap and its tests, 1. The pipelines, `release.json` and pyo-web, 1.5. The token, the API and the dashboard, 1. The port of about 960 lines, which is the script without its `progress` and `release` blocks, with its tests, 3 to 4. The CI job, the machines and the release candidate, 1.5 to 2 |
| **Rests on** | `sandbox.sh` is 1,137 lines, of which about 175 are the `progress` and `release` blocks. It calls the daemon for the join and the detection already. The pipeline work is done once, here, for every later stage |
| **Removes** | In its second release: `sandbox.sh`'s body (it becomes a wrapper), `scripts/sandbox.test.sh`, `sandbox.sh` from four equality checks in `scripts_share_the_pinned_installers`, and cosign from every sandbox server's setup when the bootstrap is stamped |

### Stage 2: join

| | |
|---|---|
| **Scope** | `host/k3s.rs` (`k3s_fetch`, `k3s_install`, the tailnet drop-in, `small_machine` with the helper as an asset), `host/registries.rs`, `host/apparmor.rs`, `host/gpu.rs`. `cmd/join.rs`: every row of 2.5. `join.rs` `command`'s token form |
| **Tests** | The tests in `join.rs` for the memory helper, the tailnet drop-in, the registries and the memory refresh, moved to `pyo-server` and run against Rust. A CI job: a k3s server on the runner and a second node joined in a container or VM, without a tailnet when that is possible. Not confirmed that it is: `join.sh` always joins a tailnet. Throwaway machines: a join with Tailscale, a builder, a server with an NVIDIA GPU when one is at hand |
| **Estimate** | k3s and the memory settings, 1.5. Registries, 1. AppArmor, GPU and the join itself, 1. Tests and machines, 1 to 1.5 |
| **Rests on** | `join.sh` has about 285 lines outside its marked blocks, and about 145 of those are the AppArmor profile and `nvidia_gpu`. Of the marked blocks, Tailscale's exist after stage 1. The modules built here are the ones stages 3 and 4 use |
| **Removes** | In its second release: `join.sh`'s body, and the second copy of `nvidia_gpu` |

### Stage 3: connect

| | |
|---|---|
| **Scope** | `cmd/connect.rs`: every row of 2.4, with the lock, the refresh, the install address, the web ports, the foreign operators, the gateway's CRDs, the local registry and the agent's apply. `tailnet` with its roll-back. `uninstall` for a cluster, with `KUBECONFIG`. The verifier's setup and removal, with its sum taken from the signed `release.json` instead of the `pyo:verify-pin` lines. `pyo-server boot` and the new `boot.sh`. Token forms of `connect_command`, `refresh_command`, `tailnet_only_command`, `tailnet_move_command` |
| **Tests** | The connect tests in `join.rs`, which are most of its 75, against Rust. A CI job: `connect` against a Pyo on the runner, then `connect` again as a refresh, then `uninstall`. Throwaway machines: with Tailscale, on a hosted staging Pyo with `--auto-update`, a machine with nginx on 80 and 443, a k3s with its own cert-manager, the tailnet move, a Hetzner server of each role |
| **Estimate** | The connect itself, 2.5 to 3. The uninstall, 1.5. The verifier's setup and the lock with `pyo-verify`, 1. Hetzner, 1. Tests and machines, 1.5 to 2 |
| **Rests on** | `connect.sh` is the script with the most cases and the most tests. Its uninstall is about 300 lines of `kubectl`. It runs on hosted teams' servers, so the release candidate has to cover the verifier |
| **Removes** | In its second release: `connect.sh`'s body, the eight connect-only blocks and their bash tests, the unpinned Tailscale installer in `boot.sh`, the `Material` lines, the `pyo:verify-pin` lines, and with them the rule that a script without pins installs no verifier |

### Stage 4: install

| | |
|---|---|
| **Scope** | `cmd/install.rs`: every row of 2.3, with the release lookup and its fallbacks, the update rules and the prompt, the ports, the pre-pull, the upgrader's Job, the first sign-in, the count. `cmd/host.rs`: what `connect-this-machine.sh`, `tailnet-this-machine.sh` and `addresses.sh` do. `reset-login`. `uninstall` for Pyo's machine with `k3s_foreign`. The take-over through `host-units.sh` (6.3). `install.sh` as the bootstrap |
| **Tests** | The 177 checks of `scripts/install.test.sh` and the host-script tests in `join.rs` (`pyo_s_own_server_refreshes_once_when_pyo_asks` and its neighbours) against Rust. The CI job "install.sh on a fresh machine" with the bootstrap, then an uninstall that leaves nothing from section 2.3's list. `scripts/registry-fallback-e2e.sh` against `pyo-server`. Throwaway machines: a fresh install, an update from the previous release by `install.sh` and from the dashboard, a machine with its own k3s, each uninstall case |
| **Estimate** | The install and the upgrader, 2.5 to 3. The host timers and addresses, 2 to 2.5. The uninstall, 1.5 to 2. The take-over from the scripts and `pyo-up.sh`, 1 to 1.5. Tests, the two e2e scripts and machines, 2 to 3 |
| **Rests on** | `install.sh` has about 1,800 lines of its own once the shared blocks and the AppArmor profile are counted out. It is the public install line and the update path of every self-hosted Pyo, and its mistakes show on the machine that runs Pyo itself. `scripts/update-traffic-e2e.sh` and `scripts/registry-fallback-e2e.sh` source its functions and need changing |
| **Removes** | In its second release: `install.sh`'s body, `scripts/install.test.sh`, `HOST_UNITS` and `/install/host-units.sh`'s content, the `pyo:upgrader-rbac` copy, the three host scripts on the machine, and `scripts_share_the_pinned_installers` except for the development scripts |

### Stage 5: clean up

The names `connect.sh`, `join.sh` and `sandbox.sh` stop being published, two minor releases after each became a wrapper. The development scripts' copied blocks are settled ([open question 7](#12-open-questions)). `RELEASING.md` loses the sections about the scripts' copies.

## 9. Test plan

### 9.1 Unit tests

- The pattern is `pyo-verify`'s: a temporary directory as the machine's root, a `Runner` that records each tool call and answers from a table, a `Transport` with canned answers, a fixed clock.
- Each step has a test for "already done" (nothing runs), "not done" (the exact tool calls and files), and each failure (the plain line and the next step in it).
- Each command has a test that runs it twice and expects the second run to change nothing.
- Each command has a test that fails each step in turn, runs again, and expects the same end state as one clean run.
- Files Pyo writes are compared byte for byte with files kept in the repository: the units, the drop-ins, `registries.yaml` for each case in `docs/registry-fallback.md`, `local.json`, the join file.
- The token: encoding in `pyo-api` and decoding in `pyo-server` use one type, with tests for a cut-off token, a wrong prefix, an unknown field and a newer format.
- No secret in the log: a test runs each command with known secrets and searches the log and every recorded argument list for them.
- Output: the terminal and the non-terminal form of the checklist, with the lines `scripts/install.test.sh` already expects (`→ Checking the HTTPS address… 1:20`).

### 9.2 What replaces the bash tests

| Today | After |
|---|---|
| `scripts/sandbox.test.sh`, 177 checks | Rust tests in `crates/pyo-server`, one per check. The file is deleted in stage 1's second release |
| `scripts/install.test.sh`, 177 checks | The same, in stage 4 |
| About 75 tests in `join.rs` that run bash | Tests of the command builders stay in `pyo-api`. Tests of what a script does move to `pyo-server` |
| `scripts_share_the_pinned_installers` | Shrinks with each stage. What is left covers only the development scripts |
| The checks that every setting outside a function is in `SETTINGS` | Gone with `become_root`. The bootstrap has its own |

During a stage's first release both exist. A parity test runs the bash function and the Rust function on the same input and compares what they write, for `registries_merge`, the memory helper, the tailnet drop-in and the units. It is deleted with the script.

The bootstrap stays bash, so it keeps a small stubbed test file in the style of `sandbox.test.sh`: the pin path, the cosign path, the development path, a wrong checksum, a download that stops, sudo.

### 9.3 CI jobs on fresh machines

GitHub's x86-64 runners have KVM, and the job "Sandbox end to end" already opens `/dev/kvm`. Its arm runners have none (`ci.yml` says so).

| Job | Stage | What it runs |
|---|---|---|
| A sandbox server from the bootstrap | 1 | Builds `pyo-server` and the sandbox files, starts a Pyo with Postgres on the runner, makes a server without Tailscale, runs the bootstrap with `--bin` and the token, starts a sandbox, runs `update`, then `uninstall` and checks nothing of 2.6's list is left |
| A joined server | 2 | k3s on the runner and a second node. Depends on a join without a tailnet, which is not confirmed to be possible |
| A cluster connected and refreshed | 3 | `connect` against a Pyo on the runner, `connect` again, `uninstall` |
| "install.sh on a fresh machine" | 4 | As today, through the bootstrap, as a sudo user and then as root. Then `uninstall --yes` and a check that nothing of 2.3's list is left |
| "Pyo's images when ghcr.io is down" | 4 | `registry-fallback-e2e.sh` against `pyo-server` |
| The binaries | 1 | Both are built, each is static, and each says its version, as the release workflow checks the verifier |

No CI job can join a real tailnet. Everything with Tailscale is tested on throwaway machines.

### 9.4 On throwaway machines before a release

Made for the test, with made-up names, and deleted afterwards. Each stage cuts a release candidate first.

| Case | Stage |
|---|---|
| A sandbox server with Tailscale, x86-64 with KVM | 1 |
| A sandbox server without Tailscale | 1 |
| A sandbox server on arm64 | 1 |
| A sandbox server without KVM (gVisor) | 1 |
| A sandbox server with Tailnet Lock on | 1 |
| A sandbox server made by the previous release's `sandbox.sh`, taken over, its sandboxes still running | 1 |
| The old command through the wrapper | 1, and each later stage for its script |
| A development build's command (`--dev-commit`) | 1 |
| A join with Tailscale, and a build-only server | 2 |
| A join on Debian, Ubuntu and one RHEL-compatible system | 2 |
| A connect with Tailscale, and one over a public address | 3 |
| The hosted flow on staging: `--install-url`, `--auto-update`, then the verifier's next run | 3 |
| A connect on a machine with nginx on 80 and 443 | 3 |
| The tailnet move of a single-server cluster | 3 |
| A Hetzner server of each role | 3 |
| A cluster's uninstall, with and without `--keep-data` | 3 |
| A fresh install | 4 |
| An update from the previous release, by the install line and from the dashboard, with the host taking `pyo-server` over by itself | 4 |
| An install on a machine with its own k3s | 4 |
| An uninstall: k3s is Pyo's, k3s stays, `--purge`, foreign things in k3s | 4 |
| A machine with 2 GB of memory (zram, `GOMEMLIMIT`) | 2 and 4 |

## 10. Risks

Biggest first.

1. **A case the scripts handle and the port misses.** The scripts hold years of small fixes: old `curl` without `--retry-all-errors`, a `/tmp` that cannot run programs, Tailnet Lock, a `registries.yaml` in another layout, Kubernetes older than 1.30, a cloud that maps a public IP. Each is a line in a script and easy to lose. What limits it: section 2 as the checklist, a Rust test for every bash check, the parity tests, and the two-release move with a setting that brings the script back.
2. **The machine Pyo runs on stops keeping itself current.** Stage 4 replaces the host timers through the timers themselves. A mistake there leaves a self-hosted Pyo with a timer that fails every minute and no way in but a shell. What limits it: `host-units.sh` rewrites the units only after `pyo-server` is installed and answered `version`, and the update case is tested from the previous release before the tag.
3. **The estimate is about double the starting one.** If the owner's budget is 15 to 25 days, that covers stages 1 to 3 at most. Stage 4 has the least to gain for a user, because nobody pastes a token for it, and the most to lose.
4. **Two implementations for one release each.** A fix made in a script during its stage's first release must also be made in Rust. What limits it: the scripts are frozen for anything but a security fix once their stage starts.
5. **A new program that runs as root, downloaded by a pipe to bash.** It is the same trust as the scripts, but it is new code in the release workflow. A wrong sum in the bootstrap stops every setup of that release. What limits it: the checks the verifier already has in `release.yml`, copied, and a release candidate run on a throwaway machine before the tag.
6. **The host's refresh needs GitHub.** Today the machine Pyo runs on gets its new host scripts from Pyo on `127.0.0.1`. With `pyo-server` it downloads a binary from the release. With GitHub down, the cluster shows "Updating" and then "Update needed" until the download works. The hourly retry stays.
7. **The token in the shell history.** One value now holds everything, the registry login included. It is no worse than the flags, and it reads as worse because it is one opaque value.
8. **pyo-web and the order of deploys.** A Pyo that names `https://pyo.dev/v/<version>/server.sh` before pyo.dev serves it hands out a command that fails. The rule in `RELEASING.md` for the verifier covers it, and it is one more thing to wait for.
9. **A step without a way to test it in CI.** Nothing in CI joins a tailnet, has a GPU, or runs on arm64 with KVM. These stay tests by hand.
10. **The development scripts drift.** `setup-host.sh`, `join-node.sh` and `pyo-up.sh` keep copies of blocks whose other copies are gone. A change to k3s's settings then has to be made in Rust and in bash.
11. **Old flags kept too long.** The hidden flags are a second way into every command. They go with the wrappers, in stage 5.

## 11. Docs and release notes

### In this repository

| File | Change |
|---|---|
| `README.md` | The install and uninstall lines stay. One sentence on `pyo-server`, and that `pyo` is the tool for a laptop |
| `RELEASING.md` | The new assets, `release.json`'s `server`, the `pyo:server-pin` lines, the order for a hosted Pyo, "Install scripts on pyo.dev" with `server.sh`, "Bump k3s" without the copied pin blocks, "The server Pyo runs on" with the timers' new command |
| `CONTRIBUTING.md` | The crate in the layout table, and what the host has after `pyo-up.sh` |
| `SECURITY.md` | Its scope names the install scripts. Add `pyo-server` and the bootstrap |
| `docs/dev-images.md` | The two binaries in the commit's artifact, and the bootstrap's address for a development build |
| `docs/registry-fallback.md` | Where `registries_merge` and the pre-pull live. "Servers joined before 0.52.1" stays as it is |
| This file | Its status line, and "What building it settled" after each stage, as the other design docs keep |

### In pyo-docs (not edited here)

| Page | Topic to change |
|---|---|
| `content/(core)/install.mdx` | What the install line does, what it downloads and checks, its flags |
| `content/(core)/updating-pyo.mdx` | Updating by the install line, the host's own refresh, **Refresh this cluster** as `pyo-server update` |
| `content/(core)/uninstall.mdx` | `pyo-server uninstall` and its flags for each kind of machine |
| `content/(core)/clusters.mdx` | The connect and join commands, the token, what a server gets |
| `content/(core)/sandbox.mdx` | The sandbox server's command, updating its daemon, taking it off a machine |
| `content/(core)/securing-pyo.mdx` | The trust chain: the bootstrap, the signed release, what is pinned. The token and the shell history |
| `content/(core)/system-reference.mdx` | The files, units and timers on each kind of machine, and the log |
| `content/(core)/getting-back-in.mdx`, `admin-sign-in.mdx`, `two-factor.mdx` | `pyo-reset-login`, which stays as a name |
| The hosted-install pages | The connect command on a hosted Pyo, automatic updates, what it can and cannot do on a team's server |
| The page on moving to self-hosted | The commands it quotes |
| `content/cli/index.mdx`, `content/cli/ci.mdx` | One line: `pyo` is for a laptop and CI, `pyo-server` is for a server |
| `content/mcp/tools.mdx` | Tool texts that quote a command |
| A new page | `pyo-server`: its commands, its output, its log, its exit codes |

Every stage changes its pages in the same piece of work.

### Release notes

Each stage's first release, at the top: "You don't need to do anything. Servers that are set up keep running." Then, under 🚀 Features, one bullet for the command that moved, with what a user sees: one value in the command, the same steps, a log at `/var/log/pyo-server.log`.

Each stage's second release: one bullet under 🐞 or 📝 that the script is now a short script that runs `pyo-server`, and that old commands keep working.

`deploy/release-notices.json` needs no entry. Nothing here needs an admin to act before an update.

## 12. Open questions

Each has a recommended answer.

1. **How does the bootstrap check the binary? A: the pin stamped in the script only. B: cosign every time. C: the pin when the script is stamped, cosign when it is not.**
   Recommended: C. It keeps today's signature check wherever a script has no pins, never needs pyo.dev for a script Pyo serves, and stops the cosign download for the public install line. Section 4.3.

2. **Does the token carry the details, or is it traded at Pyo? A: it carries them, in every stage. B: A now, and in stage 3 the connect token stops carrying the registry login, which Pyo hands over with the agent's manifest. C: traded at Pyo wherever Pyo is reachable.**
   Recommended: B. A is the only form that works before the tailnet and for a join that cannot reach Pyo. B removes the one long-lived secret from a pasted command for little work. C needs a table, an endpoint and rate limits, and still cannot cover join. Section 5.

3. **Does the dashboard show the token in the line? Yes: one line to paste, as today. No: the line ends in `-` and the token is pasted at a prompt.**
   Recommended: yes. One line is what the owner asked for and what cloud-init needs. The prompt exists for anyone who wants it, and the docs say so.

4. **Should Pyo's own image carry the two `pyo-server` binaries, so the machine Pyo runs on updates its `pyo-server` without GitHub? Yes or no.**
   Recommended: no, for stage 4's first release. It makes the image's build wait for the arm64 job and makes the image larger by a size not yet measured. The hourly retry covers a GitHub outage. Look again if such an outage ever leaves a host stuck.

5. **Is stage 4 (`install`) built at all? Yes: after a check at the end of stage 2. No: stop after stage 3 and keep `install.sh` in bash.**
   Recommended: yes, after the check. Stopping at stage 3 leaves `install.sh` with seven copied blocks whose other copies are gone, and two places to change for every k3s setting. But it is the riskiest stage and the one a user gains least from, so the decision should be made with stage 1 and 2's real numbers.

6. **Does `pyo-server` depend on `pyo-verify`'s library, or is the shared code moved out? A: depend on it. B: a new crate that both use.**
   Recommended: A. No line of the verifier moves, so its review stands. B is a tidy-up for stage 5 if the dependency reads oddly by then. Merging the two programs is not proposed: the verifier's case rests on being small.

7. **What happens to the development scripts' copied blocks? A: they stay bash, tested against each other. B: `setup-host.sh` and `join-node.sh` call a `pyo-server` built from the checkout.**
   Recommended: A through stage 4, B in stage 5. B makes a first build of the workspace a step before the host is set up, which changes `CONTRIBUTING.md`'s first steps. That is easier to judge once the modules exist.

8. **Should a joined server get a refresh? Yes: `pyo-server join` without a token brings its `registries.yaml`, memory settings and AppArmor profile up to date. No: as today.**
   Recommended: yes, in stage 2, run by hand only. It costs little, because the steps exist, and it replaces the snippet in `docs/registry-fallback.md` "Servers joined before 0.52.1". Pyo still shows no command for it until someone asks.

9. **Does stage 1 wait for `--no-tailscale`? Yes: start from that branch once it is merged. No: start from `dev` and add it.**
   Recommended: yes. The owner said the sandbox stage starts from that version, and stage 1's CI job depends on a server without Tailscale.

10. **Does `sandbox` run again with the same token after a failure past the join? Yes: it finds the server joined and goes on. No: as today, where it fails at the burnt code.**
    Recommended: yes. It is the one place where "run the same command again" does not hold today.

## Changes from the starting proposal

| Proposed | In this design | Why |
|---|---|---|
| Commands `install`, `connect`, `join`, `sandbox`, `status`, `update`, `uninstall` | The same, plus `tailnet`, `reset-login`, `token show`, and the hidden `host` and `boot` | `connect.sh --tailnet-only` is a flow of its own with its own command in the dashboard (`tailnet_only_command`, `tailnet_move_command`) and its own exit code. `pyo-reset-login` and the host timers are part of `install.sh` (`host_units`) and need a home |
| A bootstrap of about 150 lines, like `cli.sh` | About 250 lines | `cli.sh` has no sudo, no signature check and no development builds. The bootstrap needs `become_root`, the pin and the cosign path, and `dev_release_json`'s way to a commit's files |
| The bootstrap checks the binary against the signed release | The pin stamped in the script when there is one, cosign when there is none | A stamped pin is as strong as a signature check made by the same script, and `release-manifest.ts` already stamps the verifier's pins this way. Pyo's own copies and development builds have no pins, so they keep cosign |
| One one-time token instead of many flags | One token that carries the details. Its single use is that of the secrets inside it | A machine needs the Tailscale key before it can reach a Pyo on a tailnet, and `join.sh` never talks to Pyo. A token traded at Pyo cannot cover either. Pyo stores nothing new |
| Everything in the token | `--auto-update` and `--no-auto-update` stay visible flags | `auto_update_flag` in `join.rs`: the command the customer runs decides, never Pyo |
| The four `.sh` files stay as thin wrappers for at least one release | Each script stays whole for its stage's first release, with a setting to go back, then becomes a wrapper. `install.sh` stays for good. The other three go two minor releases later | A wrapper leaves no way back if the port has a fault. `install.sh` is the public install line in the README and the docs |
| It reuses `pyo-sandbox join` | It runs `pyo-sandbox join` and `pyo-sandbox detect` as programs | `pyo-sandbox` is built on tokio and hyper. `pyo-server` has no async runtime, as `pyo-verify` |
| Built like `pyo-sandbox` | Built like `pyo-verify`: no HTTP client, no Kubernetes client, tools behind traits | It runs as root on other people's machines, and `pyo-verify` already has the pattern and its tests |
| `update` on every machine | `update` by hand everywhere, and by itself only on the machine Pyo runs on | `RELEASING.md` says a Pyo without the self-update role must have no switch that makes something run on a team's server. The verifier is the one thing that acts by itself there |
| 15 to 25 days in all, 3 to 5 for the sandbox stage | 30 to 39 in all, 9 to 11 for the sandbox stage | The sandbox stage also builds the crate's base, the bootstrap, the release and dev-images pipelines, the token and the first CI job. The port of the script alone is 3 to 4 days of it. `connect.sh` and `install.sh` each have an uninstall of about 300 lines, and about 430 bash checks become Rust tests |
| Not in the proposal | Stage 3 replaces `boot.sh`'s unpinned Tailscale installer | Found while reading. It is the one place a setup script pipes an installer into a shell without a pin |
| Not in the proposal | A log at `/var/log/pyo-server.log` and a `status` that reads the last run | The scripts throw away the output of every step that went well, so a failure seen later has no record |
