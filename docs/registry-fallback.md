# Pulling images when ghcr.io is down

Pyo 0.52.1. Steps 4 and 5 of keeping Pyo installable when GitHub is down.
Release metadata comes from api.pyo.dev when GitHub fails (step 1), and
each release copies Pyo's images to Docker Hub under the same flat names
(step 2, see `RELEASING.md`, "Docker Hub"). This note covers how servers
use that copy.

## What changes on a server

| Part | Where it runs | What it does |
|---|---|---|
| `registries.yaml` fallback | every k3s Pyo sets up: `install.sh`, `connect.sh`, `join.sh` | k3s pulls `ghcr.io/upsetdev/pyo*` from Docker Hub when ghcr.io fails |
| Pre-pull | `install.sh`, on the machine it runs on | each image the release starts is on the machine before anything is applied |
| Pull limit message | the upgrader (`pyo-agent upgrade`) and the agent's own image check | Docker Hub's pull limit is said in plain words |
| k3s restart | where the scripts above change `registries.yaml` | once per server, never again for the same file |

The k3s embedded registry (Spegel) stays off. See "Embedded registry" below.

## registries.yaml

k3s reads `/etc/rancher/k3s/registries.yaml` when it starts. Pyo's entry for
ghcr.io:

```yaml
mirrors:
  "ghcr.io":
    endpoint:
      - "https://ghcr.io:443"
      - "https://registry-1.docker.io"
    rewrite:
      "^(upsetdev/pyo(?:-[a-z0-9._-]+)?)$|^(.+)$": "${1}${2}${2}"
```

How k3s and its containerd use it (k3s v1.37.2+k3s1, checked in its source:
`pkg/agent/containerd/config.go`, and containerd's
`core/remotes/docker/resolver.go`):

- **Order.** containerd tries the endpoints in order, then the default
  endpoint `https://ghcr.io/v2` last. An endpoint equal to the default is
  dropped, so the first one is written `https://ghcr.io:443`. ghcr.io
  answers on it like on `https://ghcr.io`.
- **Rewrites.** k3s copies the rewrite to each listed endpoint, never to
  the default one. containerd applies the first rule that changes the
  name, in no set order, so the entry has exactly one rule.
- **Scope.** The rule leaves `upsetdev/pyo` and `upsetdev/pyo-*` as they
  are. Any other name is written twice: `alice/app` is asked for as
  `alice/appalice/app`. That name has three parts, and Docker Hub only has
  names of one or two parts, so it fails there, and also on
  `ghcr.io:443`. The pull then gets the default endpoint, ghcr.io with the
  real name. So only Pyo's own images ever come from Docker Hub. Without
  the rule, a pull of `ghcr.io/alice/app:latest` during an outage would
  get `docker.io/alice/app:latest`, someone else's image.
- **Cost.** Each pull of another ghcr.io image makes two quick failed
  requests first. When such a pull fails for good, k3s may report the
  error of one of those requests, with the doubled name.
- **Digests.** Pyo pulls its images by digest. Docker Hub's copy has the
  same digest, so containerd checks it gets exactly the image ghcr.io has.
- **Credentials.** A `configs` entry for `docker.io` is used for the
  Docker Hub endpoint. That's how a server logs in to Docker Hub today.

`registries_merge` (the `pyo:registries` block, the same in `install.sh`,
`connect.sh` and `join.sh`) writes it:

- It keeps Pyo's entries current: `127.0.0.1:5005` (the images Pyo builds,
  from its registry or through the registry door), the door's login under
  `configs` (user `pyo-cluster`), and `ghcr.io`.
- Every other entry and comment stays as it was. A `ghcr.io` entry that
  isn't Pyo's stays too, and the script says Pyo's images won't fall back
  on that server.
- A file in another layout than k3s's docs show (flow style, tabs, other
  top-level keys) isn't changed. The script prints the entries to add and
  stops when it needs the door's login. Without the login it goes on.
- Before 0.52.1, `connect.sh` and `join.sh` rewrote the whole file when the
  door's login changed. That's gone.
- The file stays mode 600, since it holds the cluster's login.

## Pre-pull

`install.sh` pulls each image of the release's manifests by digest before
the upgrader runs (`pull_release_images`). It skips ClickHouse where it
stays stopped: on a new server under 3.5 GB (the upgrader creates it
stopped) and where it's off.

For each image not on the machine yet:

1. It asks the registry with an anonymous token and a `HEAD` of the
   manifest: ghcr.io first for Pyo's images, then Docker Hub. Docker Hub
   doesn't count `HEAD` requests against its pull limit.
2. When the registry has it, `k3s crictl pull` pulls it, through
   `registries.yaml`.
3. Each registry gets 3 tries, 2, 4 and 8 seconds apart. When Docker Hub
   answers 429 with `Retry-After`, it waits that long instead, up to a
   minute. Longer than that, it stops and says so.
4. A registry that didn't answer for one image gets one try for the next.

One line per image:

```
✓ Pulled agent
✓ Pulled pyo from Docker Hub (ghcr.io didn't answer)
```

When nothing works it stops before Pyo changes, for example:

```
Error: Docker Hub's pull limit for this machine's address is used up, so
garage couldn't be downloaded. Wait 60 minutes and run the same command
again, or add a Docker Hub login to this server's registries.yaml (see
Pyo's install docs). Pyo wasn't changed.
```

Updates from the dashboard don't pre-pull. The upgrader applies the
release, kubelet pulls through the same `registries.yaml` fallback, and a
pull stuck for 150 seconds rolls the update back as before. A pre-pull there
would need pods that run each image, created by the upgrader, whose role
can't create pods today. That's an open decision.

## Restarts

k3s reads `registries.yaml` and its flags only when it starts. Where a
script changes the file, k3s restarts once, together with the restart for
its memory settings, the GPU toolkit or the door's login. That is one
restart, not one each. The same file again means no restart.

- **`install.sh`.** On a machine with k3s, before the pre-pull. It prints
  "k3s restarts briefly. Services keep running."
- **`connect.sh`.** On the cluster's first server, at its existing restart
  point. That covers the connect command, **Refresh this cluster**, and
  the automatic refresh on the server Pyo runs on. Every release makes a
  cluster's install outdated (its image pins change), so each cluster gets
  this with its next refresh.
- **`join.sh`.** Only for new servers. k3s starts with the file.

Containers keep running while k3s restarts (k3s's unit kills only its own
process). Each script restarts only the machine it runs on. A cluster's
servers are never restarted together.

### Servers joined before 0.52.1

Nothing of Pyo's runs on a joined server after `join.sh`, so these servers
keep pulling Pyo's images from ghcr.io only. Neither command in the
dashboard fixes that:

- **Refresh this cluster** runs `connect.sh` on the cluster's first server
  only. It doesn't reach joined servers.
- **Add server** refuses a name the cluster already has ("server-2 is
  already a server in this cluster."). Joining again means removing the
  server first, and its workloads move.

Instead, run this as root on each such server. It adds Pyo's `ghcr.io`
entry, exactly as `join.sh` writes it, unless the file has a `ghcr.io`
entry already. Then k3s-agent restarts once, and containers keep running.

```sh
F=/etc/rancher/k3s/registries.yaml
if grep -qs '"ghcr.io"' "$F"; then echo "ghcr.io is there already"; else
  grep -qs '^mirrors:' "$F" || echo 'mirrors:' >> "$F"
  sed -i '/^mirrors:/a\
  "ghcr.io":\
    endpoint:\
      - "https://ghcr.io:443"\
      - "https://registry-1.docker.io"\
    rewrite:\
      "^(upsetdev/pyo(?:-[a-z0-9._-]+)?)$|^(.+)$": "${1}${2}${2}"' "$F"
  chmod 600 "$F"
  systemctl restart k3s-agent
fi
```

The same `registries_merge` that a later `join.sh` runs reads that entry
as Pyo's, so it's never added twice. Checked on copies of the file
`join.sh` wrote before 0.52.1, a file with only the door's login, and no
file. Not run on a real joined server yet.

## Embedded registry

The k3s embedded registry mirror (Spegel, `--embedded-registry`) would let
a cluster's servers pull an image from each other, so a cluster pulls each
image once. It stays off in 0.52.1. What was checked:

- **k3s version.** It's in k3s since the January 2024 releases (v1.29.1).
  Pyo pins v1.37.2+k3s1, with Spegel v0.7.2-k3s1.
- **Ports.** Every server needs every other on TCP 5001 (peer to peer) and
  6443 (the registry API). Over the tailnet that's covered:
  `connect.sh` and `join.sh` let everything in on `tailscale0` when ufw is
  on. The admission policy would need 5001 in `SERVER_TCP_PORTS`. A
  service's public port 5001 would otherwise take that port on every
  server (ServiceLB).
- **Tailscale.** k3s uses the node address, which is the tailnet address
  (`node-ip` in `40-pyo-tailnet.yaml`).
- **Several k3s servers.** `embedded-registry` is one of k3s's critical
  flags, which every server of a cluster must share. Pyo makes one server
  per cluster, but `connect.sh` also runs on k3s clusters people set up
  themselves.
- **Memory, and why it's off.** Spegel v0.7.2-k3s1 stops listing images
  when one image name has no registry, for example one tagged with
  `ctr images tag` or imported from a tarball. k3s then retries once a
  second without end, and its memory grows. One report measured 22 GB in
  24 hours before the kernel stopped kube-apiserver
  ([k3s#12400](https://github.com/k3s-io/k3s/issues/12400)). On a 4 GB
  server that takes the server down. Spegel fixed it upstream
  (spegel-org/spegel#1507, merged 2026-09-02). k3s v1.37.2 doesn't have
  it. The notes of k3s v1.37.3-rc1 (2026-11-25) don't mention Spegel.

To turn it on later: a k3s release with the fix, `embedded-registry: true`
in a config drop-in on servers whose cluster has one k3s server, an empty
`docker.io:` entry next to `ghcr.io` in `pyo:registries`, and 5001 in
`SERVER_TCP_PORTS`. Agents take part once `k3s-agent` restarts with those
entries.

## Hosted installs

- **Teams' servers.** They connect with `connect.sh`, so they get the
  `registries.yaml` entry and the restart when the team runs **Refresh
  this cluster**. The verifier (`pyo-verify`) doesn't touch
  `registries.yaml` or k3s, so automatic updates alone don't bring it.
- **The control plane.** It updates through the upgrader, like any Pyo.
  Its servers get the fallback when `install.sh` or `connect.sh` runs on
  them. With the self-update role off there, the host doesn't refresh by
  itself.

## Tests

- **Rust tests in `crates/pyo-api/src/join.rs`.**
  - `registries_merge_keeps_what_was_there`: the old files `connect.sh`,
    `join.sh` and `install.sh` wrote, an owner's entries, and a layout it
    can't read.
  - `existing_k3s_restarts_only_for_a_new_registry_login`: a changed login
    or address restarts k3s, the same one doesn't.
  - `the_docker_hub_fallback_is_for_pyos_images_only`: the rewrite as Go
    and Rust regexps apply it.
  - `scripts_share_the_pinned_installers`: the block is the same in all
    three scripts.
- **Rust test in `crates/pyo-agent/src/upgrade.rs`.**
  `docker_hubs_pull_limit_is_said_plainly`.
- **`scripts/install.test.sh`.** The fallback order, the 2, 4 and 8 second
  waits, `Retry-After`, the limit message, the image list, and one restart
  for the merge.
- **`scripts/registry-fallback-e2e.sh`.** A throwaway VM with k3s. ghcr.io
  is blocked, then an image of Pyo's is pulled by digest, and a ghcr.io
  image that isn't Pyo's must not come from Docker Hub.
