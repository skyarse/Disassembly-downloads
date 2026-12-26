use super::{bytes, download_origin, from_bytes, host_command, Snapshot, Stamp};
use anyhow::{ensure, Context, Result};
use cxx_qt_lib::QUrl;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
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
    legacy_urls: Vec<String>,
}

struct Located {
    id: i64,
    page: String,
    url: String,
    hash: String,
    path: Option<PathBuf>,
    available: bool,
}

fn same_file(path: &Path, expected: &Snapshot) -> bool {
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

fn origins(db: &Connection, page: &str) -> Result<Vec<Origin>> {
    let canonical_page = download_origin::page_url(page);
    let mirror_path = animevost_mirror_path(&canonical_page);
    let mut query = db.prepare(
        "SELECT o.rowid,o.page,o.url,o.hash,o.device,o.inode,o.size,o.mtime,o.ns,o.ctime,o.cns,l.path
         FROM download_origins o LEFT JOIN download_locations l ON l.origin=o.rowid
         WHERE (o.page=?1 OR o.page=?2 OR (?3 != '' AND instr(o.page, ?3) > 0))
           AND NOT EXISTS (SELECT 1 FROM download_hidden h WHERE h.origin=o.rowid)
         ORDER BY o.rowid DESC LIMIT 200",
    )?;
    let needle = mirror_path.as_deref().unwrap_or("");
    let mut rows = query.query(params![page, canonical_page, needle])?;
    let mut origins = Vec::new();
    while let Some(row) = rows.next()? {
        let origin = read_origin_row(row)?;
        let exact = origin.page == page || origin.page == canonical_page;
        let mirror_match = mirror_path.as_deref().is_some_and(|expected| {
            animevost_mirror_path(&origin.page).as_deref() == Some(expected)
        });
        if exact || mirror_match {
            origins.push(origin);
        }
    }
    Ok(origins)
}

fn recent_origins(db: &Connection, limit: usize) -> Result<Vec<Origin>> {
    let mut query = db.prepare(
        "SELECT o.rowid,o.page,o.url,o.hash,o.device,o.inode,o.size,o.mtime,o.ns,o.ctime,o.cns,l.path
         FROM download_origins o LEFT JOIN download_locations l ON l.origin=o.rowid
         WHERE NOT EXISTS (SELECT 1 FROM download_hidden h WHERE h.origin=o.rowid)
         ORDER BY o.rowid DESC LIMIT ?1",
    )?;
    let mut rows = query.query([limit as i64])?;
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

fn legacy_locations(
    history: &Connection,
    hashes: &HashSet<&str>,
) -> Result<Vec<(PathBuf, Snapshot)>> {
    let mut query = history.prepare(
        "SELECT CASE state WHEN 'undone' THEN source ELSE destination END,snapshot
         FROM operations WHERE state IN ('moved','undone') ORDER BY id DESC",
    )?;
    let mut rows = query.query([])?;
    let mut locations = Vec::new();
    while let Some(row) = rows.next()? {
        let encoded: String = row.get(1)?;
        if let Ok(snapshot) = serde_json::from_str::<Snapshot>(&encoded) {
            if !snapshot.directory && hashes.contains(snapshot.hash.as_str()) {
                locations.push((from_bytes(row.get(0)?), snapshot));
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

fn locate_origins_bounded(
    db: &Connection,
    history: Option<&Connection>,
    mut origins: Vec<Origin>,
    candidates: &[Candidate],
    available_unique_limit: Option<usize>,
) -> Result<Vec<Located>> {
    if origins.is_empty() {
        return Ok(Vec::new());
    }
    let hashes = origins
        .iter()
        .filter(|item| item.path.is_none())
        .map(|item| item.snapshot.hash.as_str())
        .collect::<HashSet<_>>();
    let legacy = match history {
        Some(history) if !hashes.is_empty() => legacy_locations(history, &hashes)?,
        _ => Vec::new(),
    };
    let mut transfer_query = prepare_transfers(history)?;

    let mut located = Vec::new();
    let mut unique_available = HashSet::new();
    for origin in &mut origins {
        if origin.path.is_none() {
            origin.path = candidates
                .iter()
                .filter(|candidate| candidate.path.is_absolute() && candidate.url == origin.url)
                .find_map(|candidate| {
                    let actual = candidate.path.canonicalize().ok()?;
                    same_file(&actual, &origin.snapshot).then_some(actual)
                })
                .or_else(|| {
                    legacy
                        .iter()
                        .find(|(_, snapshot)| origin.snapshot.same_content(snapshot))
                        .map(|(path, _)| path.clone())
                });
            if let Some(path) = origin.path.as_ref() {
                db.execute(
                    "INSERT OR IGNORE INTO download_locations(origin,path) VALUES(?1,?2)",
                    params![origin.id, bytes(path)],
                )?;
            }
        }
        let mut snapshot = origin.snapshot.clone();
        if let (Some(query), Some(path)) = (transfer_query.as_mut(), origin.path.as_mut()) {
            follow_transfers(query, path, &mut snapshot)?;
        }
        let available = origin
            .path
            .as_ref()
            .is_some_and(|path| same_file(path, &snapshot));
        if let Some(limit) = available_unique_limit {
            let Some(path) = origin.path.as_ref().filter(|_| available) else {
                continue;
            };
            if unique_available.insert(path.clone()) {
                located.push(Located {
                    id: origin.id,
                    page: download_origin::web_url(&origin.page),
                    url: origin.url.clone(),
                    hash: snapshot.hash,
                    path: origin.path.clone(),
                    available,
                });
                if located.len() >= limit {
                    break;
                }
            }
            continue;
        }
        located.push(Located {
            id: origin.id,
            page: download_origin::web_url(&origin.page),
            url: origin.url.clone(),
            hash: snapshot.hash,
            path: origin.path.clone(),
            available,
        });
    }

    Ok(located)
}

fn locate_origins(
    db: &Connection,
    history: Option<&Connection>,
    origins: Vec<Origin>,
    candidates: &[Candidate],
) -> Result<Vec<Located>> {
    locate_origins_bounded(db, history, origins, candidates, None)
}

fn locate(
    db: &Connection,
    history: Option<&Connection>,
    page: &str,
    candidates: &[Candidate],
) -> Result<Vec<Located>> {
    locate_origins(db, history, origins(db, page)?, candidates)
}

fn hidden_origins(db: &Connection, limit: usize) -> Result<Vec<Origin>> {
    let mut query = db.prepare(
        "SELECT o.rowid,o.page,o.url,o.hash,o.device,o.inode,o.size,o.mtime,o.ns,o.ctime,o.cns,l.path
         FROM download_origins o
         JOIN download_hidden h ON h.origin=o.rowid
         LEFT JOIN download_locations l ON l.origin=o.rowid
         ORDER BY o.rowid DESC LIMIT ?1",
    )?;
    let mut rows = query.query([limit as i64])?;
    let mut origins = Vec::new();
    while let Some(row) = rows.next()? {
        origins.push(read_origin_row(row)?);
    }
    Ok(origins)
}

fn recent_available(
    db: &Connection,
    history: Option<&Connection>,
    limit: usize,
) -> Result<Vec<Located>> {
    locate_origins_bounded(db, history, recent_origins(db, 200)?, &[], Some(limit))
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

fn unique_entries(mut located: Vec<Located>) -> Vec<Located> {
    let located_keys = located
        .iter()
        .filter(|item| item.path.is_some())
        .map(|item| (item.url.clone(), item.hash.clone()))
        .collect::<HashSet<_>>();
    let mut paths = HashSet::new();
    let mut unresolved = HashSet::new();
    located.retain(|item| {
        if let Some(path) = item.path.as_ref() {
            paths.insert((path.clone(), item.url.clone(), item.hash.clone()))
        } else {
            let key = (item.url.clone(), item.hash.clone());
            !located_keys.contains(&key) && unresolved.insert(key)
        }
    });
    located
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

fn hidden_count(db: &Connection, history: Option<&Connection>) -> Result<usize> {
    let mut seen_paths = HashSet::new();
    for item in locate_origins(db, history, hidden_origins(db, 200)?, &[])? {
        if item.available {
            if let Some(path) = item.path {
                seen_paths.insert(path);
            }
        }
    }
    Ok(seen_paths.len())
}

pub(crate) fn list(page: &str, candidates: &[Candidate]) -> Result<PageDownloads> {
    require_enabled()?;
    let db = download_origin::database()?;
    let history = history()?;
    let clean_page = download_origin::web_url(page);
    let (files, legacy_urls) = if clean_page.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        let located = unique_entries(locate(&db, history.as_ref(), &clean_page, candidates)?);
        let mut legacy_urls = located
            .iter()
            .filter(|file| file.path.is_none())
            .map(|file| file.url.clone())
            .collect::<Vec<_>>();
        legacy_urls.sort();
        legacy_urls.dedup();
        let files = located
            .into_iter()
            .filter(|file| file.available)
            .map(to_entry)
            .collect();
        (files, legacy_urls)
    };
    let recent = recent_available(&db, history.as_ref(), 25)?
        .into_iter()
        .map(to_entry)
        .collect();
    let hidden_count = hidden_count(&db, history.as_ref())?;
    Ok(PageDownloads {
        files,
        recent,
        hidden_count,
        legacy_urls,
    })
}

fn forget_in(db: &Connection, id: i64) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO download_hidden(origin)
         SELECT rowid FROM download_origins
         WHERE rowid=?1 OR (size, hash) IN (SELECT size, hash FROM download_origins WHERE rowid=?1)",
        [id],
    )?;
    Ok(())
}

pub(crate) fn forget(id: i64) -> Result<()> {
    require_enabled()?;
    forget_in(&download_origin::database()?, id)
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
    fn page_keeps_both_downloads_and_follows_sorter_across_filesystems_and_undo() {
        let temp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir_in("/dev/shm").unwrap();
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
        engine.db.execute("INSERT INTO operations(id,source,destination,snapshot,state) VALUES(1,?1,?2,?3,'planned')",
            params![bytes(&first), bytes(&target), serde_json::to_string(&snapshot).unwrap()]).unwrap();
        engine
            .db
            .execute(
                "INSERT INTO batch_members VALUES(1,1,1,?1)",
                [snapshot.stamp.dev.to_string()],
            )
            .unwrap();
        let after = engine
            .transfer(1, "move", &first, &target, &snapshot, device)
            .unwrap();
        engine
            .finish_transfer(1, &first, &target, &snapshot, &after, "moved", "")
            .unwrap();

        let files = unique_entries(locate(&db, Some(&engine.db), PAGE, &[]).unwrap());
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

        forget_in(&db, episode_id).unwrap();
        assert_eq!(hidden_count(&db, Some(&history)).unwrap(), 1);
        assert!(recent_available(&db, Some(&history), 10)
            .unwrap()
            .is_empty());
        restore_hidden_in(&db).unwrap();
        assert_eq!(hidden_count(&db, Some(&history)).unwrap(), 0);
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
