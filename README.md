# SortBox

Local desktop application for reviewing and sorting downloaded files on Fedora KDE Plasma (Wayland). Built with a Rust engine and a Qt 6 / QML interface via CXX-Qt; runs completely offline with JSON settings and a SQLite history journal.

![Downloads queue in the application](docs/screenshot.png)

*Preview capture from a verification build with sample files.*

## Quick Start

### Flatpak (Skyarse Apps)

Recommended for automatic updates in Discover. Open [Disassembly-downloads.flatpakref](https://skyarse.github.io/flatpak-repo/Disassembly-downloads.flatpakref) (or add the [Skyarse Apps](https://skyarse.github.io/flatpak-repo/) repository) in Discover, or install from the terminal:

```bash
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak remote-add --user --if-not-exists skyarse https://skyarse.github.io/flatpak-repo/Skyarse.flatpakrepo
flatpak install --user skyarse net.skyarse.DownloadsTriage//stable
```

Alternatively, download the standalone `Downloads-Triage-<version>-x86_64.flatpak` bundle and `SHA256SUMS` from [GitHub Releases](https://github.com/skyarse/Disassembly-downloads/releases/latest) (or test builds from `dev` in [GitHub Actions](https://github.com/skyarse/Disassembly-downloads/actions)):

```bash
sha256sum --check --ignore-missing SHA256SUMS
flatpak install --user Downloads-Triage-<version>-x86_64.flatpak
flatpak run net.skyarse.DownloadsTriage
```

### AppImage

1. Download `Downloads-Triage-x86_64.AppImage` from [GitHub Releases](https://github.com/skyarse/Disassembly-downloads/releases/latest).
2. Make it executable in file properties (or `chmod +x Downloads-Triage-x86_64.AppImage`) and run it.
3. Choose a watched downloads folder on first launch. Files are previewed first without moving anything.

For automatic updates on Linux, add the AppImage to [Gear Lever](https://github.com/mijorus/gearlever). Stable AppImages embed zsync update metadata (`Downloads-Triage-x86_64.AppImage.zsync`). Checksums (`SHA256SUMS`), the source commit, `Cargo.lock`, and packaging tool provenance (`BUILD_TOOLS.json`) are attached to each release. Development builds from `dev` are available in [GitHub Actions](https://github.com/skyarse/Disassembly-downloads/actions).

## Features

- **Manual and automatic sorting:** Starts in manual mode and previews matching files before enabling automatic sorting. Rules with the **Move** action run every 15 seconds after a 60-second stability wait; **Suggest** rules and unmatched files remain in the queue.
- **Rules, exclusions, and categories:** Combine compound extensions (such as `tar.gz`, `tar.xz`), glob filename patterns, and download source domains. Exclusions take priority, followed by the first matching active rule.
- **Multiple watched folders and cross-drive transfers:** Watch several top-level folders with per-folder auto-sort and **New files only** backlog protection. Categories can point to subfolders or existing directories on other drives, bound by persistent filesystem volume IDs.
- **Safe transfers and undo:** Verifies file metadata and SHA-256 before moving, uses atomic `renameat2(RENAME_NOREPLACE)` to prevent overwrites, appends `(2)` on name collisions (preserving compound extensions), records intent in SQLite for crash recovery, and supports undoing individual files, bundles, or entire runs.
- **Queue triage and Trash:** Search, sort, and multi-select pending files, inspect planned numeric renames inline, reveal or open files directly from Queue and History cards, assign categories, defer items (with deferred count), search for content duplicates by SHA-256, or move ready files (and companion subtitles) to the system Trash with a confirmation dialog.
- **Series seasons and bundles:** Groups matching subtitles with video files, sorts episodes into season folders (`S02E03`, `S1E2`, `2x05`, `Season 2`, `2 сезон`, `(второй сезон)` → `Season 02` / `Сезон 02`), and supports explicit folder or multi-file bundles.
- **System tray and autostart:** Closing an idle window unloads the UI process while background sorting continues in the tray. Login autostart updates its AppImage path automatically on launch.
- **Languages and themes:** English and Russian interface with `System` auto-detection (English fallback) and `System`, `Light`, and `Dark` themes, all switching without restarting.

## Browser Extension and Dolphin Integration

Open **Settings → Download sources**, enable browser integration, and click **Open extensions folder**:

- **Chrome / Chromium:** Open `chrome://extensions`, enable **Developer mode**, click **Load unpacked**, and select the `chromium` folder.
- **Firefox (permanent install with automatic updates):** Download `downloads-triage-firefox.xpi` from the latest [GitHub Release](https://github.com/skyarse/Disassembly-downloads/releases/latest) and drag it into Firefox (or open `about:addons` → gear icon → **Install Add-on From File…**). Future releases update automatically via `updates.json`. For local development, you can still load `firefox/manifest.json` temporarily in `about:debugging#/runtime/this-firefox`.

What it provides (all stored locally; private/incognito downloads are ignored):

- **Browser → Dolphin:** Click the extension icon on any tab (including the new-tab page) in Firefox, Chrome, Chromium, Brave, Vivaldi, Edge, LibreWolf, Floorp, or Zen (host or Flatpak) to see downloads from the current page and **Recent downloads** across sites, filter by name, folder, or site, hide entries (`×`) or restore hidden ones, open the original page (`↗`), jump into the app, and reveal files with **In Dolphin** via `org.freedesktop.FileManager1.ShowItems` even after SortBox moves them to another folder or drive.
- **Dolphin → Browser & KDE xattr:** Right-click any tracked file in Dolphin and choose **Open Download Page** or **Open File Download Link**. SortBox also writes `user.xdg.origin.url` / `user.xdg.referrer.url` extended attributes so download origins remain visible in Dolphin's Information panel and survive manual moves.
- **Numeric download renaming:** Optionally rename files with numeric IDs (such as `_133337474.mp4`) from the saved source page title when sorting (and automatically on completion in automatic mode). On AnimeVost mirrors (`animevost.org` / `*.vost.pw`), a local content script detects the season and episode (including `frame5.php` HD download links) and formats names as `Title — 4 сезон 01 серия.mp4`.
- **In-app source visibility & local IPC daemon:** The queue displays the download source host with a button to open the original page, and sorting rules/exclusions can filter by source domain. While the app runs in the tray, a local Unix IPC socket handles browser requests instantly (avoiding AppImage extraction overhead in Flatpak Firefox) and raises the existing window on relaunch.

When you move the AppImage, launching the moved AppImage repairs the browser bridge and autostart entries automatically. If needed, click **Repair browser connection** in Settings. To package extensions (or sign an unlisted Firefox `.xpi` when `AMO_JWT_ISSUER`/`AMO_JWT_SECRET` and `web-ext` are available), run `scripts/package-extension.sh`.

## Settings and Data Paths

SortBox keeps the existing Flatpak ID, release filenames, browser extension IDs, and `downloads-triage` data paths for compatibility. When updating the same installation, leave the settings and history in place.

- Settings: `$XDG_CONFIG_HOME/downloads-triage/settings.json` (typically `~/.config/downloads-triage/settings.json`).
- History journal: `$XDG_DATA_HOME/downloads-triage/history.sqlite3` (typically `~/.local/share/downloads-triage/history.sqlite3`).
- Download origins database: `$XDG_DATA_HOME/downloads-triage/download-origins.sqlite3`.
- Settings export requires a new filename and never overwrites existing files. Import validates the JSON before replacing settings and resets sorting to manual mode.
- To back up history, quit the app from the tray and copy the entire data directory.

## Interrupted transfers and disconnected drives

The `dev` build checks the contents of a cross-drive copy before removing the original. If the check fails, inspect both paths in History, including any hidden `.part` file or folder, before retrying. Keep both versions until you have verified which files you need. A drive that cannot safely rename files without overwriting an existing name will stop the transfer.

If a watched folder is replaced while a drive is disconnected, SortBox pauses that folder and keeps its deferred and restored items. Reconnect the original drive to resume. To intentionally watch a different folder at the same path, remove the old folder from Settings and save before adding the replacement. For the main folder, select a different folder and save first.

## License

Licensed under [GPL-3.0-only](LICENSE). CXX-Qt is licensed under MIT / Apache-2.0, and Qt is licensed under the terms of its respective modules. Bundled third-party license notices are included inside the AppImage.
