import hashlib
import json
import os
import pathlib
import urllib.request

PINNED_SHA256 = {
    "linuxdeploy-x86_64.AppImage": "c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d",
    "linuxdeploy-plugin-qt-x86_64.AppImage": "cfc1055b2b9dbc08412b579f20990b7b41a17b61beaa5847dc9477c96c9e9617",
}

tools = pathlib.Path("tools")
records = {}
for repository, tag, name in [
    ("linuxdeploy/linuxdeploy", "1-alpha-20251107-1", "linuxdeploy-x86_64.AppImage"),
    ("linuxdeploy/linuxdeploy-plugin-qt", "continuous", "linuxdeploy-plugin-qt-x86_64.AppImage"),
]:
    headers = {"Accept": "application/vnd.github+json", "User-Agent": "downloads-triage-build"}
    if os.environ.get("GH_TOKEN"):
        headers["Authorization"] = "Bearer " + os.environ["GH_TOKEN"]
    request = urllib.request.Request(
        f"https://api.github.com/repos/{repository}/releases/tags/{tag}",
        headers=headers,
    )
    with urllib.request.urlopen(request) as response:
        release = json.load(response)
    asset = next(asset for asset in release["assets"] if asset["name"] == name)
    with urllib.request.urlopen(asset["browser_download_url"]) as response:
        content = response.read()
    digest = hashlib.sha256(content).hexdigest()
    expected_digest = asset.get("digest")
    if not expected_digest:
        raise RuntimeError(f"Missing release digest for {name}")
    if expected_digest != "sha256:" + digest:
        raise RuntimeError(f"Digest mismatch for {name}")
    pinned = PINNED_SHA256[name]
    if digest != pinned:
        raise RuntimeError(
            f"Pinned SHA-256 mismatch for {name}: expected {pinned}, got {digest}"
        )
    (tools / name).write_bytes(content)
    records[name] = {"url": asset["browser_download_url"], "sha256": digest, "asset_id": asset["id"]}
pathlib.Path("dist/BUILD_TOOLS.json").write_text(json.dumps(records, indent=2) + "\n")
