#!/usr/bin/env bash
set -euo pipefail

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
app=net.skyarse.DownloadsTriage
runtime=org.kde.Platform
sdk=org.kde.Sdk
runtime_version=6.11
rust_ext=org.freedesktop.Sdk.Extension.rust-stable
rust_ext_branch=25.08
channel=${DOWNLOADS_TRIAGE_CHANNEL:-dev}
version=${DOWNLOADS_TRIAGE_VERSION:-$(python3 -c 'import pathlib, sys, tomllib; print(tomllib.loads(pathlib.Path(sys.argv[1]).read_text())["package"]["version"])' "$project_dir/Cargo.toml")}
output=${1:-}
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT HUP INT TERM

if [[ -z "$output" ]]; then
    if [[ "$channel" == stable ]]; then
        output="$project_dir/Downloads-Triage-${version}-x86_64.flatpak"
    else
        output="$project_dir/Downloads-Triage-${version}-${channel}-x86_64.flatpak"
    fi
fi

test "$(uname -m)" = x86_64
case "$channel" in
    dev|stable) ;;
    *) exit 2 ;;
esac

desktop-file-validate "$project_dir/packaging/$app.desktop"
appstreamcli validate --no-net "$project_dir/packaging/$app.metainfo.xml"

src_stage="$build/src"
mkdir -p "$src_stage/.cargo"
for item in Cargo.toml Cargo.lock build.rs LICENSE src qml locales packaging browser-extension; do
    cp -a "$project_dir/$item" "$src_stage/$item"
done

cargo vendor --locked --manifest-path "$project_dir/Cargo.toml" "$src_stage/vendor" >/dev/null
cat > "$src_stage/.cargo/config.toml" <<'EOF'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
EOF

python3 - "$build/manifest.json" "$app" "$runtime" "$sdk" "$runtime_version" "$rust_ext" "$src_stage" "$version" <<'PY'
import json, pathlib, sys
manifest_path, app, runtime, sdk, runtime_version, rust_ext, src_stage, version = sys.argv[1:]
manifest = {
    "app-id": app,
    "runtime": runtime,
    "runtime-version": runtime_version,
    "sdk": sdk,
    "sdk-extensions": [rust_ext],
    "command": "downloads-triage",
    "separate-locales": False,
    "finish-args": [
        "--socket=wayland",
        "--socket=fallback-x11",
        "--share=ipc",
        "--device=dri",
        "--filesystem=host",
        "--filesystem=xdg-config/autostart:create",
        "--filesystem=xdg-data/kio/servicemenus:create",
        "--filesystem=xdg-data/Trash:create",
        "--filesystem=xdg-data/downloads-triage:create",
        "--talk-name=org.kde.StatusNotifierWatcher",
        "--talk-name=org.freedesktop.FileManager1",
        "--talk-name=org.freedesktop.Notifications",
        "--talk-name=org.freedesktop.portal.Desktop",
    ],
    "build-options": {
        "no-debuginfo": True,
        "append-path": "/usr/lib/sdk/rust-stable/bin",
        "env": {
            "QT_VERSION_MAJOR": "6",
            "CARGO_HOME": "/run/build/downloads-triage/.cargo",
            "CARGO_TERM_COLOR": "never",
            "DOWNLOADS_TRIAGE_VERSION": version,
        },
    },
    "modules": [
        {
            "name": "downloads-triage",
            "buildsystem": "simple",
            "build-commands": [
                "QMAKE=$(command -v qmake6 || command -v qmake) cargo build --release --locked --offline",
                "install -Dm755 target/release/downloads-triage /app/bin/downloads-triage",
                f"install -Dm644 packaging/{app}.desktop /app/share/applications/{app}.desktop",
                f"install -Dm644 packaging/{app}.svg /app/share/icons/hicolor/scalable/apps/{app}.svg",
                f"install -Dm644 packaging/{app}.metainfo.xml /app/share/metainfo/{app}.metainfo.xml",
                f"install -Dm644 LICENSE /app/share/licenses/{app}/LICENSE",
            ],
            "sources": [
                {
                    "type": "dir",
                    "path": src_stage,
                }
            ],
        }
    ],
}
pathlib.Path(manifest_path).write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
PY

flatpak --user remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak --user install -y --no-related --no-deps flathub \
    "$runtime//$runtime_version" \
    "$sdk//$runtime_version" \
    "$rust_ext//$rust_ext_branch"

flatpak-builder --user --force-clean --disable-rofiles-fuse \
    --state-dir="$build/state" \
    --repo="$build/repo" \
    --default-branch="$channel" \
    "$build/app" \
    "$build/manifest.json"

flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
    "$build/repo" "$output" "$app" "$channel"
