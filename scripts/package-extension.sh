#!/usr/bin/env bash
set -euo pipefail

# Packages the Firefox and Chromium browser extensions into dist/.
# When AMO_JWT_ISSUER and AMO_JWT_SECRET are set (and web-ext is installed),
# also signs an unlisted Firefox .xpi and writes an updates.json manifest.

root="$(cd "$(dirname "$0")/.." && pwd)"
out="$root/dist/extensions"
rm -rf "$out"
mkdir -p "$out/firefox" "$out/chromium"

shared_files=(
  animevost.js
  background.js
  popup.html
  popup.js
  popup.css
  _locales/en/messages.json
  _locales/ru/messages.json
  icons/icon.svg
  icons/icon-16.png
  icons/icon-32.png
  icons/icon-48.png
  icons/icon-128.png
)

for browser in firefox chromium; do
  cp "$root/browser-extension/${browser}.json" "$out/$browser/manifest.json"
  for rel in "${shared_files[@]}"; do
    mkdir -p "$out/$browser/$(dirname "$rel")"
    cp "$root/browser-extension/$rel" "$out/$browser/$rel"
  done
done

version="$(python3 -c 'import json; print(json.load(open("browser-extension/firefox.json"))["version"])')"

(cd "$out/firefox" && python3 -m zipfile -c "$root/dist/downloads-triage-firefox-${version}.zip" .)
(cd "$out/chromium" && python3 -m zipfile -c "$root/dist/downloads-triage-chromium-${version}.zip" .)

if [[ -n "${AMO_JWT_ISSUER:-}" && -n "${AMO_JWT_SECRET:-}" ]] && command -v web-ext >/dev/null 2>&1; then
  web-ext sign \
    --channel=unlisted \
    --source-dir="$out/firefox" \
    --artifacts-dir="$root/dist/signed" \
    --api-key="$AMO_JWT_ISSUER" \
    --api-secret="$AMO_JWT_SECRET"
  xpi="$(find "$root/dist/signed" -maxdepth 1 -name '*.xpi' | head -n 1)"
  if [[ -n "$xpi" ]]; then
    cp "$xpi" "$root/dist/downloads-triage-firefox.xpi"
    python3 - "$version" "$root/dist/updates.json" <<'PY'
import json, sys
version, dest = sys.argv[1], sys.argv[2]
doc = {
    "addons": {
        "download-origins@downloads-triage.skyarse.net": {
            "updates": [
                {
                    "version": version,
                    "update_link": f"https://github.com/skyarse/Disassembly-downloads/releases/download/v{version}/downloads-triage-firefox.xpi",
                }
            ]
        }
    }
}
open(dest, "w", encoding="utf-8").write(json.dumps(doc, indent=2) + "\n")
PY
  fi
fi

echo "Packaged browser extensions for version $version"
