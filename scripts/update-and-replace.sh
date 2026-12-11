#!/usr/bin/env bash
# Update this checkout of gpkvt/limusic and replace its installed desktop AppImage.
set -euo pipefail
cd "$(dirname "$0")/.."

usage() {
  printf '%s\n' 'Usage: scripts/update-and-replace.sh [--bundle-only]' \
    'Default: fast-forward master, build if needed, install and restart.' \
    '--bundle-only: skip git update and reuse the already compiled binary, then restart.'
}

case "${1:-}" in
  --bundle-only)
    [ "$#" -eq 1 ] || { usage >&2; exit 2; }
    exec make bundle-restart
    ;;
  -h|--help)
    usage
    exit 0
    ;;
  "")
    [ "$#" -eq 0 ] || { usage >&2; exit 2; }
    ;;
  *)
    usage >&2
    exit 2
    ;;
esac

if [ "$(id -u)" -eq 0 ]; then
  echo "Run as your desktop user, not root." >&2
  exit 1
fi

case "$(git remote get-url origin)" in
  git@github.com:gpkvt/limusic|git@github.com:gpkvt/limusic.git|https://github.com/gpkvt/limusic|https://github.com/gpkvt/limusic.git|ssh://git@github.com/gpkvt/limusic.git|ssh://git@github.com/gpkvt/limusic)
    ;;
  *)
    echo "origin must point to gpkvt/limusic; refusing to update a different repository." >&2
    exit 1
    ;;
esac

if [ "$(git branch --show-current)" != master ]; then
  echo "Switch to master before updating; no branch will be changed automatically." >&2
  exit 1
fi

if ! git diff --quiet || ! git diff --cached --quiet; then
  echo "Tracked files contain local changes; commit or stash them before updating." >&2
  exit 1
fi

git fetch origin master
# Refuse local commits rather than building something other than the fetched fork tip.
if ! git merge-base --is-ancestor HEAD origin/master; then
  echo "Local master contains commits absent from origin/master; refusing to reset it." >&2
  exit 1
fi
git merge --ff-only origin/master
exec make restart
