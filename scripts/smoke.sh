#!/usr/bin/env bash
set -euo pipefail
if [[ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]]; then exec dbus-run-session -- bash "$0" "$@"; fi
smoke_case="${DOWNLOADS_UI_CASE:-queue}"
smoke_root="$(mktemp -d)"
smoke_pid=""
weston_pid=""
watcher_pid=""
cleanup() {
    if [[ -n "$smoke_pid" ]]; then kill "$smoke_pid" 2>/dev/null || true; fi
    if [[ -n "$weston_pid" ]]; then kill "$weston_pid" 2>/dev/null || true; fi
    if [[ -n "$watcher_pid" ]]; then kill "$watcher_pid" 2>/dev/null || true; fi
    rm -rf "$smoke_root"
}
trap cleanup EXIT
export FLATPAK_USER_DIR="${FLATPAK_USER_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/flatpak}"
export XDG_CONFIG_HOME="$smoke_root/config"
export XDG_DATA_HOME="$smoke_root/data"
export XDG_RUNTIME_DIR="$smoke_root/runtime"
mkdir -m700 "$XDG_RUNTIME_DIR"
python3 - <<'PY'
import json, os, pathlib
root = pathlib.Path(os.environ["XDG_RUNTIME_DIR"]).parent / "Downloads"
root.mkdir()
(root / "Screenshot.png").write_bytes(b"preview fixture")
(root / "unknown.iso").write_bytes(b"preview fixture")
(root / "unfinished.png.part").write_bytes(b"partial fixture")
config_base = pathlib.Path(os.environ["XDG_CONFIG_HOME"])
config_base.mkdir(parents=True)
(config_base / "user-dirs.dirs").write_text('XDG_DOWNLOAD_DIR="' + str(root) + '"\n')
config = config_base / "downloads-triage"
config.mkdir(parents=True)
settings = {
    "version": 1, "root": str(root), "language": "ru",
    "categories": [{"id": "pictures", "name": "Картинки", "folder": "Картинки"}],
    "rules": [{"id": "pictures", "name": "Изображения", "condition": {"extensions": ["png"], "pattern": ""}, "category_id": "pictures", "action": "move", "active": True}],
    "exclusions": [],
}
if os.environ.get("DOWNLOADS_UI_CASE") != "first-run":
    if os.environ.get("DOWNLOADS_UI_CASE") == "automation":
        (root / "Screenshot.png").rename(root / "existing.png")
        camera = root.parent / "Camera"
        manual = root.parent / "Manual"
        camera.mkdir()
        manual.mkdir()
        (camera / "Scoped.png").write_bytes(b"camera fixture")
        (camera / "Show.S02E03.mkv").write_bytes(b"video fixture")
        (camera / "Show.S02E03.ru.ass").write_bytes(b"subtitle fixture")
        (manual / "Manual.png").write_bytes(b"manual fixture")
        (root / "Картинки").mkdir()
        (root / "Картинки" / "existing.png").write_bytes(b"collision fixture")
        settings["sources"] = [{"path": str(camera), "automatic": True}, {"path": str(manual)}]
        settings["categories"].append({"id": "camera", "name": "Снимки", "folder": "Снимки"})
        settings["rules"].insert(0, {
            "id": "camera", "name": "Камера", "source": str(camera), "category_id": "camera",
            "condition": {"extensions": ["png"], "pattern": ""}, "action": "move", "active": True,
        })
        settings["rules"].insert(0, {
            "id": "show", "name": "Сериал", "source": str(camera), "category_id": "camera",
            "condition": {"extensions": ["mkv"], "pattern": "Show*"},
            "action": "move", "active": True, "seasons": True,
        })
    else:
        category_names = ["Документы", "Музыка", "Торренты", "Архивы", "Видео", "Программы"]
        if os.environ.get("DOWNLOADS_UI_CASE") == "dark":
            category_names.extend(f"Категория {index}" for index in range(1, 7))
        category_names.append("Конфиги")
        for index, name in enumerate(category_names):
            settings["categories"].append({"id": f"extra-{index}", "name": name, "folder": name})
    (config / "settings.json").write_text(json.dumps(settings))
PY
python3 tests/tray_watcher.py "$smoke_root/tray-item" > "$smoke_root/tray.log" 2>&1 &
watcher_pid=$!
for attempt in $(seq 1 20); do
    if [[ -f "$smoke_root/tray-item.ready" ]]; then break; fi
    sleep 0.1
 done
if [[ ! -f "$smoke_root/tray-item.ready" ]]; then cat "$smoke_root/tray.log"; exit 1; fi
export QT_QUICK_CONTROLS_STYLE=Basic
export QT_QUICK_BACKEND=software
export QT_IM_MODULE=compose
export WAYLAND_DISPLAY=wayland-smoke
weston --backend=headless-backend.so --socket="$WAYLAND_DISPLAY" --idle-time=0 --width=1280 --height=800 > "$smoke_root/weston.log" 2>&1 &
weston_pid=$!
for attempt in $(seq 1 15); do
    if [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]; then break; fi
    sleep 1
done
if [[ ! -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]; then cat "$smoke_root/weston.log"; exit 1; fi
export QT_QPA_PLATFORM=wayland
if [[ $# -eq 0 ]]; then
    set -- target/release/downloads-triage
elif [[ "${1:-}" == "flatpak" && "${2:-}" == "run" ]]; then
    shift 2
    set -- flatpak run --command=env "$@" \
        "XDG_CONFIG_HOME=$XDG_CONFIG_HOME" \
        "XDG_DATA_HOME=$XDG_DATA_HOME" \
        downloads-triage
fi
mkdir -p dist
smoke_options=()
smoke_image="screenshot.png"
if [[ "$smoke_case" == "first-run" ]]; then
    smoke_options=(--first-run-test --test-width 880)
    smoke_image="settings-first-run.png"
elif [[ "$smoke_case" == "automation" ]]; then
    smoke_options=(--automation-test)
elif [[ "$smoke_case" == "dark" ]]; then
    smoke_options=(--test-width 880 --test-height 640 --test-theme dark --test-long-categories)
    smoke_image="screenshot-dark.png"
fi
"$@" --smoke-test --screenshot "$PWD/dist/$smoke_image" "${smoke_options[@]}" > "$smoke_root/qt.log" 2>&1 &
smoke_pid=$!
smoke_limit=35
if [[ "$smoke_case" == "automation" ]]; then smoke_limit=100; fi
fixture_added=false
for attempt in $(seq 1 "$smoke_limit"); do
    if ! kill -0 "$smoke_pid" 2>/dev/null; then break; fi
    if [[ "$smoke_case" == "automation" && "$fixture_added" == false ]] && rg -q 'BASELINE_READY' "$smoke_root/qt.log"; then
        printf '%s' 'new fixture' > "$smoke_root/Downloads/Screenshot.png"
        fixture_added=true
    fi
    sleep 1
done
if kill -0 "$smoke_pid" 2>/dev/null; then cat "$smoke_root/qt.log"; exit 1; fi
if ! wait "$smoke_pid"; then
    cat "$smoke_root/qt.log"
    gdb --batch -ex run -ex "thread apply all bt" --args "$@" --smoke-test || true
    exit 1
fi
smoke_pid=""
cat "$smoke_root/qt.log"
if [[ "$smoke_case" == "automation" ]]; then
    rg 'AUTOMATION_READY' "$smoke_root/qt.log"
    test -f "$smoke_root/Downloads/Картинки/Screenshot.png"
    test ! -e "$smoke_root/Downloads/Screenshot.png"
    test -f "$smoke_root/Downloads/unknown.iso"
    test -f "$smoke_root/Downloads/unfinished.png.part"
    test -f "$smoke_root/Downloads/existing.png"
    test -f "$smoke_root/Camera/Снимки/Scoped.png"
    test -f "$smoke_root/Camera/Снимки/Сезон 02/Show.S02E03.mkv"
    test -f "$smoke_root/Camera/Снимки/Сезон 02/Show.S02E03.ru.ass"
    test ! -e "$smoke_root/Downloads/Картинки/existing (2).png"
    test "$(cat "$smoke_root/Downloads/Картинки/existing.png")" = 'collision fixture'
    test -f "$smoke_root/Manual/Manual.png"
else
rg 'QML_READY' "$smoke_root/qt.log"
rg 'UI_DIALOGS_READY' "$smoke_root/qt.log"
rg 'BRIDGE_REPEAT_READY' "$smoke_root/qt.log"
rg 'UI_LAYOUT_READY' "$smoke_root/qt.log"
rg 'UI_TRAY_READY' "$smoke_root/qt.log"
fi
test -s "$smoke_root/tray-item"
if rg 'failed to load|Failed to load|is not installed|ReferenceError|TypeError|Binding loop|Cannot assign|SCREENSHOT_FAILED|UI_SMOKE_FAILED' "$smoke_root/qt.log"; then exit 1; fi

if [[ "$smoke_case" == "automation" ]]; then
    python3 - <<'TRAY_SETTINGS'
import json, os, pathlib
path = pathlib.Path(os.environ["XDG_CONFIG_HOME"]) / "downloads-triage/settings.json"
config = json.loads(path.read_text())
config["mode"] = "automatic"
path.write_text(json.dumps(config))
TRAY_SETTINGS
    rm -f "$smoke_root/tray-item"
    "$@" --background --tray-lifecycle-test > "$smoke_root/lifecycle.log" 2>&1 &
    smoke_pid=$!
    activate_tray() {
        local item
        item=$(cat "$smoke_root/tray-item")
        dbus-send --session --print-reply --dest="${item%%/*}" "/${item#*/}" org.kde.StatusNotifierItem.Activate int32:0 int32:0 >/dev/null
    }
    record_memory() {
        local item pid
        item=$(cat "$smoke_root/tray-item")
        pid=$(dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus.GetConnectionUnixProcessID "string:${item%%/*}" | awk '/uint32/ {print $2}')
        local child maps=("/proc/$pid/smaps_rollup")
        for child in $(cat "/proc/$pid/task/$pid/children"); do
            if [[ -r "/proc/$child/smaps_rollup" ]]; then maps+=("/proc/$child/smaps_rollup"); fi
        done
        awk -v phase="$1" '/^Pss:/ {total += $2} END {print "TRAY_MEMORY",phase,total,"KiB PSS"}' "${maps[@]}"
    }
    wait_for() {
        for ((attempt=0; attempt<100; attempt++)); do
            if "$@"; then return; fi
            if ! kill -0 "$smoke_pid" 2>/dev/null; then
                # The last window can finish between checking its log and checking the PID.
                if "$@"; then return; fi
                break
            fi
            sleep 1
        done
        cat "$smoke_root/lifecycle.log"
        return 1
    }
    wait_for rg -q TRAY_ONLY_TICK "$smoke_root/lifecycle.log"
    wait_for test -s "$smoke_root/tray-item"
    record_memory cold
    for cycle in {1..10}; do
        activate_tray
        wait_for rg -q "TRAY_WINDOW_OPEN ${cycle}$" "$smoke_root/lifecycle.log"
        record_memory "open-$cycle"
        activate_tray
        wait_for rg -q "TRAY_WINDOW_UNLOADED ${cycle}$" "$smoke_root/lifecycle.log"
        record_memory "closed-$cycle"
    done
    printf '%s' 'tray sorting fixture' > "$smoke_root/Downloads/tray-sort.png"
    wait_for test -f "$smoke_root/Downloads/Картинки/tray-sort.png"
    record_memory closed
    activate_tray
    wait_for rg -q TRAY_REOPENED_WITH_HISTORY "$smoke_root/lifecycle.log"
    activate_tray
    wait_for rg -q 'TRAY_WINDOW_UNLOADED 11$' "$smoke_root/lifecycle.log"
    wait "$smoke_pid"
    smoke_pid=""
    cat "$smoke_root/lifecycle.log"
fi
