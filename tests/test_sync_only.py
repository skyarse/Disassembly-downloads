import unittest

from scripts.sync_only import sync_only


class SyncOnlyTest(unittest.TestCase):
    sync = "M\t.github/workflows/sync-main-to-dev.yml"
    bot = "M\t.github/workflows/dependabot-auto-merge.yml"

    def test_sync_workflows(self):
        for changes in ([self.sync], [self.bot], [self.sync, self.bot]):
            self.assertTrue(sync_only(changes))

    def test_other_changes_keep_release(self):
        self.assertFalse(sync_only([]))
        for path in ("src/main.rs", "Cargo.lock", ".github/workflows/build.yml",
                     ".github/workflows/trivy-scheduled.yml", "scripts/sync_only.py"):
            with self.subTest(path=path):
                self.assertFalse(sync_only([self.sync, "M\t" + path]))

    def test_first_rollout(self):
        guard = [
            "A\tscripts/sync_only.py", "A\ttests/test_sync_only.py",
            "M\tscripts/check.sh", "M\t.github/workflows/build.yml",
        ]
        self.assertTrue(sync_only([self.sync, self.bot, *guard]))
        self.assertFalse(sync_only(guard))
        self.assertFalse(sync_only([self.sync, *guard, "D\tsrc/main.rs"]))
