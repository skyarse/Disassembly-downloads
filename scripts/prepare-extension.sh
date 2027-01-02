#!/usr/bin/env bash
set -euo pipefail

test "$GITHUB_REF" = refs/heads/main
[[ "$RELEASE_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
tag="v$RELEASE_VERSION"
draft=$(gh release view "$tag" --json isDraft,targetCommitish,assets 2>/dev/null || true)
if [[ -n "$draft" ]] && jq -e '.isDraft == false' <<< "$draft" >/dev/null; then
    exit 0
fi
if [[ -n "$draft" ]] && jq -e --arg sha "$GITHUB_SHA" \
    '.targetCommitish == $sha and any(.assets[]; .name == "downloads-triage-firefox.xpi")' \
    <<< "$draft" >/dev/null; then
    gh release download "$tag" --dir dist --pattern 'downloads-triage-firefox.xpi' --pattern 'updates.json'
elif [[ -n "${AMO_JWT_ISSUER:-}" && -n "${AMO_JWT_SECRET:-}" ]]; then
    bash scripts/package-extension.sh
elif [[ "${GITHUB_REPOSITORY:-}" == "skyarse/Disassembly-downloads" ]]; then
    echo "::error::Firefox signing credentials are required for an official release." >&2
    exit 1
else
    echo "No signed Firefox package configured."
    exit 0
fi
test -s dist/downloads-triage-firefox.xpi
test -s dist/updates.json
digest=$(sha256sum dist/downloads-triage-firefox.xpi | cut -d' ' -f1)
jq -e --arg hash "sha256:$digest" \
    '.addons["download-origins@downloads-triage.skyarse.net"].updates[0].update_hash == $hash' \
    dist/updates.json >/dev/null
echo "artifact=downloads-triage-xpi-$GITHUB_SHA" >> "$GITHUB_OUTPUT"
