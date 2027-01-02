"""Verify the signed extension handoff without contacting GitHub or Mozilla."""
import hashlib
import json
import os
import re
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/prepare-extension.sh"


class ReleaseExtension(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(PATH=os.environ["PATH"], GITHUB_REF="refs/heads/main",
                        GITHUB_SHA="a" * 40, RELEASE_VERSION="1.2.3", GITHUB_OUTPUT="out")
        (self.root / "dist").mkdir()
        (self.root / "assets").mkdir()

    def prepare(self):
        script = """
        gh() {
            case "$2" in
                view) cat draft.json ;;
                download) cp assets/* dist/ ;;
                *) exit 2 ;;
            esac
        }
        source "$1"
        """
        return subprocess.run(["bash", "-c", script, "test", SCRIPT], cwd=self.root,
                              env=self.env, capture_output=True)

    def test_optional_extension_absent(self):
        self.assertEqual(self.prepare().returncode, 0)
        self.assertFalse((self.root / "out").exists())

    def test_official_release_requires_both_signing_parameters(self):
        self.env["GITHUB_REPOSITORY"] = "skyarse/Disassembly-downloads"
        for issuer, secret in [("", ""), ("fixture", ""), ("", "fixture")]:
            with self.subTest(issuer=issuer, secret=secret):
                self.env.update(AMO_JWT_ISSUER=issuer, AMO_JWT_SECRET=secret)
                result = self.prepare()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b"Firefox signing credentials", result.stderr)
                self.assertFalse((self.root / "out").exists())

    def test_already_published_release_needs_no_signing_parameters(self):
        self.env["GITHUB_REPOSITORY"] = "skyarse/Disassembly-downloads"
        (self.root / "draft.json").write_text(json.dumps({"isDraft": False}))
        self.assertEqual(self.prepare().returncode, 0)
        self.assertFalse((self.root / "out").exists())

    def test_draft_reuse_requires_matching_update_hash(self):
        self.env["GITHUB_REPOSITORY"] = "skyarse/Disassembly-downloads"
        name = "downloads-triage-firefox.xpi"
        (self.root / "draft.json").write_text(json.dumps({
            "isDraft": True, "targetCommitish": self.env["GITHUB_SHA"], "assets": [{"name": name}]
        }))
        payload = self.root / "assets" / name
        payload.write_bytes(b"signed")
        digest = hashlib.sha256(payload.read_bytes()).hexdigest()
        (payload.parent / "updates.json").write_text(json.dumps({"addons": {
            "download-origins@downloads-triage.skyarse.net": {
                "updates": [{"update_hash": f"sha256:{digest}"}]
            }
        }}))
        payload.write_bytes(b"changed")
        self.assertNotEqual(self.prepare().returncode, 0)
        self.assertFalse((self.root / "out").exists())
        payload.write_bytes(b"signed")
        result = self.prepare()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.root / "out").read_text().strip(),
                         "artifact=downloads-triage-xpi-" + self.env["GITHUB_SHA"])

    def test_trivy_workflow_and_publication_guard_share_the_same_revision(self):
        workflow = (SCRIPT.parents[1] / ".github/workflows/build.yml").read_text()
        pins = re.findall(r"skyarse/ci-workflows/\.github/(?:workflows/trivy\.yml|actions/trivy)@([a-f0-9]{40})", workflow)
        self.assertEqual(len(pins), 2)
        self.assertEqual(pins[0], pins[1], "Update the scanner and publisher together")
