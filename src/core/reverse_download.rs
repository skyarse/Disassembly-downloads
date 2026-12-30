use super::{bytes, download_origin, from_bytes, host_command, Snapshot, Stamp};
use anyhow::{ensure, Context, Result};
use cxx_qt_lib::QUrl;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidate {
    path: PathBuf,
    url: String,
}

struct Origin {
    id: i64,
    page: String,
    url: String,
    snapshot: Snapshot,
    path: Option<PathBuf>,
}

#[derive(Serialize)]
struct Entry {
    id: i64,
    name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    folder: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    page: String,
    available: bool,
}

#[derive(Serialize)]
pub(crate) struct PageDownloads {
    files: Vec<Entry>,
    recent: Vec<Entry>,
    hidden_count: usize,
    #[serde(skip_serializing_if = "super::is_false")]
    pending: bool,
    legacy_urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy_before: Option<i64>,
}

struct Located {
    id: i64,
    page: String,
    url: String,
    hash: String,
    path: Option<PathBuf>,
    available: bool,
}

struct FileChecks<'a> {
    db: &'a Connection,
    preview: bool,
    deferred: usize,
}

impl<'a> FileChecks<'a> {
    fn new(db: &'a Connection, preview: bool) -> Self {
        Self {
            db,
            preview,
            deferred: 0,
        }
    }

    fn same_file(&mut self, id: i64, path: &Path, expected: &Snapshot) -> bool {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return false;
        };
        let current = Stamp::of(&metadata);
        let saved = &expected.stamp;
        metadata.is_file()
            && current.ino == saved.ino
            && current.size == saved.size
            && current.mtime == saved.mtime
            && current.mtime_ns == saved.mtime_ns
            && (current == *saved || self.verify(id, path, &current, expected))
    }

    // Keep the original download intact. Reuse a content check only while all
    // metadata (including the device, inode and ctime) still matches.
    fn verify(&mut self, id: i64, path: &Path, current: &Stamp, expected: &Snapshot) -> bool {
        let Ok(stamp) = serde_json::to_string(current) else {
            return false;
        };
        if let Ok(hash) = self.db.query_row(
            "SELECT hash FROM download_checks WHERE origin=?1 AND stamp=?2",
            params![id, stamp],
            |row| row.get::<_, String>(0),
        ) {
            return hash == expected.hash;
        }
        if self.preview {
            self.deferred += 1;
            return false;
        }
        let Ok(actual) = Snapshot::read(path) else {
            return false;
        };
        if actual.directory || actual.stamp != *current {
            return false;
        }
        let _ = self.db.execute(
            "INSERT OR REPLACE INTO download_checks(origin,stamp,hash) VALUES(?1,?2,?3)",
            params![id, stamp, actual.hash],
        );
        expected.same_payload(&actual)
    }
}

fn history() -> Result<Option<Connection>> {
    let path = dirs::data_local_dir()
        .context("Не найдена папка данных")?
        .join("downloads-triage/history.sqlite3");
    if !crate::browser_bridge::path_exists(&path)? {
        return Ok(None);
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(2))?;
    Ok(Some(db))
}

fn read_origin_row(row: &rusqlite::Row<'_>) -> Result<Origin> {
    Ok(Origin {
        id: row.get(0)?,
        page: row.get(1)?,
        url: row.get(2)?,
        snapshot: Snapshot {
            hash: row.get(3)?,
            stamp: Stamp {
                dev: row.get::<_, String>(4)?.parse()?,
                ino: row.get::<_, String>(5)?.parse()?,
                size: row.get(6)?,
                mtime: row.get(7)?,
                mtime_ns: row.get(8)?,
                ctime: row.get(9)?,
                ctime_ns: row.get(10)?,
            },
            directory: false,
        },
        path: row.get::<_, Option<Vec<u8>>>(11)?.map(from_bytes),
    })
}

fn animevost_mirror_path(url: &str) -> Option<String> {
    let parsed = QUrl::from(url);
    let host = parsed.host_or_default().to_string().to_ascii_lowercase();
    let is_mirror = host == "animevost.org"
        || host.ends_with(".animevost.org")
        || host == "vost.pw"
        || host.ends_with(".vost.pw");
    if !is_mirror {
        return None;
    }
    let path = parsed.path().to_string();
    path.starts_with("/tip/").then_some(path)
}

const PAGE_SIZE: usize = 200;

fn origin_batch(
    db: &Connection,
    page: &str,
    canonical: &str,
    mirror: &str,
    before: i64,
) -> Result<Vec<Origin>> {
    let mut query = db.prepare_cached(
        "SELECT o.rowid,o.page,o.url,o.hash,o.device,o.inode,o.size,o.mtime,o.ns,o.ctime,o.cns,l.path
         FROM download_origins o LEFT JOIN download_locations l ON l.origin=o.rowid
         WHERE o.rowid<?4
           AND (?1='' OR o.page=?1 OR o.page=?2 OR (?3 != '' AND instr(o.page, ?3) > 0))
           AND NOT EXISTS (SELECT 1 FROM download_hidden h WHERE h.origin=o.rowid)
         ORDER BY o.rowid DESC LIMIT ?5",
    )?;
    let mut rows = query.query(params![page, canonical, mirror, before, PAGE_SIZE])?;
    let mut origins = Vec::new();
    while let Some(row) = rows.next()? {
        origins.push(read_origin_row(row)?);
    }
    Ok(origins)
}

fn origin_by_id(db: &Connection, id: i64) -> Result<Option<Origin>> {
    let mut query = db.prepare(
        "SELECT o.rowid,o.page,o.url,o.hash,o.device,o.inode,o.size,o.mtime,o.ns,o.ctime,o.cns,l.path
         FROM download_origins o LEFT JOIN download_locations l ON l.origin=o.rowid
         WHERE o.rowid=?1",
    )?;
    let mut rows = query.query([id])?;
    match rows.next()? {
        Some(row) => Ok(Some(read_origin_row(row)?)),
        None => Ok(None),
    }
}

type LegacyLocations = HashMap<String, Vec<(PathBuf, Snapshot)>>;

fn legacy_locations(history: &Connection) -> Result<LegacyLocations> {
    let mut query = history.prepare(
        "SELECT CASE state WHEN 'undone' THEN source ELSE destination END,snapshot
         FROM operations WHERE state IN ('moved','undone') ORDER BY id DESC",
    )?;
    let mut rows = query.query([])?;
    let mut locations = LegacyLocations::new();
    while let Some(row) = rows.next()? {
        let encoded: String = row.get(1)?;
        if let Ok(snapshot) = serde_json::from_str::<Snapshot>(&encoded) {
            if !snapshot.directory {
                locations
                    .entry(snapshot.hash.clone())
                    .or_default()
                    .push((from_bytes(row.get(0)?), snapshot));
            }
        }
    }
    Ok(locations)
}

fn follow_transfers(
    query: &mut rusqlite::Statement<'_>,
    path: &mut PathBuf,
    snapshot: &mut Snapshot,
) -> Result<()> {
    let mut last_id = 0i64;
    loop {
        let mut rows = query.query(params![bytes(path), snapshot.hash, last_id])?;
        let mut found = false;
        while let Some(row) = rows.next()? {
            let before: Snapshot = serde_json::from_str(&row.get::<_, String>(2)?)?;
            let matches_before = snapshot.same_content(&before)
                || (!snapshot.directory
                    && !before.directory
                    && snapshot.hash == before.hash
                    && snapshot.stamp.size == before.stamp.size
                    && snapshot.stamp.ino == before.stamp.ino
                    && snapshot.stamp.mtime == before.stamp.mtime
                    && snapshot.stamp.mtime_ns == before.stamp.mtime_ns);
            if matches_before {
                last_id = row.get(0)?;
                *path = from_bytes(row.get(1)?);
                *snapshot = serde_json::from_str(&row.get::<_, String>(3)?)?;
                found = true;
                break;
            }
        }
        if !found {
            return Ok(());
        }
    }
}

fn prepare_transfers(history: Option<&Connection>) -> Result<Option<rusqlite::Statement<'_>>> {
    let Some(history) = history else {
        return Ok(None);
    };
    let exists = history.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='origin_transfers')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !exists {
        return Ok(None);
    }
    Ok(Some(history.prepare(
        "SELECT id,destination,before,after FROM origin_transfers
         WHERE source=?1 AND hash=?2 AND id>?3 ORDER BY id",
    )?))
}

// Older versions recorded only the folder itself in operations. Load the
// mapping once per list, and only if an individual lookup actually fails.
type FolderMoves = HashMap<PathBuf, Vec<(PathBuf, u64)>>;

fn folder_moves(history: &Connection) -> Result<FolderMoves> {
    let mut moves = FolderMoves::new();
    if !history.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='operations')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(moves);
    }
    let mut query = history.prepare(
        "SELECT source,destination,state,snapshot FROM operations
         WHERE state IN ('moved','undone')
           AND CASE WHEN json_valid(snapshot) THEN json_extract(snapshot,'$.directory') END
         ORDER BY id DESC",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let Ok(current) = serde_json::from_str::<Snapshot>(&row.get::<_, String>(3)?) else {
            continue;
        };
        let source = from_bytes(row.get(0)?);
        let destination = from_bytes(row.get(1)?);
        if row.get::<_, String>(2)? == "undone" {
            // The original path can have a new inode after a cross-disk undo.
            moves
                .entry(source.clone())
                .or_default()
                .push((source.clone(), current.stamp.ino));
            moves
                .entry(destination)
                .or_default()
                .push((source, current.stamp.ino));
        } else {
            moves
                .entry(source)
                .or_default()
                .push((destination, current.stamp.ino));
        }
    }
    Ok(moves)
}

fn moved_member(
    moves: &FolderMoves,
    path: &Path,
    snapshot: &Snapshot,
    id: i64,
    checks: &mut FileChecks<'_>,
) -> Option<PathBuf> {
    let mut found = None;
    for ancestor in path.ancestors().skip(1) {
        let Some(targets) = moves.get(ancestor) else {
            continue;
        };
        for (root, inode) in targets {
            if !fs::symlink_metadata(root).is_ok_and(|m| m.is_dir() && Stamp::of(&m).ino == *inode)
            {
                continue;
            }
            let candidate = root.join(path.strip_prefix(ancestor).ok()?);
            let Ok(meta) = fs::symlink_metadata(&candidate) else {
                continue;
            };
            if meta.is_file()
                && meta.len() == snapshot.stamp.size
                && candidate.canonicalize().is_ok_and(|path| path == candidate)
                && checks.verify(id, &candidate, &Stamp::of(&meta), snapshot)
            {
                if found.as_ref().is_some_and(|other| other != &candidate) {
                    return None;
                }
                found = Some(candidate);
            }
        }
    }
    found
}

struct LocationLookup<'a> {
    history: Option<&'a Connection>,
    transfers: Option<rusqlite::Statement<'a>>,
    folders: Option<FolderMoves>,
    legacy: Option<LegacyLocations>,
}

impl<'a> LocationLookup<'a> {
    fn new(history: Option<&'a Connection>) -> Result<Self> {
        Ok(Self {
            history,
            transfers: prepare_transfers(history)?,
            folders: None,
            legacy: None,
        })
    }

    fn legacy_path(
        &mut self,
        checks: &mut FileChecks<'_>,
        origin: &Origin,
        candidates: &[Candidate],
    ) -> Result<Option<PathBuf>> {
        for item in candidates {
            if item.path.is_absolute() && item.url == origin.url {
                if let Ok(actual) = item.path.canonicalize() {
                    if checks.same_file(origin.id, &actual, &origin.snapshot) {
                        return Ok(Some(actual));
                    }
                }
            }
        }
        let Some(history) = self.history else {
            return Ok(None);
        };
        if self.legacy.is_none() {
            self.legacy = Some(legacy_locations(history)?);
        }
        Ok(self
            .legacy
            .as_ref()
            .and_then(|index| index.get(&origin.snapshot.hash))
            .and_then(|rows| {
                rows.iter()
                    .find(|(_, snapshot)| origin.snapshot.same_content(snapshot))
            })
            .map(|(path, _)| path.clone()))
    }

    fn locate(
        &mut self,
        checks: &mut FileChecks<'_>,
        mut origin: Origin,
        candidates: &[Candidate],
    ) -> Result<Located> {
        let deferred = checks.deferred;
        if origin.path.is_none() {
            origin.path = self.legacy_path(checks, &origin, candidates)?;
            if let Some(path) = origin.path.as_ref().filter(|_| deferred == checks.deferred) {
                checks.db.execute(
                    "INSERT OR IGNORE INTO download_locations(origin,path) VALUES(?1,?2)",
                    params![origin.id, bytes(path)],
                )?;
            }
        }
        let mut snapshot = origin.snapshot;
        let mut available = false;
        if let Some(path) = origin.path.as_mut() {
            available = checks.same_file(origin.id, path, &snapshot);
            if !available && checks.deferred == deferred {
                if let Some(query) = self.transfers.as_mut() {
                    follow_transfers(query, path, &mut snapshot)?;
                    available = checks.same_file(origin.id, path, &snapshot);
                }
            }
            if !available && checks.deferred == deferred {
                if let Some(history) = self.history {
                    if self.folders.is_none() {
                        self.folders = Some(folder_moves(history)?);
                    }
                    if let Some(member) = self
                        .folders
                        .as_ref()
                        .and_then(|moves| moved_member(moves, path, &snapshot, origin.id, checks))
                    {
                        *path = member;
                        available = true;
                    }
                }
            }
        }
        Ok(Located {
            id: origin.id,
            page: download_origin::web_url(&origin.page),
            url: origin.url,
            hash: snapshot.hash,
            path: origin.path,
            available: available && deferred == checks.deferred,
        })
    }
}

fn locate_origins(
    db: &Connection,
    history: Option<&Connection>,
    origins: Vec<Origin>,
    candidates: &[Candidate],
) -> Result<Vec<Located>> {
    let mut lookup = LocationLookup::new(history)?;
    let mut checks = FileChecks::new(db, false);
    origins
        .into_iter()
        .map(|origin| lookup.locate(&mut checks, origin, candidates))
        .collect()
}

fn locate_list(
    checks: &mut FileChecks<'_>,
    history: Option<&Connection>,
    page: &str,
    candidates: &[Candidate],
    limit: usize,
    legacy_before: Option<i64>,
) -> Result<Vec<Located>> {
    let recent = page.is_empty();
    let canonical = download_origin::page_url(page);
    let mirror = animevost_mirror_path(&canonical);
    let mut before = legacy_before.unwrap_or(i64::MAX);
    let mut lookup = LocationLookup::new(history)?;
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut missing = 0;
    let mut unresolved = HashSet::new();
    while seen.len() < limit && (legacy_before.is_none() || unresolved.len() < PAGE_SIZE) {
        let mut batch = origin_batch(
            checks.db,
            page,
            &canonical,
            mirror.as_deref().unwrap_or(""),
            before,
        )?;
        let Some(last) = batch.last() else {
            break;
        };
        before = last.id;
        let done = batch.len() < PAGE_SIZE;
        if let Some(expected) = &mirror {
            batch.retain(|origin| animevost_mirror_path(&origin.page).as_ref() == Some(expected));
        }
        for origin in batch {
            if legacy_before.is_some() && origin.path.is_some() {
                continue;
            }
            let item = lookup.locate(checks, origin, candidates)?;
            if item.available {
                let key = (
                    item.path.clone(),
                    (!recent).then(|| (item.url.clone(), item.hash.clone())),
                );
                if seen.insert(key) {
                    result.push(item);
                    if seen.len() == limit {
                        break;
                    }
                }
            } else if !recent && item.path.is_none() {
                // Older downloads need a browser lookup. Missing paths in newer
                // records must not consume the URL budget for this request.
                if unresolved.len() < PAGE_SIZE && unresolved.insert(item.url.clone()) {
                    result.push(item);
                }
            } else if !recent && missing < PAGE_SIZE {
                missing += 1;
                result.push(item);
            }
        }
        if done {
            break;
        }
    }
    Ok(result)
}

fn to_entry(file: Located) -> Entry {
    let name = file
        .path
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .or_else(|| {
            QUrl::from(file.url.as_str())
                .path()
                .to_string()
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            crate::i18n::text(crate::i18n::configured_language(), "origin.fallback_name")
        });
    let folder = file
        .path
        .as_ref()
        .and_then(|path| path.parent())
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Entry {
        id: file.id,
        name,
        folder,
        page: file.page,
        available: file.available,
    }
}

fn require_enabled() -> Result<()> {
    let lang = crate::i18n::configured_language();
    ensure!(
        download_origin::enabled(),
        "{}",
        crate::i18n::text(lang, "err.origins_disabled")
    );
    Ok(())
}

fn hidden_count(db: &Connection) -> Result<usize> {
    Ok(db.query_row("SELECT count(*) FROM download_hidden", [], |row| row.get(0))?)
}

fn legacy_page(located: &[Located]) -> (Vec<String>, Option<i64>) {
    let mut urls = Vec::new();
    let mut remaining = crate::browser_bridge::MAX_RESPONSE_SIZE / 4;
    let mut last = None;
    for entry in located.iter().filter(|file| file.path.is_none()) {
        // Leave room for the visible downloads. URLs contain no control
        // characters, so JSON escaping can at most double their byte length.
        let cost = entry.url.len() * 2 + 3;
        if cost > remaining && !urls.is_empty() {
            return (urls, last);
        }
        remaining = remaining.saturating_sub(cost);
        urls.push(entry.url.clone());
        last = Some(entry.id);
        if urls.len() == PAGE_SIZE {
            return (urls, last);
        }
    }
    (urls, None)
}

impl PageDownloads {
    fn fit_response(mut self) -> Result<Self> {
        // Long, repeated page URLs can outweigh the whole file list. Prefer
        // retaining all rows and spend the remaining space on recent links.
        let mut size = serde_json::to_vec(&self)?.len() + 128;
        for entry in self
            .files
            .iter_mut()
            .rev()
            .chain(self.recent.iter_mut().rev())
        {
            if size <= crate::browser_bridge::MAX_RESPONSE_SIZE {
                break;
            }
            size -= entry.page.len();
            entry.page.clear();
        }
        Ok(self)
    }
}

pub(crate) fn list(
    page: &str,
    candidates: &[Candidate],
    legacy_before: Option<i64>,
    preview: bool,
) -> Result<PageDownloads> {
    require_enabled()?;
    let db = download_origin::database()?;
    let history = history()?;
    let mut checks = FileChecks::new(&db, preview);
    let clean_page = download_origin::web_url(page);
    let (files, legacy_urls, legacy_before) = if clean_page.is_empty() {
        (Vec::new(), Vec::new(), None)
    } else {
        let located = locate_list(
            &mut checks,
            history.as_ref(),
            &clean_page,
            if legacy_before.is_some() {
                &[]
            } else {
                candidates
            },
            PAGE_SIZE,
            legacy_before,
        )?;
        let (legacy_urls, legacy_before) = legacy_page(&located);
        let files = located
            .into_iter()
            .filter(|file| file.available)
            .map(to_entry)
            .collect();
        (files, legacy_urls, legacy_before)
    };
    let recent = locate_list(&mut checks, history.as_ref(), "", &[], 25, None)?
        .into_iter()
        .map(to_entry)
        .collect();
    let hidden_count = hidden_count(&db)?;
    PageDownloads {
        files,
        recent,
        hidden_count,
        pending: checks.deferred > 0,
        legacy_urls,
        legacy_before,
    }
    .fit_response()
}

fn forget_in(db: &Connection, history: Option<&Connection>, id: i64) -> Result<()> {
    let Some(origin) = origin_by_id(db, id)? else {
        return Ok(());
    };
    // Previous releases made a fresh row for each transfer. Only hide those
    // earlier rows if the journal resolves them to this very same file.
    let mut aliases = vec![id];
    let mut query = db.prepare(
        "SELECT o.rowid,o.page,o.url,o.hash,o.device,o.inode,o.size,o.mtime,o.ns,o.ctime,o.cns,l.path
         FROM download_origins o JOIN download_locations l ON l.origin=o.rowid
         WHERE o.size=?1 AND o.hash=?2 AND o.page=?3 AND o.url=?4 AND o.rowid<>?5",
    )?;
    let mut rows = query.query(params![
        origin.snapshot.stamp.size,
        origin.snapshot.hash,
        origin.page,
        origin.url,
        id,
    ])?;
    let mut candidates = vec![origin];
    while let Some(row) = rows.next()? {
        candidates.push(read_origin_row(row)?);
    }
    if candidates.len() > 1 {
        let mut matches = locate_origins(db, history, candidates, &[])?.into_iter();
        if let Some(selected) = matches.next().filter(|item| item.available) {
            aliases.extend(
                matches
                    .filter(|item| item.available && item.path == selected.path)
                    .map(|item| item.id),
            );
        }
    }
    let tx = db.unchecked_transaction()?;
    for alias in aliases {
        tx.execute(
            "INSERT OR IGNORE INTO download_hidden(origin) VALUES(?1)",
            [alias],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn forget(id: i64) -> Result<()> {
    require_enabled()?;
    forget_in(&download_origin::database()?, history()?.as_ref(), id)
}

fn restore_hidden_in(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM download_hidden", [])?;
    Ok(())
}

pub(crate) fn restore_hidden() -> Result<()> {
    require_enabled()?;
    restore_hidden_in(&download_origin::database()?)
}

fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

fn launch_xdg_open(target: &Path) -> Result<()> {
    let lang = crate::i18n::configured_language();
    let mut command = host_command("xdg-open");
    command
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if crate::browser_bridge::flatpak_app_id().is_some() {
        let status = command
            .status()
            .with_context(|| crate::i18n::text(lang, "err.folder_open_failed"))?;
        ensure!(
            status.success(),
            "{}",
            crate::i18n::text(lang, "err.folder_open_failed")
        );
    } else {
        super::spawn_reaped(&mut command)
            .with_context(|| crate::i18n::text(lang, "err.folder_open_failed"))?;
    }
    Ok(())
}

pub(crate) fn reveal_in_file_manager(path: &Path) -> Result<()> {
    let uri = file_uri(path);
    if host_command("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
            &format!("['{uri}']"),
            "",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
    {
        return Ok(());
    }
    let mut dolphin = host_command("dolphin");
    dolphin
        .args(["--select", "--"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if super::spawn_reaped(&mut dolphin).is_ok() {
        return Ok(());
    }
    let lang = crate::i18n::configured_language();
    let folder = path
        .parent()
        .with_context(|| crate::i18n::text(lang, "err.folder_open_failed"))?;
    launch_xdg_open(folder)
}

pub(crate) fn open_with_default_app(path: &Path) -> Result<()> {
    launch_xdg_open(path)
}

fn resolve_available_path(id: i64) -> Result<Option<PathBuf>> {
    require_enabled()?;
    let db = download_origin::database()?;
    let history = history()?;
    let Some(origin) = origin_by_id(&db, id)? else {
        return Ok(None);
    };
    let located = locate_origins(&db, history.as_ref(), vec![origin], &[])?;
    Ok(located
        .into_iter()
        .find(|file| file.id == id && file.available)
        .and_then(|file| file.path))
}

pub(crate) fn show(_page: &str, id: i64) -> Result<bool> {
    let Some(path) = resolve_available_path(id)? else {
        return Ok(false);
    };
    reveal_in_file_manager(&path)?;
    Ok(true)
}

pub(crate) fn open(_page: &str, id: i64) -> Result<bool> {
    let Some(path) = resolve_available_path(id)? else {
        return Ok(false);
    };
    open_with_default_app(&path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Engine;
    use std::os::unix::fs::MetadataExt;

    const PAGE: &str = "https://example.test/releases?version=1#files";
    const OTHER_PAGE: &str = "https://example.test/releases?version=2#files";

    fn locate(
        db: &Connection,
        history: Option<&Connection>,
        page: &str,
        candidates: &[Candidate],
    ) -> Result<Vec<Located>> {
        locate_list(
            &mut FileChecks::new(db, false),
            history,
            page,
            candidates,
            PAGE_SIZE,
            None,
        )
    }

    fn recent_available(
        db: &Connection,
        history: Option<&Connection>,
        limit: usize,
    ) -> Result<Vec<Located>> {
        locate_list(
            &mut FileChecks::new(db, false),
            history,
            "",
            &[],
            limit,
            None,
        )
    }

    fn add(db: &Connection, path: &Path, page: &str, url: &str, has_path: bool) -> i64 {
        let snapshot = Snapshot::read(path).unwrap();
        let s = snapshot.stamp;
        db.execute(
            "INSERT INTO download_origins VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                s.dev.to_string(),
                s.ino.to_string(),
                s.size,
                s.mtime,
                s.mtime_ns,
                s.ctime,
                s.ctime_ns,
                snapshot.hash,
                page,
                url
            ],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        if has_path {
            db.execute(
                "INSERT INTO download_locations VALUES(?1,?2)",
                params![id, bytes(path)],
            )
            .unwrap();
        }
        id
    }

    #[test]
    fn preview_defers_content_reads_and_invalidates_checks_after_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        let first = temp.path().join("first.zip");
        let second = temp.path().join("second.zip");
        fs::write(&first, b"one").unwrap();
        fs::write(&second, b"two").unwrap();
        let ready = add(&db, &first, PAGE, "https://cdn.test/first", true);
        let pending = add(&db, &second, PAGE, "https://cdn.test/second", true);
        db.execute(
            "UPDATE download_origins SET cns=-1 WHERE rowid=?1",
            [pending],
        )
        .unwrap();
        let preview = || {
            let mut checks = FileChecks::new(&db, true);
            let rows = locate_list(&mut checks, None, "", &[], 25, None).unwrap();
            (
                rows.into_iter().map(|row| row.id).collect::<Vec<_>>(),
                checks.deferred,
            )
        };
        assert_eq!(preview(), (vec![ready], 1));
        assert_eq!(preview(), (vec![ready], 1));
        assert_eq!(recent_available(&db, None, 25).unwrap().len(), 2);
        assert_eq!(preview(), (vec![pending, ready], 0));

        // Even a same-size edit with the old mtime must invalidate the result.
        let modified = fs::metadata(&second).unwrap().modified().unwrap();
        fs::write(&second, b"bad").unwrap();
        fs::File::open(&second)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(preview(), (vec![ready], 1));
        assert_eq!(recent_available(&db, None, 25).unwrap().len(), 1);
        assert_eq!(preview(), (vec![ready], 0));
    }

    #[test]
    fn reusing_a_numeric_name_and_mtime_does_not_transfer_another_files_source() {
        let temp = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        let file = temp.path().join("123456.png");
        let replacement = temp.path().join("new.part");
        fs::write(&file, b"first").unwrap();
        let id = add(&db, &file, PAGE, "https://cdn.test/file", true);
        db.execute("INSERT INTO download_titles VALUES(?1,'Old')", [id])
            .unwrap();
        let original = Snapshot::read(&file).unwrap();
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        assert_eq!(
            download_origin::details_for_file(&db, &file, &original.stamp, || panic!(
                "exact match should not rehash"
            ))
            .unwrap()
            .2,
            "Old"
        );

        let replace = |data: &[u8]| {
            fs::write(&replacement, data).unwrap();
            fs::File::open(&replacement)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            fs::rename(&replacement, &file).unwrap();
            Snapshot::read(&file).unwrap()
        };
        let changed = replace(b"other");
        assert_ne!(original.stamp.ino, changed.stamp.ino);
        assert!(download_origin::origin_for_file(&db, &file, &changed.stamp).is_none());
        assert!(download_origin::title_for_file(&db, &file, &changed).is_none());
        let copy = replace(b"first");
        assert_eq!(
            download_origin::title_for_file(&db, &file, &copy).as_deref(),
            Some("Old")
        );
        assert_eq!(
            download_origin::origin_for_file(&db, &file, &copy.stamp)
                .unwrap()
                .0,
            PAGE
        );
        add(&db, &file, OTHER_PAGE, "https://cdn.test/new", true);
        assert_eq!(
            download_origin::origin_for_file(&db, &file, &copy.stamp)
                .unwrap()
                .0,
            OTHER_PAGE
        );
        assert!(download_origin::title_for_file(&db, &file, &copy).is_none());
    }

    fn check_bundle_downloads(destination: &Path) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("Downloads");
        let source = root.join("Game");
        let target = destination.join("Game");
        fs::create_dir_all(source.join("data")).unwrap();
        let mut engine =
            Engine::open(&temp.path().join("cfg"), &temp.path().join("state")).unwrap();
        let mut config = engine.config.clone();
        config.root = root;
        engine.persist(config).unwrap();
        let db = Connection::open(engine.state_directory.join("download-origins.sqlite3")).unwrap();
        let older = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        download_origin::create_tables(&older).unwrap();
        let files = ["patch.zip", "data/addon.zip"];
        for file in files {
            let item = source.join(file);
            fs::write(&item, file).unwrap();
            for db in [&db, &older] {
                add(
                    db,
                    &item,
                    PAGE,
                    &format!("https://example.test/{file}"),
                    true,
                );
            }
        }
        let check = |folder: &Path, history: &Connection| {
            let expected = files
                .map(|name| folder.join(name))
                .into_iter()
                .collect::<HashSet<_>>();
            for (db, history) in [(&db, None), (&older, Some(history))] {
                let on_page = locate(db, history, PAGE, &[]).unwrap();
                assert_eq!(on_page.len(), 2);
                for item in on_page {
                    assert!(item.available && expected.contains(&item.path.unwrap()));
                }
                let recent = recent_available(db, history, 25).unwrap();
                assert_eq!(recent.len(), 2);
            }
        };
        check(&source, &engine.db);
        engine.command(&serde_json::json!({"op":"add_directory","path":source}).to_string());
        engine
            .scan_at(std::time::Instant::now() + Duration::from_secs(65))
            .unwrap();
        let id = engine.queue[0]["id"].as_str().unwrap().to_owned();
        engine.move_one(&id, destination.to_str().unwrap()).unwrap();
        check(&target, &engine.db);
        let operation = engine.history().unwrap()[0]["id"].as_i64().unwrap();
        engine.undo(operation).unwrap();
        check(&source, &engine.db);
        fs::write(source.join("patch.zip"), "bad!!.zip").unwrap();
        assert_eq!(
            recent_available(&older, Some(&engine.db), 25)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn downloads_follow_folder_moves_and_undo_with_or_without_the_updated_database() {
        let destination = tempfile::tempdir().unwrap();
        check_bundle_downloads(destination.path());
    }

    #[test]
    fn downloads_follow_folder_moves_across_filesystems_and_undo() {
        let destination = crate::core::tests::other_device();
        check_bundle_downloads(destination.path());
    }

    #[test]
    fn hiding_does_not_affect_other_downloads_even_from_the_same_url() {
        let temp = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        let url = "https://cdn.test/file";
        for (name, page) in [("first", PAGE), ("second", PAGE), ("third", OTHER_PAGE)] {
            let file = temp.path().join(name);
            fs::write(&file, b"same").unwrap();
            add(&db, &file, page, url, true);
        }
        forget_in(&db, None, 1).unwrap();
        let visible = recent_available(&db, None, 25).unwrap();
        assert_eq!(visible.len(), 2);
        assert!(visible.iter().all(|item| item.id != 1));
        assert_eq!(hidden_count(&db).unwrap(), 1);
    }

    #[test]
    fn recovery_and_lists_include_older_entries_after_two_hundred_missing_files() {
        let temp = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        let first = temp.path().join("0");
        for index in 0..=PAGE_SIZE {
            let file = temp.path().join(index.to_string());
            fs::write(&file, index.to_string()).unwrap();
            let id = add(&db, &file, PAGE, "https://cdn.test/file", true);
            forget_in(&db, None, id).unwrap();
            if index != 0 {
                fs::remove_file(file).unwrap();
            }
        }
        assert_eq!(hidden_count(&db).unwrap(), PAGE_SIZE + 1);
        assert!(recent_available(&db, None, 25).unwrap().is_empty());
        restore_hidden_in(&db).unwrap();
        assert_eq!(hidden_count(&db).unwrap(), 0);
        let entry = locate(&db, None, PAGE, &[])
            .unwrap()
            .into_iter()
            .find(|item| item.available)
            .unwrap();
        assert_eq!(entry.path, Some(first.clone()));
        let recent = recent_available(&db, None, 25).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].path.as_ref(), Some(&first));

        // The same old entry should also be found when the browser alone
        // still knows the path and recent entries have already disappeared.
        db.execute("DELETE FROM download_locations WHERE origin=1", [])
            .unwrap();
        let missing = locate(&db, None, PAGE, &[]).unwrap();
        assert!(missing
            .iter()
            .any(|entry| entry.id == 1 && entry.path.is_none()));
        let resolved = locate(
            &db,
            None,
            PAGE,
            &[Candidate {
                path: first,
                url: "https://cdn.test/file".into(),
            }],
        )
        .unwrap();
        assert!(resolved
            .iter()
            .any(|entry| entry.id == 1 && entry.available));
    }

    #[test]
    fn long_urls_fit_the_browser_response_without_losing_downloads() {
        let located = (1..=PAGE_SIZE as i64)
            .rev()
            .map(|id| Located {
                id,
                page: format!("https://example.test/{}", "p".repeat(5000)),
                url: format!("https://cdn.test/{id}?{}", "u".repeat(5000)),
                hash: String::new(),
                path: None,
                available: false,
            })
            .collect::<Vec<_>>();
        let (urls, before) = legacy_page(&located);
        assert!(urls.len() < PAGE_SIZE && !urls.is_empty());
        assert_eq!(before, Some(located[urls.len() - 1].id));
        let next = legacy_page(&located[urls.len()..]);
        assert_eq!(next.0[0], located[urls.len()].url);
        let files = located
            .into_iter()
            .map(|mut file| {
                file.path = Some(PathBuf::from(format!("/downloads/{}.bin", file.id)));
                file.available = true;
                to_entry(file)
            })
            .collect();
        let reply = PageDownloads {
            files,
            recent: Vec::new(),
            hidden_count: 0,
            pending: false,
            legacy_urls: urls,
            legacy_before: before,
        }
        .fit_response()
        .unwrap();
        assert_eq!(reply.files.len(), PAGE_SIZE);
        assert!(
            serde_json::to_vec(&reply).unwrap().len() + 128
                <= crate::browser_bridge::MAX_RESPONSE_SIZE
        );
    }

    #[test]
    fn legacy_urls_continue_after_a_page_of_missing_paths() {
        let temp = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        for index in 0..=PAGE_SIZE {
            let path = temp.path().join(index.to_string());
            fs::write(&path, index.to_string()).unwrap();
            add(
                &db,
                &path,
                PAGE,
                &format!("https://cdn.test/{index}"),
                false,
            );
        }
        let (urls, cursor) = legacy_page(&locate(&db, None, PAGE, &[]).unwrap());
        assert_eq!(urls.len(), PAGE_SIZE);
        assert!(cursor.is_some());
        let next = locate_list(
            &mut FileChecks::new(&db, false),
            None,
            PAGE,
            &[],
            PAGE_SIZE,
            cursor,
        )
        .unwrap();
        let (older, cursor) = legacy_page(&next);
        assert_eq!(older, ["https://cdn.test/0"]);
        assert!(cursor.is_none());
        let found = locate(
            &db,
            None,
            PAGE,
            &[Candidate {
                path: temp.path().join("0"),
                url: older[0].clone(),
            }],
        )
        .unwrap();
        assert!(found.iter().any(|entry| entry.id == 1 && entry.available));
    }

    #[test]
    fn page_keeps_both_downloads_and_follows_sorter_across_filesystems_and_undo() {
        let temp = tempfile::tempdir().unwrap();
        let other = crate::core::tests::other_device();
        let first = temp.path().join("first.zip");
        let second = temp.path().join("second.zip");
        let target = other.path().join("first (2).zip");
        let same_name_dir = temp.path().join("other");
        fs::create_dir(&same_name_dir).unwrap();
        let same_name = same_name_dir.join("first.zip");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        fs::write(&same_name, b"first").unwrap();
        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        let id = add(&db, &first, PAGE, "https://cdn.test/first", true);
        let second_id = add(&db, &second, PAGE, "https://cdn.test/second", true);
        let other_id = add(&db, &same_name, OTHER_PAGE, "https://cdn.test/first", true);

        let mut engine =
            Engine::open(&temp.path().join("config"), &temp.path().join("data")).unwrap();
        let snapshot = Snapshot::read(&first).unwrap();
        let device = fs::metadata(other.path()).unwrap().dev();
        assert_ne!(snapshot.stamp.dev, device);
        engine.source_entries(temp.path()).unwrap();
        engine.db.execute("INSERT INTO operations(id,source,destination,snapshot,state) VALUES(1,?1,?2,?3,'planned')",
            params![bytes(&first), bytes(&target), serde_json::to_string(&snapshot).unwrap()]).unwrap();
        engine
            .db
            .execute(
                "INSERT INTO batch_members(operation,batch,group_head,original_device) VALUES(1,1,1,?1)",
                [snapshot.stamp.dev.to_string()],
            )
            .unwrap();
        let after = engine
            .transfer(1, "move", &first, &target, &snapshot, device)
            .unwrap();
        engine
            .finish_transfer(1, &first, &target, &snapshot, &after, "moved", "")
            .unwrap();

        let files = locate(&db, Some(&engine.db), PAGE, &[]).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files
            .iter()
            .find(|file| file.id == id)
            .is_some_and(|file| file.available && file.path.as_deref() == Some(target.as_path())));
        assert!(files
            .iter()
            .find(|file| file.id == second_id)
            .is_some_and(|file| file.available && file.path.as_deref() == Some(second.as_path())));
        let other_files = locate(&db, Some(&engine.db), OTHER_PAGE, &[]).unwrap();
        assert_eq!(other_files[0].id, other_id);
        assert_eq!(other_files[0].path.as_deref(), Some(same_name.as_path()));

        engine.undo(1).unwrap();
        let files = locate(&db, Some(&engine.db), PAGE, &[]).unwrap();
        assert!(files
            .iter()
            .find(|file| file.id == id)
            .is_some_and(|file| file.available && file.path.as_deref() == Some(first.as_path())));
        fs::remove_file(&first).unwrap();
        fs::write(&first, b"replacement").unwrap();
        let files = locate(&db, Some(&engine.db), PAGE, &[]).unwrap();
        assert!(files
            .iter()
            .find(|file| file.id == id)
            .is_some_and(|file| !file.available));
    }

    #[test]
    fn legacy_paths_are_recovered_from_browser_history_and_old_moves() {
        let temp = tempfile::tempdir().unwrap();
        let previous = temp.path().join("previous.zip");
        let sorted = temp.path().join("sorted.zip");
        fs::write(&previous, b"historic").unwrap();
        fs::write(&sorted, b"sorted").unwrap();
        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        let previous_url = "https://cdn.test/previous";
        let previous_id = add(&db, &previous, PAGE, previous_url, false);
        let sorted_id = add(&db, &sorted, PAGE, "https://cdn.test/sorted", false);

        let history = Connection::open_in_memory().unwrap();
        history.execute("CREATE TABLE operations(id INTEGER,source BLOB,destination BLOB,snapshot TEXT,state TEXT)", []).unwrap();
        history
            .execute(
                "INSERT INTO operations VALUES(1,?1,?2,?3,'moved')",
                params![
                    bytes(&temp.path().join("old.zip")),
                    bytes(&sorted),
                    serde_json::to_string(&Snapshot::read(&sorted).unwrap()).unwrap()
                ],
            )
            .unwrap();
        let files = locate(
            &db,
            Some(&history),
            PAGE,
            &[Candidate {
                path: previous.clone(),
                url: previous_url.into(),
            }],
        )
        .unwrap();
        assert!(
            files
                .iter()
                .find(|file| file.id == previous_id)
                .is_some_and(
                    |file| file.available && file.path.as_deref() == Some(previous.as_path())
                )
        );
        assert!(files
            .iter()
            .find(|file| file.id == sorted_id)
            .is_some_and(|file| file.available && file.path.as_deref() == Some(sorted.as_path())));
        fs::remove_file(&previous).unwrap();
        let files = locate(&db, Some(&history), PAGE, &[]).unwrap();
        assert!(files
            .iter()
            .find(|file| file.id == previous_id)
            .is_some_and(
                |file| !file.available && file.path.as_deref() == Some(previous.as_path())
            ));
    }

    #[test]
    fn fragment_in_page_url_matches_referrer_and_survives_dev_change() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("release.tar.gz");
        fs::write(&file, b"archive payload").unwrap();
        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        let snapshot = Snapshot::read(&file).unwrap();
        let s = snapshot.stamp;
        db.execute(
            "INSERT INTO download_origins VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                (s.dev.wrapping_add(1)).to_string(),
                s.ino.to_string(),
                s.size,
                s.mtime,
                s.mtime_ns,
                s.ctime,
                s.ctime_ns,
                snapshot.hash,
                "https://example.test/releases?version=1",
                "https://cdn.test/release.tar.gz"
            ],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO download_locations VALUES(?1,?2)",
            params![id, bytes(&file)],
        )
        .unwrap();
        let page = "https://example.test/releases?version=1#assets";
        let files = locate(&db, None, page, &[]).unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].available);
    }

    #[test]
    fn recent_downloads_track_moved_files_and_hide_deleted_entries() {
        let temp = tempfile::tempdir().unwrap();
        let videos = temp.path().join("Видео");
        fs::create_dir(&videos).unwrap();
        let original = temp.path().join("episode.mp4");
        let moved = videos.join("episode.mp4");
        let deleted = temp.path().join("gone.zip");
        fs::write(&original, b"episode data").unwrap();
        fs::write(&deleted, b"temp zip").unwrap();

        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        let episode_id = add(
            &db,
            &original,
            "https://v14.vost.pw/tip/tv/4056.html",
            "https://cdn.vost.pw/episode.mp4",
            true,
        );
        let _deleted_id = add(&db, &deleted, PAGE, "https://cdn.test/gone.zip", true);

        let before = Snapshot::read(&original).unwrap();
        fs::rename(&original, &moved).unwrap();
        let after = Snapshot::read(&moved).unwrap();
        let history = Connection::open_in_memory().unwrap();
        history
            .execute(
                "CREATE TABLE origin_transfers(id INTEGER PRIMARY KEY AUTOINCREMENT,source BLOB,destination BLOB,hash TEXT,before TEXT,after TEXT)",
                [],
            )
            .unwrap();
        history
            .execute(
                "INSERT INTO origin_transfers(source,destination,hash,before,after) VALUES(?1,?2,?3,?4,?5)",
                params![
                    bytes(&original),
                    bytes(&moved),
                    before.hash,
                    serde_json::to_string(&before).unwrap(),
                    serde_json::to_string(&after).unwrap()
                ],
            )
            .unwrap();
        fs::remove_file(&deleted).unwrap();

        let recent = recent_available(&db, Some(&history), 10).unwrap();
        assert_eq!(recent.len(), 1);
        let entry = to_entry(recent.into_iter().next().unwrap());
        assert_eq!(entry.id, episode_id);
        assert_eq!(entry.name, "episode.mp4");
        assert_eq!(entry.folder, "Видео");
        assert_eq!(entry.page, "https://v14.vost.pw/tip/tv/4056.html");

        let by_id = origin_by_id(&db, episode_id).unwrap().unwrap();
        let resolved = locate_origins(&db, Some(&history), vec![by_id], &[]).unwrap();
        assert_eq!(resolved[0].path.as_deref(), Some(moved.as_path()));
        assert!(resolved[0].available);

        forget_in(&db, Some(&history), episode_id).unwrap();
        assert_eq!(hidden_count(&db).unwrap(), 1);
        assert!(recent_available(&db, Some(&history), 10)
            .unwrap()
            .is_empty());
        restore_hidden_in(&db).unwrap();
        assert_eq!(hidden_count(&db).unwrap(), 0);
        assert_eq!(recent_available(&db, Some(&history), 10).unwrap().len(), 1);

        // A pre-upgrade move may have a second origin for the target.
        db.execute(
            "UPDATE download_origins SET cns=cns+1 WHERE rowid=?1",
            [episode_id],
        )
        .unwrap();
        let newer = add(
            &db,
            &moved,
            "https://v14.vost.pw/tip/tv/4056.html",
            "https://cdn.vost.pw/episode.mp4",
            true,
        );
        forget_in(&db, Some(&history), newer).unwrap();
        assert!(recent_available(&db, Some(&history), 10)
            .unwrap()
            .is_empty());
        restore_hidden_in(&db).unwrap();
        assert_eq!(recent_available(&db, Some(&history), 10).unwrap().len(), 1);
    }

    #[test]
    fn animevost_mirrors_match_across_domains_only() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("episode-11.mp4");
        fs::write(&file, b"animevost payload").unwrap();
        let db = Connection::open_in_memory().unwrap();
        download_origin::create_tables(&db).unwrap();
        let id = add(
            &db,
            &file,
            "https://v14.vost.pw/tip/tv/4048-demo.html",
            "https://cdn.vost.pw/episode-11.mp4",
            true,
        );

        let via_new_mirror = locate(
            &db,
            None,
            "https://v15.vost.pw/tip/tv/4048-demo.html#player",
            &[],
        )
        .unwrap();
        assert_eq!(via_new_mirror.len(), 1);
        assert_eq!(via_new_mirror[0].id, id);
        assert!(via_new_mirror[0].available);

        let via_main_domain = locate(
            &db,
            None,
            "https://animevost.org/tip/tv/4048-demo.html",
            &[],
        )
        .unwrap();
        assert_eq!(via_main_domain.len(), 1);
        assert_eq!(via_main_domain[0].id, id);

        let via_other_domain =
            locate(&db, None, "https://example.test/tip/tv/4048-demo.html", &[]).unwrap();
        assert!(via_other_domain.is_empty());
    }
}
