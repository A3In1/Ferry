#!/usr/bin/env bash
# Every app ships the same version (P8.6). With a tag (v1.2.3), it must match too.
#   scripts/check-version.sh [v1.2.3]
set -euo pipefail
cd "$(dirname "$0")/.."

cargo_v=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
desktop_v=$(sed -n 's/^version = "\(.*\)"/\1/p' desktop/Cargo.toml | head -1)
tauri_v=$(sed -n 's/^  "version": "\(.*\)",/\1/p' desktop/tauri.conf.json)
mac_v=$(tr -d '[:space:]' < mac/VERSION)
android_v=$(sed -n 's/^ *versionName = "\(.*\)"/\1/p' android/app/build.gradle.kts)
ios_v=$(sed -n 's/^ *MARKETING_VERSION: "\(.*\)"/\1/p' ios/project.yml)

bad=0
for pair in "Cargo.toml:$cargo_v" "desktop/Cargo.toml:$desktop_v" "desktop/tauri.conf.json:$tauri_v" \
            "mac/VERSION:$mac_v" "android/app/build.gradle.kts:$android_v" "ios/project.yml:$ios_v"; do
  file=${pair%%:*} v=${pair#*:}
  if [[ "$v" != "$cargo_v" ]]; then
    echo "$file has version '$v', Cargo.toml has '$cargo_v'" >&2
    bad=1
  fi
done
if [[ -n "${1:-}" && "${1#v}" != "$cargo_v" ]]; then
  echo "tag $1 doesn't match version $cargo_v" >&2
  bad=1
fi
[[ $bad == 0 ]] && echo "version $cargo_v everywhere"
exit $bad
