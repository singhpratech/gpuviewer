#!/bin/sh
# Print CHANGELOG.md's section for one version (the lines after `## <ver>` up to the next
# `## ` heading), for the GitHub release notes. Exits 1 when the version has no section:
# a release whose page cannot say what changed is refused, not published empty.
#
#   tools/changelog-section.sh 0.3.0 [CHANGELOG.md]
set -eu
ver="${1:?usage: changelog-section.sh <version> [changelog]}"
file="${2:-CHANGELOG.md}"
out="$(awk -v v="$ver" '
  /^## / { if (on) exit; if (index($0, "## " v " ") == 1 || $0 == "## " v) { on = 1; next } }
  on { print }
' "$file")"
if [ -z "$(printf '%s' "$out" | tr -d '[:space:]')" ]; then
  echo "error: no '## $ver' section in $file" >&2
  exit 1
fi
printf '%s\n' "$out"
