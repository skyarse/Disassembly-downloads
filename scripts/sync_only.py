"""Decide whether a main push only maintains branch synchronization."""

import subprocess
import sys


SYNC_FILES = {
    ".github/workflows/sync-main-to-dev.yml",
    ".github/workflows/dependabot-auto-merge.yml",
}


def sync_only(changes):
    paths = {line.split("\t", 1)[1] for line in changes}
    # The first rollout also wires this guard into the build and its tests.
    # Later changes to the build workflow must still produce a release.
    if "A\tscripts/sync_only.py" in changes:
        paths -= {
            "scripts/sync_only.py",
            "tests/test_sync_only.py",
            "scripts/check.sh",
            ".github/workflows/build.yml",
        }
    return bool(paths) and paths <= SYNC_FILES


if __name__ == "__main__":
    before = sys.argv[1]
    changes = []
    if before != "0" * 40:
        changes = subprocess.check_output(
            ["git", "diff", "--no-renames", "--name-status", before, "HEAD", "--"],
            text=True,
        ).splitlines()
    print("true" if sync_only(changes) else "false")
