#!/usr/bin/env bash
# Prints the text of a GitHub release: what CHANGELOG.md says of one version.
#
#   release-notes.sh <version> [changelog]
#
# Fails if the changelog has no section for the version or the section is
# empty: a release goes out with what changed in it, or not at all.
set -euo pipefail

version="${1:?usage: release-notes.sh <version> [changelog]}"
changelog="${2:-CHANGELOG.md}"

# From the heading `## [<version>]` to the next `## ` heading or to the link
# definitions at the end of the file, without the heading itself. The file may
# have Windows line endings.
notes="$(tr -d '\r' < "$changelog" | awk -v want="## [$version]" '
  index($0, want) == 1 { inside = 1; next }
  inside && (/^## / || /^\[[^]]+\]: /) { exit }
  inside { print }
')"

# Without the empty lines around it.
notes="$(printf '%s\n' "$notes" | sed -e '/./,$!d' | sed -e ':a' -e '/^\n*$/{$d;N;ba' -e '}')"

if [ -z "$notes" ]; then
  echo "CHANGELOG.md has nothing under \"## [$version]\"" >&2
  exit 1
fi

printf '%s\n' "$notes"
