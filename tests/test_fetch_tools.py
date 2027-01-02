"""Check the AppImage tool download policy without using the network."""
import hashlib
import io
import json
from pathlib import Path
import runpy
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/fetch-tools.py"


class FetchTools(unittest.TestCase):
    def test_linuxdeploy_uses_a_versioned_release_and_rejects_replaced_bytes(self):
        content = b"unexpected build"
        asset = {
            "id": 1,
            "name": "linuxdeploy-x86_64.AppImage",
            "browser_download_url": "https://example.org/linuxdeploy",
            "digest": "sha256:" + hashlib.sha256(content).hexdigest(),
        }
        metadata = json.dumps({"assets": [asset]}).encode()
        with patch("urllib.request.urlopen", side_effect=[io.BytesIO(metadata), io.BytesIO(content)]) as fetch:
            with self.assertRaisesRegex(RuntimeError, "Pinned SHA-256 mismatch"):
                runpy.run_path(str(SCRIPT))
        request = fetch.call_args_list[0].args[0]
        self.assertRegex(request.full_url, r"/linuxdeploy/linuxdeploy/releases/tags/\d[^/]*$")
