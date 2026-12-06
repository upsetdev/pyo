#!/usr/bin/env bash
# Prints the path of a scan target's ignore file: the CVEs checked and
# found not to apply to that target, in Trivy's YAML ignore format.
#
#   trivy-ignore-file.sh <key>
#
# The key is the one the scans name the target by: "pyo/" and its
# release.json key for Pyo's own images (pyo/kv, pyo/sandboxBase), the
# image without its digest for a third-party one
# (docker.io/valkey/valkey:8.1), and "lockfiles" for CI's lockfile scan.
# Every character other than a letter, digit, "." or "-" becomes "_":
#
#   pyo/kv                        .trivyignore.d/pyo_kv.yaml
#   docker.io/valkey/valkey:8.1   .trivyignore.d/docker.io_valkey_valkey_8.1.yaml
#
# The file may not exist: then nothing is ignored for that target.
set -euo pipefail
[ $# -eq 1 ] && [ -n "$1" ] || { echo "usage: trivy-ignore-file.sh <key>" >&2; exit 2; }
echo ".trivyignore.d/$(printf '%s' "$1" | tr -c 'A-Za-z0-9.-' '_').yaml"
