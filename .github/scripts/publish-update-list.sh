#!/usr/bin/env bash
# Publishes the signed update list for the release that was just built: the
# file `manifest` on the branch `update`, which is what launchers read to
# learn of a new version (see src/manifest.rs). Run by the release workflow.
#
#   HOYOMI_UPDATE_KEY  the private signing key (repository secret UPDATE_SIGNING_KEY)
#   GITHUB_REF_NAME    the tag, v<version>
#   UPDATE_REMOTE      where to push; the workflow gives the repository with its token
#   HOYOMI_EXE         the exe that was built and released (default target/release/hoyomi.exe)
set -euo pipefail

version="${GITHUB_REF_NAME#v}"
exe="$(cd "$(dirname "${HOYOMI_EXE:-target/release/hoyomi.exe}")" && pwd)/hoyomi.exe"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cd "$work"
git init -q -b update .
git config user.name "github-actions[bot]"
git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
# The list is signed byte for byte: nothing may rewrite its line ends.
git config core.autocrlf false
previous=()
if git fetch -q --depth 1 "$UPDATE_REMOTE" update 2>/dev/null; then
  git reset -q --hard FETCH_HEAD
  if [ -f manifest ]; then
    cp manifest manifest.previous
    previous=(--previous manifest.previous)
  fi
fi
kind=()
case "$version" in *-*) kind=(--prerelease) ;; esac

"$exe" sign-update --exe "$exe" --version "$version" "${kind[@]}" "${previous[@]}" --out manifest
rm -f manifest.previous
test -s manifest
printf '* -text\n' > .gitattributes
printf 'The signed list of the latest versions of hoyoMI Launcher, which the launcher\nreads to learn of an update. Written by the release workflow; see\n`src/manifest.rs` on the main branch.\n' > README.md

git add -A
if git diff --cached --quiet; then
  echo "the list is as it was"
  exit 0
fi
git commit -q -m "Update list for $GITHUB_REF_NAME"
git push -q "$UPDATE_REMOTE" HEAD:update
echo "published the update list for $GITHUB_REF_NAME"
