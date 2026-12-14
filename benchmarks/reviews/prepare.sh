#!/usr/bin/env bash
# Prepare a disposable checkout. Keep prompts and answer keys outside it.
set -euo pipefail
case "${1:-}" in
    mux) project=gorilla/mux; revision=db9d1d0073d27a0a2d9a8c1bc52aa0af4374d265 ;;
    reselect) project=reduxjs/reselect; revision=8911ef76eece985ba425c3234ac0bdc903b9b0e5 ;;
    *) echo "usage: bash prepare.sh mux|reselect NEW_DIRECTORY" >&2; exit 1 ;;
esac
repo=${2:?provide a new directory}
mkdir -- "$repo"
base=$(cd "$(dirname "$0")/$1" && pwd)
git -C "$repo" init -q
git -C "$repo" remote add origin "https://github.com/$project.git"
git -C "$repo" fetch --quiet --depth=1 origin "$revision"
git -C "$repo" checkout -q --detach "$revision"
git -C "$repo" apply --unidiff-zero "$base/changes.patch"
if [[ $1 == reselect ]]; then
    bash "$base/offline.sh" "$repo"
fi
