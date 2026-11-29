#!/usr/bin/env bash
# The tags of Pyo's images that a release doesn't tag with its version:
#
#   scripts/image-tags.sh                 # "<image> <tag>", one per line
#   scripts/image-tags.sh waf             # that image's tag
#   scripts/image-tags.sh pyo 0.53.0      # that image's tag, or 0.53.0 for
#                                         # an image tagged with the version
#
#   geoip           the date of its database (GEOIP_DATE in
#                   deploy/images/geoip.Dockerfile): 2026-11-06
#   waf             a hash of what it's built from: its Dockerfile,
#                   waf/go.mod, waf/go.sum and waf/cmd without the tests
#   mysql-operator  a hash of what MOCO's images are built from:
#   mysql-backup    deploy/images/moco without its README (one tag for both)
#
# sandbox-kernel isn't an image installs run. It's the sandbox server's
# guest kernel (crates/pyo-sandbox/scripts/guest-kernel.sh), which
# .github/workflows/sandbox.yml keeps on ghcr.io by this tag: a hash of
# that script and firecracker.env. The list above doesn't print it.
#
# The pods that run them (the proxies, the WAF, the traffic store) restart
# when their image's reference changes. With these tags it changes only
# when the image does. The release workflow publishes an image under its
# tag once and uses that one again while the tag stays the same, and
# scripts/release-manifest.ts pins it in release.json. pyo-proto's
# inbound_pods test holds the waf and geoip tags, so a change is made on
# purpose.
set -euo pipefail
cd "$(dirname "$0")/.."

IMAGES=(geoip waf mysql-operator mysql-backup)

# 16 hex digits of a hash of the files on stdin (their paths and contents).
hash_files() {
  local tag
  tag=$(LC_ALL=C sort | xargs sha256sum | sha256sum | cut -c1-16)
  [[ "$tag" =~ ^[0-9a-f]{16}$ ]] || { echo "image-tags: couldn't hash the sources of $1" >&2; return 1; }
  echo "$tag"
}

tag_of() {
  local tag
  case "$1" in
    geoip)
      tag=$(sed -n 's/^ARG GEOIP_DATE=\(.*\)$/\1/p' deploy/images/geoip.Dockerfile)
      [[ "$tag" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] ||
        { echo "image-tags: deploy/images/geoip.Dockerfile needs one ARG GEOIP_DATE=YYYY-MM-DD line" >&2; return 1; }
      ;;
    waf)
      tag=$({
        printf '%s\n' deploy/images/waf.Dockerfile waf/go.mod waf/go.sum
        find waf/cmd -type f ! -name '*_test.go' ! -path '*/testdata/*'
      } | hash_files waf)
      ;;
    mysql-operator | mysql-backup)
      tag=$(find deploy/images/moco -type f ! -name '*.md' | hash_files "$1")
      ;;
    sandbox-kernel)
      tag=$(printf '%s\n' crates/pyo-sandbox/scripts/guest-kernel.sh crates/pyo-sandbox/scripts/firecracker.env |
        hash_files "$1")
      ;;
    *)
      [ -z "${2:-}" ] || { echo "$2"; return 0; }
      echo "image-tags: $1 is tagged with Pyo's version (images with their own tag: ${IMAGES[*]})" >&2
      return 2
      ;;
  esac
  echo "$tag"
}

if [ $# -eq 0 ]; then
  for image in "${IMAGES[@]}"; do
    tag=$(tag_of "$image")
    echo "$image $tag"
  done
else
  tag_of "$@"
fi
