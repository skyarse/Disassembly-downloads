#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PYTHONDONTWRITEBYTECODE=1

# actionlint 1.7.12 predates the ubuntu-26.04 runner.
SHELLCHECK_OPTS='--severity=warning' actionlint -ignore '^label "ubuntu-26\.04" is unknown\.'

python3 -m unittest discover -s tests -p test_sync_only.py

export CARGO_PROFILE_DEV_DEBUG=${CARGO_PROFILE_DEV_DEBUG:-0}
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked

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
