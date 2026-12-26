#!/usr/bin/env bash
set -euo pipefail

test "$GITHUB_REF" = refs/heads/main
[[ "$RELEASE_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
read -r _ first_parent second_parent _ < <(git rev-list --parents -n 1 HEAD)
test -n "$first_parent" && test -n "$second_parent"
test "$(cat dist/SOURCE_COMMIT)" = "$GITHUB_SHA"
(cd dist && sha256sum --check SHA256SUMS)

tag="v$RELEASE_VERSION"
draft_exists=false
if release=$(gh release view "$tag" --json isDraft,targetCommitish 2>/dev/null); then
    if [[ "$(jq -r .isDraft <<<"$release")" == false ]]; then
        test "$(jq -r .targetCommitish <<<"$release")" = "$GITHUB_SHA"
        exit 0
    fi
    if [[ "$(jq -r .targetCommitish <<<"$release")" != "$GITHUB_SHA" ]]; then
        gh release delete "$tag" --yes
    else
        draft_exists=true
    fi
fi

flatpak_bundle="dist/Downloads-Triage-${RELEASE_VERSION}-x86_64.flatpak"
test -f "$flatpak_bundle"

assets=(
    dist/Downloads-Triage-x86_64.AppImage
    dist/Downloads-Triage-x86_64.AppImage.zsync
    "$flatpak_bundle"
    dist/SHA256SUMS
    dist/SOURCE_COMMIT
    dist/BUILD_TOOLS.json
    dist/Cargo.lock
    dist/screenshot.png
)

if [[ -n "${AMO_JWT_ISSUER:-}" && -n "${AMO_JWT_SECRET:-}" ]]; then
    if [[ "$draft_exists" == true ]] && gh release view "$tag" --json assets --jq '.assets[].name' | grep -qx 'downloads-triage-firefox.xpi'; then
        gh release download "$tag" --dir dist --clobber \
            --pattern 'downloads-triage-firefox.xpi' \
            --pattern 'updates.json'
    else
        bash scripts/package-extension.sh
    fi
    test -f dist/downloads-triage-firefox.xpi
    test -f dist/updates.json
    (
        cd dist
        grep -vE ' (downloads-triage-firefox\.xpi|updates\.json)$' SHA256SUMS > SHA256SUMS.tmp || true
        sha256sum downloads-triage-firefox.xpi updates.json >> SHA256SUMS.tmp
        mv SHA256SUMS.tmp SHA256SUMS
        sha256sum --check SHA256SUMS
    )
    assets+=(
        dist/downloads-triage-firefox.xpi
        dist/updates.json
    )
fi

if [[ "$draft_exists" == false ]]; then
    gh release create "$tag" --target "$GITHUB_SHA" --title "$tag" --draft --generate-notes
fi

gh release upload "$tag" --clobber "${assets[@]}"
notes=()
if [[ -f "scripts/release-notes/$tag.md" ]]; then
    notes=(--notes-file "scripts/release-notes/$tag.md")
fi
gh release edit "$tag" --draft=false --latest "${notes[@]}"
