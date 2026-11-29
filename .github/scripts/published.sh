#!/usr/bin/env bash
# The digest of an image on a registry, or nothing when it isn't there:
#
#   published.sh ghcr.io/upsetdev/pyo-waf:9a8a95aa5758ce70
#   published.sh --denied-is-missing ghcr.io/upsetdev/pyo-dev/waf:<tag>
#
# Only "not found" counts as not there. With --denied-is-missing, so does
# a refusal, which is how ghcr.io can answer for a package that doesn't
# exist yet. Any other answer fails: the caller can't tell, so it mustn't
# build and push over a tag that may exist.
#
# Needs docker buildx and jq. The release workflow, dev images and the
# sandbox kernel use it to reuse what's published under a source tag
# (scripts/image-tags.sh).
set -euo pipefail

missing='not found|manifest unknown'
if [ "${1:-}" = --denied-is-missing ]; then
  missing="$missing|denied|unauthorized"
  shift
fi
ref=${1:?usage: published.sh [--denied-is-missing] <ref>}

if out=$(docker buildx imagetools inspect "$ref" --format '{{json .Manifest}}' 2>&1); then
  digest=$(jq -r .digest <<<"$out" 2>/dev/null || true)
  [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "::error::Couldn't read the digest of $ref: $out" >&2; exit 1; }
  echo "$digest"
elif ! grep -qiE "$missing" <<<"$out"; then
  echo "::error::Couldn't tell whether $ref is published: $out" >&2
  exit 1
fi
