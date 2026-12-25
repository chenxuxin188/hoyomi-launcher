#!/usr/bin/env bash
# Prints the text of a GitHub release: what the changelogs say of one version,
# in English (CHANGELOG.md) and then in Chinese (CHANGELOG.zh-CN.md).
#
#   release-notes.sh <version> [folder the changelogs are in]
#
# Fails if either has no section for the version or the section is empty: a
# release goes out with what changed in it, or not at all.
set -euo pipefail

version="${1:?usage: release-notes.sh <version> [folder]}"
folder="${2:-.}"

# What a changelog has from the heading `## [<version>]` to the next `## `
# heading or to the link definitions at the end of the file, without the
# heading itself and the empty lines around. The file may have Windows line
# endings.
section() {
  local notes
  notes="$(tr -d '\r' < "$1" | awk -v want="## [$version]" '
    index($0, want) == 1 { inside = 1; next }
    inside && (/^## / || /^\[[^]]+\]: /) { exit }
    inside { print }
  ' | sed -e '/./,$!d' | sed -e ':a' -e '/^\n*$/{$d;N;ba' -e '}')"
  if [ -z "$notes" ]; then
    echo "$(basename "$1") has nothing under \"## [$version]\"" >&2
    return 1
  fi
  printf '%s\n' "$notes"
}

english="$(section "$folder/CHANGELOG.md")"
chinese="$(section "$folder/CHANGELOG.zh-CN.md")"
printf '%s\n\n---\n\n## 中文\n\n%s\n' "$english" "$chinese"
