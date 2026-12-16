# Downloads Triage

Local desktop application for reviewing and sorting downloaded files on Fedora KDE Plasma (Wayland). Built with a Rust engine and a Qt 6 / QML interface via CXX-Qt; runs completely offline with JSON settings and a SQLite history journal.

![Downloads queue in the application](docs/screenshot.png)

*Preview capture from a verification build with sample files.*

## Quick Start (AppImage)

1. Download `Downloads-Triage-x86_64.AppImage` from [GitHub Releases](https://github.com/skyarse/Disassembly-downloads/releases/latest).
2. Make it executable in file properties (or `chmod +x Downloads-Triage-x86_64.AppImage`) and run it.
3. Choose a watched downloads folder on first launch. Files are previewed first without moving anything.

For automatic updates on Linux, add the AppImage to [Gear Lever](https://github.com/mijorus/gearlever). Stable AppImages embed zsync update metadata (`Downloads-Triage-x86_64.AppImage.zsync`). Checksums (`SHA256SUMS`), the source commit, `Cargo.lock`, and packaging tool provenance (`BUILD_TOOLS.json`) are attached to each release. Development builds from `dev` are available in [GitHub Actions](https://github.com/skyarse/Disassembly-downloads/actions).

## Features

- **Manual and automatic sorting:** Starts in manual mode and previews matching files before enabling automatic sorting. Rules with the **Move** action run every 15 seconds after a 60-second stability wait; **Suggest** rules and unmatched files remain in the queue.
- **Rules, exclusions, and categories:** Combine compound extensions (such as `tar.gz`, `tar.xz`), glob filename patterns, and download source domains. Exclusions take priority, followed by the first matching active rule.
- **Multiple watched folders and cross-drive transfers:** Watch several top-level folders with per-folder auto-sort and **New files only** backlog protection. Categories can point to subfolders or existing directories on other drives, bound by persistent filesystem volume IDs.
- **Safe transfers and undo:** Verifies file metadata and SHA-256 before moving, uses atomic `renameat2(RENAME_NOREPLACE)` to prevent overwrites, appends `(2)` on name collisions (preserving compound extensions), records intent in SQLite for crash recovery, and supports undoing individual files, bundles, or entire runs.
- **Queue triage and Trash:** Review pending files, assign categories, defer items, search for content duplicates by SHA-256, or move ready files (and companion subtitles) to the system Trash with a confirmation dialog.
- **Series seasons and bundles:** Groups matching subtitles with video files, sorts episodes into season folders (`S02E03`, `S1E2`, or `2x05` → `Season 02` / `Сезон 02`), and supports explicit folder or multi-file bundles.
- **System tray and autostart:** Closing an idle window unloads the UI process while background sorting continues in the tray. Login autostart updates its AppImage path automatically on launch.
- **Languages and themes:** English and Russian interface with `System` auto-detection (English fallback) and `System`, `Light`, and `Dark` themes, all switching without restarting.

## Browser Extension and Dolphin Integration

Open **Settings → Download sources**, enable browser integration, and click **Open extensions folder**:

- **Chrome / Chromium:** Open `chrome://extensions`, enable **Developer mode**, click **Load unpacked**, and select the `chromium` folder.
- **Firefox:** Open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on**, and select `manifest.json` from the `firefox` folder. Temporary add-ons last until Firefox restarts; permanent installation requires Mozilla signing.

What it provides (all stored locally; private/incognito downloads are ignored):

- **Browser → Dolphin:** Click the extension icon on any tab (including the new-tab page) in Firefox, Chrome, or Chromium to see downloads from the current page and **Recent downloads** across sites, filter by name or folder, hide entries (`×`) or restore hidden ones, open the original page (`↗`), and reveal files with **In Dolphin** even after Downloads Triage has moved them to another folder or drive.
- **Dolphin → Browser:** Right-click any tracked file in Dolphin and choose **Open Download Page** or **Open File Download Link**. Tracked files are still recognized after renaming or moving to another drive.
- **Numeric download renaming:** Optionally rename files with numeric IDs (such as `_133337474.mp4`) from the saved source page title when sorting (and automatically on completion in automatic mode). On AnimeVost mirrors (`animevost.org` / `*.vost.pw`), a local content script also detects the selected episode title.
- **In-app source visibility:** The queue displays the download source host with a button to open the original page, and sorting rules can filter by source domain.

When you move the AppImage, launching the moved AppImage repairs the browser bridge and autostart entries automatically. The generated native messaging bridge also handles sandboxed Flatpak Firefox environments without FUSE via `APPIMAGE_EXTRACT_AND_RUN=1` (when Firefox has host home access). If needed, click **Repair browser connection** in Settings.

## Settings and Data Paths

- Settings: `$XDG_CONFIG_HOME/downloads-triage/settings.json` (typically `~/.config/downloads-triage/settings.json`).
- History journal: `$XDG_DATA_HOME/downloads-triage/history.sqlite3` (typically `~/.local/share/downloads-triage/history.sqlite3`).
- Download origins database: `$XDG_DATA_HOME/downloads-triage/download-origins.sqlite3`.
- Settings export requires a new filename and never overwrites existing files. Import validates the JSON before replacing settings and resets sorting to manual mode.
- To back up history, quit the app from the tray and copy the entire data directory.

## License

Licensed under [GPL-3.0-only](LICENSE). CXX-Qt is licensed under MIT / Apache-2.0, and Qt is licensed under the terms of its respective modules. Bundled third-party license notices are included inside the AppImage.
