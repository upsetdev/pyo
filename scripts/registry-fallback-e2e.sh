#!/usr/bin/env bash
# Pyo's registries.yaml fallback and install.sh's pre-pull, on a real k3s.
# For a throwaway Linux machine only (CI's runner, a VM made for it): it
# installs k3s, blocks ghcr.io in /etc/hosts for a while, and removes k3s
# at the end. As root:
#
#   sudo bash scripts/registry-fallback-e2e.sh
#
# What it checks, with the functions of deploy/install.sh:
#  1. k3s takes Pyo's registries.yaml (registries_merge): ghcr.io:443, then
#     Docker Hub with the rewrite, then ghcr.io itself.
#  2. The pre-pull (pull_image) gets a third-party image from Docker Hub.
#  3. With ghcr.io blocked, a ghcr.io image that isn't Pyo's doesn't come
#     from Docker Hub, though Docker Hub has that name. Without the rewrite
#     it does, which is checked too.
#  4. With ghcr.io blocked, an image of Pyo's comes from Docker Hub:
#     PYO_E2E_REF, a ghcr.io/upsetdev/pyo-*@sha256:... whose copy is on
#     Docker Hub. Without it this step is skipped, and says so.
#  5. An update on a server with the old registries.yaml (install_k3s):
#     Pyo's entries go in, k3s restarts once, a running container keeps
#     running, and the next run doesn't restart k3s.
set -euo pipefail
cd "$(dirname "$0")/.."
[ "$(id -u)" = 0 ] || { echo "Run it as root, on a throwaway machine." >&2; exit 1; }
if command -v k3s >/dev/null; then
  echo "k3s is installed here already. Run this on a throwaway machine." >&2
  exit 1
fi
# shellcheck source=/dev/null
source <(sed '$d' deploy/install.sh)
defaults
set -a
# shellcheck source=/dev/null
. deploy/k3s.env
set +a
WORK=$(mktemp -d)
failed=0
pass() { ok_line "$*"; }
miss() { printf '✗ %s\n' "$*" >&2; failed=1; }
block_ghcr() { printf '127.0.0.1 ghcr.io # pyo-e2e\n::1 ghcr.io # pyo-e2e\n' >>/etc/hosts; }
unblock_ghcr() { sed -i '/# pyo-e2e$/d' /etc/hosts; }
cleanup() {
  if [ "$failed" != 0 ]; then
    echo "registries.yaml, the hosts.toml k3s made of it, and containerd's last lines:" >&2
    cat /etc/rancher/k3s/registries.yaml /var/lib/rancher/k3s/agent/etc/containerd/certs.d/ghcr.io/hosts.toml >&2 || true
    tail -n 40 /var/lib/rancher/k3s/agent/containerd/containerd.log >&2 || true
  fi
  unblock_ghcr
  [ ! -x /usr/local/bin/k3s-uninstall.sh ] || /usr/local/bin/k3s-uninstall.sh >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap 'failed=1; exit 1' ERR
trap cleanup EXIT
socat=$(grep -m1 '^docker.io/alpine/socat:' deploy/mirrors.txt)
# The same name on ghcr.io, by tag: Docker Hub has alpine/socat.
foreign=ghcr.io/${socat#docker.io/}
foreign=${foreign%@*}

say "1. k3s with Pyo's registries.yaml"
quietly "Downloading k3s…" k3s_fetch "$WORK/k3s" "$PYO_K3S_VERSION"
mkdir -p /etc/rancher/k3s
registries_merge --local
# As install.sh does, so a later restart is registries.yaml's alone.
small_machine
quietly "Installing k3s…" k3s_install "$WORK/k3s" server --disable traefik
wait_until -f "Starting k3s…" 180 k3s_up
wait_until -f "Starting containerd…" 120 containerd_up
hosts=/var/lib/rancher/k3s/agent/etc/containerd/certs.d/ghcr.io/hosts.toml
if [ -f "$hosts" ]; then
  first=$(grep -nF '[host."https://ghcr.io:443/v2"]' "$hosts" | head -n1 | cut -d: -f1)
  second=$(grep -nF '[host."https://registry-1.docker.io/v2"]' "$hosts" | head -n1 | cut -d: -f1)
  if [ -n "$first" ] && [ -n "$second" ] && [ "$first" -lt "$second" ]; then pass "ghcr.io:443 first, then Docker Hub"; else miss "the endpoints' order"; cat "$hosts" >&2; fi
  if grep -qF 'server = "https://ghcr.io/v2"' "$hosts"; then pass "ghcr.io itself last"; else miss "ghcr.io as the last try"; fi
  if [ "$(grep -cF '"^(upsetdev/pyo(?:-[a-z0-9._-]+)?)$|^(.+)$" = "${1}${2}${2}"' "$hosts")" = 2 ]; then
    pass "the rewrite on both endpoints"
  else
    miss "the rewrite on both endpoints"
    cat "$hosts" >&2
  fi
else
  miss "k3s wrote no $hosts"
fi

say "2. The pre-pull, from Docker Hub"
out=$(pull_image "$socat" 2>&1) || true
printf '%s\n' "$out"
if grep -q '✓ Pulled socat' <<<"$out" && k3s crictl inspecti "$socat" >/dev/null 2>&1; then pass "pulled by digest"; else miss "the pre-pull"; fi

say "3. ghcr.io down: another ghcr.io image doesn't come from Docker Hub"
block_ghcr
if timeout 180 k3s crictl pull "$foreign" >"$WORK/pull.log" 2>&1; then
  miss "$foreign came from Docker Hub"
  k3s crictl rmi "$foreign" >/dev/null 2>&1 || true
else
  pass "$foreign wasn't pulled"
fi
# Without the rewrite, the same pull gets Docker Hub's alpine/socat.
cp /etc/rancher/k3s/registries.yaml "$WORK/registries.yaml"
grep -v -e '^    rewrite:$' -e '^      "\^(upsetdev' "$WORK/registries.yaml" >/etc/rancher/k3s/registries.yaml
systemctl restart k3s
wait_until -f "Restarting k3s…" 180 k3s_up
wait_until -f "Starting containerd…" 120 containerd_up
if timeout 180 k3s crictl pull "$foreign" >"$WORK/pull.log" 2>&1; then
  pass "without the rewrite it would have (so the check above means something)"
  k3s crictl rmi "$foreign" >/dev/null 2>&1 || true
else
  miss "without the rewrite, $foreign should come from Docker Hub"
  tail -n 5 "$WORK/pull.log" >&2
fi
cp "$WORK/registries.yaml" /etc/rancher/k3s/registries.yaml
systemctl restart k3s
wait_until -f "Restarting k3s…" 180 k3s_up
wait_until -f "Starting containerd…" 120 containerd_up

say "4. ghcr.io down: Pyo's images come from Docker Hub"
if [ -n "${PYO_E2E_REF:-}" ]; then
  out=$(pull_image "$PYO_E2E_REF" 2>&1) || true
  printf '%s\n' "$out"
  if grep -q "from Docker Hub (ghcr.io didn't answer)" <<<"$out" && k3s crictl inspecti "$PYO_E2E_REF" >/dev/null 2>&1; then
    pass "pulled from Docker Hub, by its ghcr.io name"
  else
    miss "the fallback for $PYO_E2E_REF"
  fi
else
  dot_line yellow "Skipped: no PYO_E2E_REF, an image of Pyo's whose copy is on Docker Hub."
fi
unblock_ghcr

say "5. An update on a server with the old registries.yaml"
# A k3s that just started makes the default ServiceAccount a little later.
default_sa() { k3s kubectl -n default get serviceaccount default >/dev/null 2>&1; }
wait_until -f "Waiting for the default ServiceAccount…" 120 default_sa
k3s kubectl run pyo-e2e-keep --image="$socat" --restart=Never --command -- sleep 3600 >/dev/null
k3s kubectl wait --for=condition=Ready pod/pyo-e2e-keep --timeout=120s >/dev/null
before=$(k3s kubectl get pod pyo-e2e-keep -o jsonpath='{.status.containerStatuses[0].containerID}')
printf 'mirrors:\n  "127.0.0.1:5005":\n    endpoint:\n      - "http://127.0.0.1:5005"\n' >/etc/rancher/k3s/registries.yaml
started=$(systemctl show k3s -p ActiveEnterTimestampMonotonic --value)
out=$(install_k3s 2>&1)
printf '%s\n' "$out"
if [ "$(systemctl show k3s -p ActiveEnterTimestampMonotonic --value)" != "$started" ]; then pass "k3s restarted"; else miss "k3s didn't restart"; fi
if grep -q '"https://registry-1.docker.io"' /etc/rancher/k3s/registries.yaml && grep -q '"http://127.0.0.1:5005"' /etc/rancher/k3s/registries.yaml; then
  pass "Pyo's entries are in, its registry too"
else
  miss "the merged registries.yaml"
fi
pod_ready() { k3s kubectl wait --for=condition=Ready pod/pyo-e2e-keep --timeout=5s >/dev/null 2>&1; }
wait_until "Waiting for the pod…" 60 pod_ready || true
after=$(k3s kubectl get pod pyo-e2e-keep -o jsonpath='{.status.containerStatuses[0].containerID}')
restarts=$(k3s kubectl get pod pyo-e2e-keep -o jsonpath='{.status.containerStatuses[0].restartCount}')
if [ -n "$before" ] && [ "$before" = "$after" ] && [ "$restarts" = 0 ]; then pass "the container kept running"; else miss "the container: $before, then $after, $restarts restarts"; fi
started=$(systemctl show k3s -p ActiveEnterTimestampMonotonic --value)
out=$(install_k3s 2>&1)
if [ "$(systemctl show k3s -p ActiveEnterTimestampMonotonic --value)" = "$started" ]; then pass "the next run doesn't restart k3s"; else miss "k3s restarted again"; fi

if [ "$failed" = 0 ]; then ok_line "The registry fallback works"; else echo "Some checks failed (above)." >&2; fi
exit "$failed"
