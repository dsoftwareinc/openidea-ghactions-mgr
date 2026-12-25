#!/usr/bin/env bash
# Counts the downloads of the plugin's packages on GitHub: those of our own releases, and the marketplace's.
# Usage: count-downloads.sh FOLDER. Keeps counts.json there, and writes downloads.json for the README's badge.
set -euo pipefail

folder=$1
own=dsoftwareinc/openidea-ghactions-mgr
market=l0ng-ai/openidea-plugins
fields='{id, name, download_count}'

assets() {
  gh api --paginate "repos/$own/releases?per_page=100" --jq ".[].assets[] | select(.name | endswith(\".oiplugin\")) | $fields"
  local index
  index=$(gh api "repos/$market/releases/tags/index" --jq .id)
  gh api --paginate "repos/$market/releases/$index/assets?per_page=100" \
    --jq ".[] | select(.name | startswith(\"dsoftware.ghactions-manager-\")) | $fields"
}

now=$(assets)
[ -f "$folder/counts.json" ] || echo '{}' >"$folder/counts.json"

# The marketplace removes the package of an older version, and its count with it: what was seen once is kept.
counts=$(jq --slurpfile now <(echo "$now") '
  reduce $now[] as $a (.; .[$a.id | tostring] |= {name: $a.name, downloads: ([.downloads // 0, $a.download_count] | max)})
' "$folder/counts.json")
echo "$counts" >"$folder/counts.json"
jq '{schemaVersion: 1, label: "downloads", message: ([.[].downloads] | add // 0 | tostring), color: "blue"}' \
  "$folder/counts.json" >"$folder/downloads.json"
