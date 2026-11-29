#!/usr/bin/env bash
# Frees disk: removes the target/ of each worktree of this repository whose
# branch is merged into origin/dev. A dry run unless --delete:
#
#   scripts/clean-targets.sh                  # lists what it would remove
#   scripts/clean-targets.sh --delete         # removes it
#   scripts/clean-targets.sh --base origin/main --days 7
#
# A worktree's target/ stays when:
#   - its branch, or its commit when detached, isn't merged into --base
#   - its branch is dev or main
#   - anything in it changed in the last --days days (2). A branch just
#     made from dev looks merged too.
#   - it has no CACHEDIR.TAG, so it may not be cargo's
#
# It reads --base as last fetched: run `git fetch origin` first. It only
# ever removes <worktree>/target. A shared CARGO_TARGET_DIR is left alone.
set -euo pipefail

base=origin/dev days=2 delete=
usage() { sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "$0"; }
while [ $# -gt 0 ]; do
  case "$1" in
    --delete) delete=1 ;;
    --base) base=${2:?--base needs a ref}; shift ;;
    --days) days=${2:?--days needs a number}; shift ;;
    -h | --help) usage; exit 0 ;;
    *) echo "clean-targets: unknown option $1. See --help." >&2; exit 2 ;;
  esac
  shift
done
[[ "$days" =~ ^[0-9]+$ ]] || { echo "clean-targets: --days takes a whole number of days, not $days." >&2; exit 2; }
git rev-parse --verify -q "$base^{commit}" >/dev/null ||
  { echo "clean-targets: there's no $base here. Run git fetch origin, or pass --base." >&2; exit 1; }

human() { numfmt --to=iec --suffix=B "$(($1 * 1024))" 2>/dev/null || echo "$1 KiB"; }

found=0 total=0 unmerged=0 recent=0 own=0 other=0
check() {
  local path=$1 head=$2 branch=$3 t=$1/target kib
  [ -n "$path" ] && [ -d "$t" ] && [ ! -L "$t" ] || return 0
  case "$branch" in dev | main) own=$((own + 1)); return 0 ;; esac
  [ -f "$t/CACHEDIR.TAG" ] || { other=$((other + 1)); return 0; }
  git merge-base --is-ancestor "$head" "$base" 2>/dev/null || { unmerged=$((unmerged + 1)); return 0; }
  if [ -n "$(find "$t" -maxdepth 3 -mmin "-$((days * 1440))" -print -quit 2>/dev/null)" ]; then
    recent=$((recent + 1))
    return 0
  fi
  kib=$(du -sk "$t" 2>/dev/null | cut -f1)
  found=$((found + 1)) total=$((total + ${kib:-0}))
  printf '%8s  %s  (%s)\n' "$(human "${kib:-0}")" "$t" "${branch:-detached at ${head:0:12}}"
  if [ -n "$delete" ]; then
    rm -rf -- "$t"
  fi
}

echo "Targets of worktrees merged into $base, unchanged for $days days:"
path= head= branch=
while IFS= read -r line; do
  case "$line" in
    "worktree "*) path=${line#worktree } head= branch= ;;
    "HEAD "*) head=${line#HEAD } ;;
    "branch "*) branch=${line#branch refs/heads/} ;;
    "") [ -z "$path" ] || check "$path" "$head" "$branch"; path= ;;
  esac
done < <(git worktree list --porcelain; echo)

echo
if [ "$found" -eq 0 ]; then
  echo "Nothing to remove."
elif [ -n "$delete" ]; then
  echo "Removed $found, $(human "$total")."
else
  echo "$found to remove, $(human "$total"). Nothing removed: run again with --delete."
fi
echo "Kept: $unmerged not merged, $recent changed in the last $days days, $own on dev or main, $other not cargo's."
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  echo "CARGO_TARGET_DIR is set ($CARGO_TARGET_DIR): builds in this shell go there, not to each worktree's target/."
fi
