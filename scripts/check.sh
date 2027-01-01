#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PYTHONDONTWRITEBYTECODE=1

# actionlint 1.7.12 predates the ubuntu-26.04 runner.
SHELLCHECK_OPTS='--severity=warning' actionlint -ignore '^label "ubuntu-26\.04" is unknown\.'

python3 -m unittest discover -s tests -p test_sync_only.py
python3 -m unittest discover -s tests -p test_release_extension.py
python3 -m unittest discover -s tests -p test_fetch_tools.py

# Resolve the toolchain and native libraries even when Git starts in a plain shell.
runner=()
if command -v utaru-dev >/dev/null; then
    runner=(utaru-dev)
fi

export CARGO_PROFILE_DEV_DEBUG=${CARGO_PROFILE_DEV_DEBUG:-0}
"${runner[@]}" cargo fmt --all -- --check
"${runner[@]}" cargo clippy --locked --all-targets -- -D warnings
"${runner[@]}" cargo test --locked
"${runner[@]}" cargo build --locked

node --test tests/browser-extension.test.js
bash scripts/package-extension.sh --lint

python3 - <<'PY'
import json
from pathlib import Path

def keys(lang):
    path = Path("browser-extension/_locales") / lang / "messages.json"
    return json.loads(path.read_text(encoding="utf-8")).keys()

different = keys("en") ^ keys("ru")
if different:
    raise SystemExit(f"Extension translation mismatch: {sorted(different)}")
PY
