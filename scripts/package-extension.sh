#!/usr/bin/env bash
set -euo pipefail

# Packages the Firefox and Chromium browser extensions into dist/.
# With --lint, validates the assembled Firefox extension with Mozilla's web-ext linter.
# When AMO_JWT_ISSUER and AMO_JWT_SECRET are set (without --lint), also signs an
# unlisted Firefox .xpi on AMO and writes dist/updates.json with sha256 update_hash.

lint_only=false
if [[ "${1:-}" == "--lint" ]]; then
  lint_only=true
fi

root="$(cd "$(dirname "$0")/.." && pwd)"
web_ext_version="10.10.0"

run_web_ext() {
  if command -v web-ext >/dev/null 2>&1; then
    web-ext "$@"
  else
    npx --yes "web-ext@${web_ext_version}" "$@"
  fi
}

version="$(python3 - "$root" "${RELEASE_VERSION:-}" <<'PY'
import json, pathlib, sys
root = pathlib.Path(sys.argv[1])
release_version = sys.argv[2].strip()
ff = json.loads((root / "browser-extension/firefox.json").read_text(encoding="utf-8"))
cr = json.loads((root / "browser-extension/chromium.json").read_text(encoding="utf-8"))
if ff["version"] != cr["version"]:
    sys.exit(f"Extension manifest versions differ: firefox={ff['version']} chromium={cr['version']}")
manifest_version = ff["version"]
if release_version:
    def parse(v):
        parts = v.split(".")
        if len(parts) != 3 or not all(p.isdigit() for p in parts):
            sys.exit(f"Invalid version format: {v}")
        return tuple(int(p) for p in parts)
    if parse(release_version) < parse(manifest_version):
        sys.exit(f"RELEASE_VERSION ({release_version}) is lower than extension version ({manifest_version})")
    print(release_version)
else:
    print(manifest_version)
PY
)"

if [[ "$lint_only" == true ]]; then
  out="$(mktemp -d)"
  trap 'rm -rf "$out"' EXIT
else
  out="$root/dist/extensions"
  rm -rf "$out"
fi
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
  python3 - "$root/browser-extension/${browser}.json" "$out/$browser/manifest.json" "$version" <<'PY'
import json, pathlib, sys
src, dst, version = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]), sys.argv[3]
doc = json.loads(src.read_text(encoding="utf-8"))
doc["version"] = version
dst.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
PY
  for rel in "${shared_files[@]}"; do
    mkdir -p "$out/$browser/$(dirname "$rel")"
    cp "$root/browser-extension/$rel" "$out/$browser/$rel"
  done
done

if [[ "$lint_only" == true ]]; then
  run_web_ext lint --self-hosted --source-dir="$out/firefox"
  echo "Validated Firefox extension manifest and sources for version $version"
  exit 0
fi

mkdir -p "$root/dist"
(cd "$out/firefox" && python3 -m zipfile -c "$root/dist/downloads-triage-firefox-${version}.zip" .)
(cd "$out/chromium" && python3 -m zipfile -c "$root/dist/downloads-triage-chromium-${version}.zip" .)

if [[ -n "${AMO_JWT_ISSUER:-}" && -n "${AMO_JWT_SECRET:-}" ]]; then
  rm -rf "$root/dist/signed"
  mkdir -p "$root/dist/signed"
  WEB_EXT_API_KEY="$AMO_JWT_ISSUER" \
  WEB_EXT_API_SECRET="$AMO_JWT_SECRET" \
  run_web_ext sign \
    --channel=unlisted \
    --source-dir="$out/firefox" \
    --artifacts-dir="$root/dist/signed" \
    --approval-timeout=900000
  xpi="$(find "$root/dist/signed" -maxdepth 1 -name '*.xpi' | head -n 1)"
  if [[ -z "$xpi" ]]; then
    echo "web-ext sign did not produce an .xpi artifact" >&2
    exit 1
  fi
  cp "$xpi" "$root/dist/downloads-triage-firefox.xpi"
  xpi_sha="$(sha256sum "$root/dist/downloads-triage-firefox.xpi" | awk '{print $1}')"
  python3 - "$version" "$xpi_sha" "$root/dist/updates.json" <<'PY'
import json, sys
version, xpi_sha, dest = sys.argv[1], sys.argv[2], sys.argv[3]
doc = {
    "addons": {
        "download-origins@downloads-triage.skyarse.net": {
            "updates": [
                {
                    "version": version,
                    "update_link": f"https://github.com/skyarse/Disassembly-downloads/releases/download/v{version}/downloads-triage-firefox.xpi",
                    "update_hash": f"sha256:{xpi_sha}",
                }
            ]
        }
    }
}
open(dest, "w", encoding="utf-8").write(json.dumps(doc, indent=2) + "\n")
PY
  echo "Signed unlisted Firefox extension ($version) -> dist/downloads-triage-firefox.xpi"
fi

echo "Packaged browser extensions for version $version"
