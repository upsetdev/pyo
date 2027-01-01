#!/usr/bin/env bash
# Connects the machine Pyo runs on as a cluster (its gateway serves Pyo over
# HTTPS), once a team exists: Pyo hands over the same command as "Add
# cluster › This machine", which fetches connect.sh from Pyo here (no
# internet needed). Stops itself once the agent has reported in and its
# admission policy, which holds it to its limits, is there.
#
# After that it keeps this server's cluster current. A release can bring
# what the agent can't write itself (a new role, a chart, host settings):
# Pyo then says "refresh", and connect.sh from Pyo here runs again.
#   auto     from pyo-tailnet's timer, every minute: only that refresh,
#            once per Pyo version and install (refresh-tried lists them).
#            One that failed (refresh-failed) is tried again after an
#            hour, and never more than 4 run in a day (refresh-runs).
#   refresh  from install.sh after an update: that refresh now.
set -euo pipefail
mode=${1:-}
tried=/etc/pyo/refresh-tried
failed=/etc/pyo/refresh-failed
runs=/etc/pyo/refresh-runs
# shellcheck source=/dev/null
. /usr/local/lib/pyo/addresses.sh
done_() { systemctl disable --now pyo-connect.timer >/dev/null 2>&1 || true; }
# The policy and its binding are there, or Kubernetes is older than 1.30.
policy_ok() {
  local minor
  k3s kubectl get validatingadmissionpolicy pyo-agent >/dev/null 2>&1 &&
    k3s kubectl get validatingadmissionpolicybinding pyo-agent >/dev/null 2>&1 && return 0
  minor=$({ k3s kubectl version -o json 2>/dev/null || true; } |
    sed -n '/"serverVersion"/,/}/s/^ *"minor": *"\([0-9][0-9]*\).*/\1/p')
  [ -n "$minor" ] && [ "$minor" -lt 30 ]
}
# tell INSTALL STATUS: how the refresh goes, for the cluster's settings.
tell() {
  pyo_curl -fsS -m 20 -o /dev/null --data-urlencode "key=$key" --data-urlencode "install=$1" \
    --data-urlencode "status=$2" http://127.0.0.1:8000/install/this-machine/refresh 2>/dev/null || true
}
# Automatic runs in the last day.
runs_today() {
  local since=$(($(date +%s) - 86400))
  awk -v since="$since" '$1 + 0 > since' "$runs" 2>/dev/null | wc -l
}
# refresh INSTALL: connect.sh from Pyo here, for that install.
refresh() {
  local want=$1 rc=0
  if [ "$mode" = auto ]; then
    if grep -qxF -- "$want" "$tried" 2>/dev/null; then
      # It ran for this install. Again only an hour after it failed.
      if [ "$(cat "$failed" 2>/dev/null)" != "$want" ]; then
        tell "$want" done
        return 0
      fi
      if [ -z "$(find "$failed" -mmin +60 2>/dev/null)" ]; then
        tell "$want" failed
        return 0
      fi
    fi
    if [ "$(runs_today)" -ge 4 ]; then
      tell "$want" held
      return 0
    fi
    { awk -v since="$(($(date +%s) - 86400))" '$1 + 0 > since' "$runs" 2>/dev/null || true; date +%s; } > "$runs.new"
    mv -f "$runs.new" "$runs"
  fi
  { grep -vxF -- "$want" "$tried" 2>/dev/null | tail -n 20 || true; echo "$want"; } > "$tried.new"
  mv -f "$tried.new" "$tried"
  # Failed until it's through: one cut short (a restart) is tried again too.
  echo "$want" > "$failed"
  tell "$want" running
  echo "Refreshing this server for Pyo ${want%-*}."
  pyo_curl -fsS -m 60 http://127.0.0.1:8000/install/connect.sh | bash || rc=$?
  if [ "$rc" = 0 ]; then
    rm -f "$failed"
    tell "$want" done
    echo "This server is up to date."
  else
    tell "$want" failed
    echo "Couldn't refresh this server. Pyo tries again in an hour."
  fi
  return "$rc"
}
# One run at a time (the timers, the setup's own run and connect.sh run by
# hand): a second one waits, then finds this machine connected, or runs the
# same command again. The automatic refresh doesn't wait: it comes back in
# a minute.
exec 9>/run/pyo-connect.lock
if [ "$mode" = auto ]; then flock -n 9 || exit 0; else flock 9; fi
key=$(cat /etc/pyo/bootstrap-key)
r=$(pyo_curl -fsS -m 20 "http://127.0.0.1:8000/install/this-machine?key=$key") || exit 0
# The install this Pyo brings, when it keeps this server current.
install=$(sed -n 's/.*"install":"\([0-9A-Za-z._+-]*\)".*/\1/p' <<<"$r")
case "$r" in
  *'"state":"connected"'*)
    if [ "$mode" = auto ]; then
      case "$r" in *'"refresh":true'*) [ -z "$install" ] || refresh "$install" || true ;; esac
      exit 0
    fi
    if [ "$mode" = refresh ] && [ -n "$install" ]; then
      refresh "$install"
    elif ! policy_ok; then
      # Without its policy (k3s didn't answer in time): connect.sh again,
      # which reads the agent's token from the cluster.
      pyo_curl -fsS -m 60 http://127.0.0.1:8000/install/connect.sh | bash
    fi
    if policy_ok; then done_; fi
    ;;
  *'"state":"connect"'*)
    [ "$mode" != auto ] || exit 0
    cmd=$(sed -n 's/.*"command":"\([^"]*\)".*/\1/p' <<<"$r")
    [ -n "$cmd" ] || exit 0
    bash -c "$cmd"
    if policy_ok; then done_; fi
    ;;
esac
