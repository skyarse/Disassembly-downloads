use super::{bytes, host_command, Snapshot, Stamp};
use anyhow::{bail, ensure, Context, Result};
use cxx_qt_lib::QUrl;
use rusqlite::{params, Connection, OpenFlags};
use std::{
    ffi::{CString, OsString},
    fs::{self, OpenOptions},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

const MENU_NAME: &str = "net.skyarse.DownloadsTriage.DownloadOrigin.desktop";
const MENU_MARKER: &str = "X-Downloads-Triage-DownloadOrigin=true";

#[derive(Debug, Eq, PartialEq)]
struct Links {
    page: String,
    file: String,
}

pub(super) fn web_url(value: &str) -> String {
    let url = QUrl::from(value);
    if !value.chars().any(char::is_control)
        && matches!(
            url.scheme().as_ref().map(ToString::to_string).as_deref(),
            Some("http" | "https")
        )
        && url.is_valid()
        && !url.host_or_default().to_string().is_empty()
        && url.user_info_or_default().to_string().is_empty()
    {
        value.to_owned()
    } else {
        String::new()
    }
}

fn is_tracking_param(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("utm_")
        || matches!(
            lower.as_str(),
            "fbclid" | "gclid" | "yclid" | "mc_cid" | "mc_eid"
        )
}

pub(super) fn page_url(value: &str) -> String {
    let normalized = web_url(value);
    let base = normalized.split('#').next().unwrap_or("");
    let Some((prefix, query)) = base.split_once('?') else {
        return base.to_owned();
    };
    let kept = query
        .split('&')
        .filter(|pair| {
            let key = pair.split_once('=').map_or(*pair, |(key, _)| key);
            !key.is_empty() && !is_tracking_param(key)
        })
        .collect::<Vec<_>>();
    if kept.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}?{}", kept.join("&"))
    }
}

pub(super) fn url_host(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    let host = QUrl::from(value).host_or_default().to_string();
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

pub(super) fn open_readonly(state_directory: &Path) -> Option<Connection> {
    let path = state_directory.join("download-origins.sqlite3");
    if !crate::browser_bridge::path_exists(&path).unwrap_or(false) {
        return None;
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let _ = db.busy_timeout(Duration::from_secs(1));
    Some(db)
}

// Keep the title and URLs tied to the same download. A path or mtime can
// survive replacement, and an inode can be reused after unlinking.
pub(super) fn details_for_file(
    db: &Connection,
    path: &Path,
    stamp: &Stamp,
    mut read_hash: impl FnMut() -> Option<String>,
) -> Option<(String, String, String)> {
    let mut statement = db
        .prepare_cached(
            "SELECT o.page, o.url, coalesce(t.title, ''), o.hash,
                o.device=?1 AND o.inode=?2 AND o.ctime=?7 AND o.cns=?8 AS exact
         FROM download_origins o LEFT JOIN download_titles t ON t.origin=o.rowid
         WHERE o.rowid IN (
             SELECT rowid FROM download_origins WHERE device=?1 AND inode=?2
             UNION SELECT origin FROM download_locations WHERE path=?3
         ) AND o.size=?4 AND o.mtime=?5 AND o.ns=?6
         ORDER BY exact DESC, o.rowid DESC",
        )
        .ok()?;
    let mut rows = statement
        .query(params![
            stamp.dev.to_string(),
            stamp.ino.to_string(),
            bytes(path),
            stamp.size,
            stamp.mtime,
            stamp.mtime_ns,
            stamp.ctime,
            stamp.ctime_ns,
        ])
        .ok()?;
    let mut result = None;
    let mut hash = None;
    while let Some(row) = rows.next().ok()? {
        if !row.get::<_, bool>(4).ok()? {
            if hash.is_none() {
                if result.is_some() {
                    break;
                }
                hash = Some(read_hash()?);
            }
            if row.get::<_, String>(3).ok()? != *hash.as_ref()? {
                continue;
            }
        }
        let details = (
            web_url(&row.get::<_, String>(0).ok()?),
            web_url(&row.get::<_, String>(1).ok()?),
            row.get::<_, String>(2).ok()?,
        );
        if result.as_ref().is_some_and(|previous| previous != &details) {
            return None;
        }
        result = Some(details);
    }
    result
}

pub(super) fn origin_for_file(
    db: &Connection,
    path: &Path,
    stamp: &Stamp,
) -> Option<(String, String)> {
    let (page, file, _) = details_for_file(db, path, stamp, || {
        let actual = Snapshot::read(path).ok()?;
        (actual.stamp == *stamp && !actual.directory).then_some(actual.hash)
    })?;
    Some((page, file))
}

fn links(page: &str, file: &str) -> Links {
    let file = web_url(file);
    let mut page = page_url(page);
    if page == file {
        page.clear();
    }
    Links { page, file }
}

fn database_in(directory: &Path) -> Result<Connection> {
    fs::create_dir_all(directory)?;
    let path = directory.join("download-origins.sqlite3");
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(2))?;
    let is_wal = db
        .pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))
        .is_ok_and(|mode| mode.eq_ignore_ascii_case("wal"));
    if !is_wal {
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
    }
    db.execute_batch("PRAGMA synchronous=FULL;")?;
    let schema_ready = db
        .query_row(
            "SELECT count(*)=2 FROM sqlite_master WHERE type='table'
             AND name IN ('download_hidden','download_checks')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .unwrap_or(false);
    if !schema_ready {
        create_tables(&db)?;
    }
    Ok(db)
}

pub(super) fn database() -> Result<Connection> {
    let directory = dirs::data_local_dir()
        .context("Не найдена папка данных")?
        .join("downloads-triage");
    database_in(&directory)
}

pub(super) fn title_for_file(db: &Connection, path: &Path, snapshot: &Snapshot) -> Option<String> {
    let (_, _, title) =
        details_for_file(db, path, &snapshot.stamp, || Some(snapshot.hash.clone()))?;
    (!title.trim().is_empty()).then_some(title)
}

fn clean_stored_title(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(256)
        .collect()
}

fn is_quality_prefix(prefix: &str) -> bool {
    let lower = prefix.to_ascii_lowercase();
    if matches!(lower.as_str(), "sd" | "hd" | "fhd" | "uhd") {
        return true;
    }
    let digits = lower.strip_suffix('p').unwrap_or(&lower);
    matches!(
        digits,
        "240" | "360" | "480" | "540" | "720" | "1080" | "1440" | "2160"
    )
}

fn strip_quality_prefix(mut value: &str) -> &str {
    while let Some(sep) = value.find(['_', '-']) {
        if is_quality_prefix(&value[..sep]) {
            value = value[sep + 1..].trim_start_matches(['_', '-']);
        } else {
            break;
        }
    }
    value
}

fn extract_numeric_id(stem: &str) -> Option<String> {
    let trimmed = stem.trim();
    let without_copy = if let Some(prefix) = trimmed.strip_suffix(')') {
        if let Some((base, num)) = prefix.rsplit_once('(') {
            if !num.is_empty() && num.chars().all(|ch| ch.is_ascii_digit()) {
                base.trim()
            } else {
                trimmed
            }
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    let trimmed_prefix = without_copy.trim_start_matches(['_', '-']);
    let digits = strip_quality_prefix(trimmed_prefix);
    (digits.len() >= 5 && digits.chars().all(|ch| ch.is_ascii_digit())).then(|| digits.to_owned())
}

pub(super) fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        let next = index + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &text[..end]
}

fn sanitize_filename_title(raw: &str) -> String {
    let mut text = clean_stored_title(raw);
    for marker in [
        " | AnimeVost",
        " - AnimeVost",
        " — AnimeVost",
        " - смотреть онлайн",
        " смотреть онлайн",
    ] {
        let lower = text.to_lowercase();
        let needle = marker.to_lowercase();
        if let Some(pos) = lower.find(&needle) {
            let prefix_chars = lower[..pos].chars().count();
            text = text.chars().take(prefix_chars).collect();
        }
    }
    let mut search_from = 0;
    while let Some(rel_start) = text[search_from..].find('[') {
        let start = search_from + rel_start;
        let Some(rel_end) = text[start..].find(']') else {
            break;
        };
        let end = start + rel_end;
        let inside = text[start + 1..end].to_lowercase();
        if inside.contains(" из ") {
            let mut combined = String::new();
            combined.push_str(text[..start].trim_end());
            let tail = text[end + 1..].trim_start();
            if !tail.is_empty() {
                if !combined.is_empty() {
                    combined.push(' ');
                }
                combined.push_str(tail);
            }
            text = combined;
            search_from = 0;
        } else {
            search_from = end + 1;
        }
    }
    let replaced = text
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            other if other.is_control() => ' ',
            other => other,
        })
        .collect::<String>();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|ch: char| ch == '.' || ch.is_whitespace());
    truncate_utf8_bytes(trimmed, 160).trim_end().to_owned()
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let end = pos + needle.len();
        let before_ok = haystack[..pos]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_alphanumeric());
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = end;
    }
    false
}

fn has_episode_marker(title: &str) -> bool {
    let lower = title.to_lowercase();
    for word in [
        "серия",
        "серии",
        "эпизод",
        "episode",
        "спешл",
        "special",
        "ova",
        "ова",
        "фильм",
        "movie",
    ] {
        if contains_word(&lower, word) {
            return true;
        }
    }
    let chars: Vec<char> = lower.chars().collect();
    for i in 0..chars.len() {
        if chars[i] != 's' {
            continue;
        }
        if i > 0 && chars[i - 1].is_alphanumeric() {
            continue;
        }
        let mut j = i + 1;
        let mut s_digits = 0;
        while j < chars.len() && chars[j].is_ascii_digit() && s_digits < 2 {
            j += 1;
            s_digits += 1;
        }
        if s_digits == 0 || j >= chars.len() || chars[j] != 'e' {
            continue;
        }
        j += 1;
        let mut e_digits = 0;
        while j < chars.len() && chars[j].is_ascii_digit() {
            j += 1;
            e_digits += 1;
        }
        if e_digits > 0 && (j == chars.len() || !chars[j].is_alphanumeric()) {
            return true;
        }
    }
    false
}

pub(super) fn numeric_renamed_filename(
    path: &Path,
    title: &str,
    extra_extensions: &[&str],
) -> Option<OsString> {
    let name = path.file_name()?.to_str()?;
    let (stem, ext) =
        if let Some((s, e)) = super::moves::split_compound_extension(name, extra_extensions) {
            (s, Some(e))
        } else {
            let ext = path.extension().and_then(|e| e.to_str());
            let stem = path.file_stem().and_then(|s| s.to_str())?;
            (stem, ext)
        };
    let digits = extract_numeric_id(stem)?;
    let clean = sanitize_filename_title(title);
    if clean.is_empty() {
        return None;
    }
    let new_stem = if has_episode_marker(&clean) {
        clean
    } else {
        format!("{clean} [{digits}]")
    };
    Some(match ext {
        Some(ext) if !ext.is_empty() => format!("{new_stem}.{ext}").into(),
        _ => new_stem.into(),
    })
}

pub(super) fn create_tables(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS download_origins (
        device TEXT NOT NULL, inode TEXT NOT NULL, size INTEGER NOT NULL,
        mtime INTEGER NOT NULL, ns INTEGER NOT NULL, ctime INTEGER NOT NULL, cns INTEGER NOT NULL,
        hash TEXT NOT NULL, page TEXT NOT NULL, url TEXT NOT NULL,
        PRIMARY KEY(device,inode,size,mtime,ns,ctime,cns,hash,page,url));
        CREATE INDEX IF NOT EXISTS download_origin_size_hash ON download_origins(size,hash);
        CREATE INDEX IF NOT EXISTS download_origin_page ON download_origins(page);
        CREATE TABLE IF NOT EXISTS download_locations (
            origin INTEGER PRIMARY KEY, path BLOB NOT NULL);
        CREATE INDEX IF NOT EXISTS download_locations_path ON download_locations(path);
        CREATE TABLE IF NOT EXISTS download_titles (
            origin INTEGER PRIMARY KEY, title TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS download_checks (
            origin INTEGER PRIMARY KEY, stamp TEXT NOT NULL, hash TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS download_hidden (
            origin INTEGER PRIMARY KEY);",
    )
}

fn save(db: &Connection, snapshot: &Snapshot, links: &Links) -> Result<i64> {
    let s = &snapshot.stamp;
    Ok(db.query_row(
        "INSERT INTO download_origins VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
        ON CONFLICT DO UPDATE SET hash=excluded.hash RETURNING rowid",
        params![
            s.dev.to_string(),
            s.ino.to_string(),
            s.size,
            s.mtime,
            s.mtime_ns,
            s.ctime,
            s.ctime_ns,
            snapshot.hash,
            links.page,
            links.file
        ],
        |row| row.get(0),
    )?)
}

fn matching_current_stamp(db: &Connection, stamp: &Stamp) -> Result<Vec<Links>> {
    let mut statement = db.prepare(
        "SELECT DISTINCT page,url FROM download_origins WHERE device=?1 AND inode=?2 AND size=?3
        AND mtime=?4 AND ns=?5 AND ctime=?6 AND cns=?7",
    )?;
    let rows = statement.query_map(
        params![
            stamp.dev.to_string(),
            stamp.ino.to_string(),
            stamp.size,
            stamp.mtime,
            stamp.mtime_ns,
            stamp.ctime,
            stamp.ctime_ns
        ],
        |row| {
            Ok(Links {
                page: row.get(0)?,
                file: row.get(1)?,
            })
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn saved(db: &Connection, snapshot: &Snapshot, exact: bool) -> Result<Vec<Links>> {
    let s = &snapshot.stamp;
    let mut statement = db.prepare(
        "SELECT DISTINCT page,url FROM download_origins WHERE size=?1 AND hash=?2 AND
        (NOT ?3 OR (device=?4 AND inode=?5 AND mtime=?6 AND ns=?7))",
    )?;
    let rows = statement.query_map(
        params![
            s.size,
            snapshot.hash,
            exact,
            s.dev.to_string(),
            s.ino.to_string(),
            s.mtime,
            s.mtime_ns
        ],
        |row| {
            Ok(Links {
                page: row.get(0)?,
                file: row.get(1)?,
            })
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn write_xattr(path: &Path, name: &str, value: &str) {
    if value.is_empty() {
        return;
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let Ok(c_name) = CString::new(name) else {
        return;
    };
    let raw = value.as_bytes();
    unsafe {
        libc::setxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            raw.as_ptr().cast(),
            raw.len(),
            0,
        );
    }
}

fn read_xattr_text(path: &Path, name: &str) -> Option<String> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let c_name = CString::new(name).ok()?;
    let size = unsafe { libc::getxattr(c_path.as_ptr(), c_name.as_ptr(), std::ptr::null_mut(), 0) };
    if size <= 0 || size > 16384 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let read = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if read <= 0 {
        return None;
    }
    buf.truncate(read as usize);
    String::from_utf8(buf).ok()
}

fn read_url_xattr(path: &Path, name: &str) -> Option<String> {
    read_xattr_text(path, name)
        .map(|value| web_url(&value))
        .filter(|value| !value.is_empty())
}

pub(super) fn recorded_count(state_directory: &Path) -> usize {
    let Some(db) = open_readonly(state_directory) else {
        return 0;
    };
    db.query_row("SELECT count(*) FROM download_origins", [], |row| {
        row.get::<_, i64>(0)
    })
    .map_or(0, |count| count.max(0) as usize)
}

fn history_allows_rename(
    history: &Path,
    path: &Path,
    source: &super::Source,
    stamp: &Stamp,
) -> Result<bool> {
    // The browser may report a completed download after a defer or undo. Renaming
    // it here would detach the file from its path-based queue protections.
    let mut db = Connection::open_with_flags(history, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction()?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || Stamp::of(&metadata) != *stamp {
        return Ok(false);
    }
    let volume = super::volume_id(&source.path)?;
    let tracks_sources: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='source_folders')",
        [],
        |row| row.get(0),
    )?;
    if tracks_sources && !super::source_matches(&tx, &source.path, &volume)? {
        return Ok(false);
    }
    let identity = super::mark_identity(&volume, &metadata);
    for table in ["deferred", "manual_only"] {
        let mut query = tx.prepare(&format!("SELECT * FROM {table} WHERE path=?1"))?;
        let mut rows = query.query([bytes(path)])?;
        if let Some(row) = rows.next()? {
            // Before migration these tables have only a path. NULL also protects
            // files pending recovery until the next scan can bind their identity.
            if row.as_ref().column_index("identity").is_err()
                || row
                    .get::<_, Option<String>>("identity")?
                    .is_none_or(|saved| saved == identity)
            {
                return Ok(false);
            }
        }
    }
    if source.only_new {
        let mut query = tx.prepare("SELECT * FROM existing_files WHERE root=?1 AND path=?2")?;
        let mut rows = query.query(params![bytes(&source.path), bytes(path)])?;
        if let Some(row) = rows.next()? {
            let birth = if row.as_ref().column_index("created_ns").is_ok() {
                row.get("created_ns")?
            } else {
                None
            };
            if super::existing_file_matches(
                &row.get::<_, String>("identity")?,
                birth,
                &volume,
                &metadata,
            ) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn can_instant_rename_with_settings(
    path: &Path,
    origin_host: Option<&str>,
    stamp: &Stamp,
    settings: &super::Config,
    history: &Path,
) -> bool {
    if !settings.setup_complete
        || !settings.rename_numeric_from_page
        || settings.mode != "automatic"
        || settings.validate().is_err()
        || settings.excluded(path, origin_host)
        || super::has_download_marker(path)
    {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(source) = settings
        .watched_folders()
        .find(|source| source.automatic && source.path == parent)
    else {
        return false;
    };
    if super::media::video(path) {
        let Ok(entries) = fs::read_dir(parent) else {
            return false;
        };
        let Ok(siblings) = entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()
        else {
            return false;
        };
        let catalog = super::media::subtitles(&siblings);
        if catalog.files.contains_key(path) || catalog.ambiguous.contains(path) {
            return false;
        }
    }
    history_allows_rename(history, path, &source, stamp).unwrap_or(false)
}

fn can_instant_rename(path: &Path, origin_host: Option<&str>, stamp: &Stamp) -> bool {
    let (Some(config), Some(data)) = (dirs::config_dir(), dirs::data_local_dir()) else {
        return false;
    };
    let Ok(bytes) = fs::read(config.join("downloads-triage/settings.json")) else {
        return false;
    };
    let Ok(settings) = serde_json::from_slice(&bytes) else {
        return false;
    };
    can_instant_rename_with_settings(
        path,
        origin_host,
        stamp,
        &settings,
        &data.join("downloads-triage/history.sqlite3"),
    )
}

fn maybe_rename_in_place(path: &Path, renamed: OsString) -> Option<PathBuf> {
    let parent = path.parent()?;
    let base = PathBuf::from(&renamed);
    for number in 1..=1000usize {
        let candidate_name = if number == 1 {
            renamed.clone()
        } else {
            super::moves::numbered_name(&base, None, number, &[], false)
        };
        let candidate = parent.join(candidate_name);
        if candidate == path {
            return None;
        }
        if super::present(&candidate) {
            continue;
        }
        if super::rename_noreplace(path, &candidate).is_ok() {
            return Some(candidate);
        }
    }
    None
}

pub(crate) fn record(
    path: &Path,
    page: &str,
    file: &str,
    size: Option<u64>,
    title: &str,
) -> Result<()> {
    let lang = crate::i18n::configured_language();
    ensure!(
        enabled(),
        "{}",
        crate::i18n::text(lang, "err.origins_disabled")
    );
    ensure!(
        path.is_absolute(),
        "{}",
        crate::i18n::text(lang, "err.origin_not_absolute")
    );
    let path = path
        .canonicalize()
        .with_context(|| crate::i18n::text(lang, "err.origin_moved"))?;
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        metadata.is_file() && size.is_none_or(|size| metadata.len() == size),
        "{}",
        crate::i18n::text(lang, "err.origin_file_changed")
    );
    let links = links(page, file);
    ensure!(
        !links.page.is_empty() || !links.file.is_empty(),
        "{}",
        crate::i18n::text(lang, "err.origin_no_url")
    );
    let xattr_origin = if !links.file.is_empty() {
        &links.file
    } else {
        &links.page
    };
    write_xattr(&path, "user.xdg.origin.url", xattr_origin);
    if !links.page.is_empty() && links.page != links.file {
        write_xattr(&path, "user.xdg.referrer.url", &links.page);
    }
    let metadata = fs::symlink_metadata(&path)?;
    let mut snapshot = Snapshot::read(&path)?;
    ensure!(
        snapshot.stamp == Stamp::of(&metadata) && !snapshot.directory,
        "{}",
        crate::i18n::text(lang, "err.origin_changed_while_saving")
    );
    ensure!(
        enabled(),
        "{}",
        crate::i18n::text(lang, "err.origins_disabled")
    );
    let clean_title = clean_stored_title(title);
    let mut db = database()?;
    let transaction = db.transaction()?;
    let origin = save(&transaction, &snapshot, &links)?;
    transaction.execute(
        "INSERT OR REPLACE INTO download_locations(origin,path) VALUES(?1,?2)",
        params![origin, bytes(&path)],
    )?;
    if !clean_title.is_empty() {
        transaction.execute(
            "INSERT OR REPLACE INTO download_titles(origin,title) VALUES(?1,?2)",
            params![origin, clean_title],
        )?;
    }
    transaction.commit()?;

    let origin_host = url_host(&links.page).or_else(|| url_host(&links.file));
    if let Some(name) = numeric_renamed_filename(&path, &clean_title, &[])
        .filter(|_| can_instant_rename(&path, origin_host.as_deref(), &snapshot.stamp))
    {
        if let Some(renamed_path) = maybe_rename_in_place(&path, name) {
            if let Ok(new_meta) = fs::symlink_metadata(&renamed_path) {
                let new_stamp = Stamp::of(&new_meta);
                if new_stamp.ino == snapshot.stamp.ino && new_stamp.size == snapshot.stamp.size {
                    snapshot.stamp = new_stamp;
                    if let Ok(tx) = db.transaction() {
                        let target_id = match tx.execute(
                            "UPDATE OR IGNORE download_origins
                             SET ctime=?1, cns=?2 WHERE rowid=?3",
                            params![snapshot.stamp.ctime, snapshot.stamp.ctime_ns, origin],
                        ) {
                            Ok(1) => Ok(origin),
                            Ok(_) => save(&tx, &snapshot, &links).inspect(|&id| {
                                carry_metadata(&tx, origin, id, Some(&renamed_path));
                            }),
                            Err(error) => Err(error.into()),
                        };
                        if let Ok(id) = target_id {
                            let _ = tx.execute(
                                "INSERT OR REPLACE INTO download_locations(origin,path) VALUES(?1,?2)",
                                params![id, bytes(&renamed_path)],
                            );
                            let _ = tx.commit();
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn carry_metadata(db: &Connection, source_id: i64, target_id: i64, target_path: Option<&Path>) {
    if let Some(path) = target_path {
        let _ = db.execute(
            "INSERT OR REPLACE INTO download_locations(origin,path) VALUES(?1,?2)",
            params![target_id, bytes(path)],
        );
    }
    let _ = db.execute(
        "INSERT OR IGNORE INTO download_titles(origin,title)
         SELECT ?1, title FROM download_titles WHERE origin=?2",
        params![target_id, source_id],
    );
    let _ = db.execute(
        "INSERT OR IGNORE INTO download_hidden(origin)
         SELECT ?1 FROM download_hidden WHERE origin=?2",
        params![target_id, source_id],
    );
}

fn saved_with_ids(db: &Connection, snapshot: &Snapshot, exact: bool) -> Result<Vec<(i64, Links)>> {
    let s = &snapshot.stamp;
    let mut statement = db.prepare(
        "SELECT rowid,page,url FROM download_origins WHERE size=?1 AND hash=?2 AND
        (NOT ?3 OR (device=?4 AND inode=?5 AND mtime=?6 AND ns=?7))
        ORDER BY rowid DESC",
    )?;
    let rows = statement.query_map(
        params![
            s.size,
            snapshot.hash,
            exact,
            s.dev.to_string(),
            s.ino.to_string(),
            s.mtime,
            s.mtime_ns
        ],
        |row| {
            Ok((
                row.get(0)?,
                Links {
                    page: row.get(1)?,
                    file: row.get(2)?,
                },
            ))
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// Keep the row id used by the extension, titles and hidden entries. A move
// should not create another download for every copy/undo.
fn relocate(db: &Connection, id: i64, target: &Snapshot, path: &Path) -> Result<()> {
    let stamp = &target.stamp;
    let updated = db.execute(
        "UPDATE OR IGNORE download_origins SET device=?2,inode=?3,size=?4,mtime=?5,ns=?6,
          ctime=?7,cns=?8 WHERE rowid=?1 AND hash=?9",
        params![
            id,
            stamp.dev.to_string(),
            stamp.ino.to_string(),
            stamp.size,
            stamp.mtime,
            stamp.mtime_ns,
            stamp.ctime,
            stamp.ctime_ns,
            target.hash
        ],
    )?;
    if updated != 0 {
        db.execute(
            "INSERT OR REPLACE INTO download_locations(origin,path) VALUES(?1,?2)",
            params![id, bytes(path)],
        )?;
    }
    Ok(())
}

pub(super) fn verified_member(path: &Path, size: u64, hash: &str) -> Option<Snapshot> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() != size || path.canonicalize().ok()? != path {
        return None;
    }
    let snapshot = Snapshot::read(path).ok()?;
    (!snapshot.directory && snapshot.hash == hash).then_some(snapshot)
}

pub(super) fn carry_in(
    state_directory: &Path,
    source_path: &Path,
    source: &Snapshot,
    target_path: &Path,
    target: &Snapshot,
) -> Result<()> {
    if !crate::browser_bridge::path_exists(&state_directory.join("download-origins.sqlite3"))? {
        return Ok(());
    }
    let mut db = database_in(state_directory)?;
    if !source.directory {
        let tx = db.transaction()?;
        for (id, _) in saved_with_ids(&tx, source, true)? {
            relocate(&tx, id, target, target_path)?;
        }
        tx.commit()?;
        return Ok(());
    }
    // A BLOB range uses the path index, including non-UTF-8 names. Restrict
    // it to descendants ("/Game/" through, but excluding, "/Game0").
    let mut lower = bytes(source_path).to_vec();
    let mut upper = lower.clone();
    lower.push(b'/');
    upper.push(b'/' + 1);
    let mut moved = Vec::new();
    {
        let mut query = db.prepare(
            "SELECT l.origin,l.path,o.size,o.hash FROM download_locations l
             JOIN download_origins o ON o.rowid=l.origin WHERE l.path>=?1 AND l.path<?2",
        )?;
        let mut rows = query.query(params![lower, upper])?;
        while let Some(row) = rows.next()? {
            let path = super::from_bytes(row.get(1)?);
            let member = target_path.join(path.strip_prefix(source_path)?);
            if let Some(actual) = verified_member(&member, row.get(2)?, &row.get::<_, String>(3)?) {
                moved.push((row.get::<_, i64>(0)?, member, actual));
            }
        }
    }
    let tx = db.transaction()?;
    for (id, path, actual) in moved {
        relocate(&tx, id, &actual, &path)?;
    }
    tx.commit()?;
    Ok(())
}

fn lookup(db: &Connection, path: &Path, as_page: bool) -> Result<String> {
    let lang = crate::i18n::configured_language();
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file(),
        "{}",
        crate::i18n::text(lang, "err.origin_regular_only")
    );
    let stamp = Stamp::of(&metadata);
    let mut known = matching_current_stamp(db, &stamp)?;
    if known.is_empty()
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM download_origins WHERE size=?1)",
            [stamp.size],
            |row| row.get::<_, bool>(0),
        )?
    {
        let snapshot = Snapshot::read(path)?;
        let exact = saved_with_ids(db, &snapshot, true)?;
        if let [(source_id, links)] = exact.as_slice() {
            let target_id = save(db, &snapshot, links)?;
            carry_metadata(db, *source_id, target_id, Some(path));
        }
        known = exact.into_iter().map(|(_, links)| links).collect();
        if known.is_empty() {
            known = saved(db, &snapshot, false)?;
        }
    }
    let mut urls = known
        .into_iter()
        .map(|link| if as_page { link.page } else { link.file })
        .map(|url| web_url(&url))
        .filter(|url| !url.is_empty())
        .collect::<Vec<_>>();
    urls.sort();
    urls.dedup();
    if urls.is_empty() {
        let attr = if as_page {
            "user.xdg.referrer.url"
        } else {
            "user.xdg.origin.url"
        };
        if let Some(fallback) = read_url_xattr(path, attr) {
            urls.push(fallback);
        }
    }
    match urls.as_slice() {
        [url] if !url.is_empty() => Ok(url.clone()),
        [] | [_] if as_page => bail!("{}", crate::i18n::text(lang, "err.page_not_found")),
        [] | [_] => bail!("{}", crate::i18n::text(lang, "err.file_link_not_found")),
        _ => bail!("{}", crate::i18n::text(lang, "err.multiple_origins")),
    }
}

pub(crate) fn open(path: &Path, as_page: bool) -> Result<()> {
    let lang = crate::i18n::configured_language();
    let path = path.canonicalize()?;
    let url = lookup(&database()?, &path, as_page)?;
    ensure!(
        host_command("xdg-open").arg(url).status()?.success(),
        "{}",
        crate::i18n::text(lang, "err.browser_open_failed")
    );
    Ok(())
}

fn menu() -> Result<PathBuf> {
    Ok(crate::browser_bridge::host_data_local_dir()
        .context("Не найдена папка данных")?
        .join("kio/servicemenus")
        .join(MENU_NAME))
}

fn managed(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
        && fs::read_to_string(path).is_ok_and(|text| text.lines().any(|line| line == MENU_MARKER))
}

pub(crate) fn enabled() -> bool {
    menu().is_ok_and(|path| managed(&path))
}

pub(crate) fn set_enabled(enable: bool) -> Result<()> {
    let path = menu()?;
    if enable {
        ensure!(
            !crate::browser_bridge::path_exists(&path)? || managed(&path),
            "Существующая запись Dolphin создана другим приложением"
        );
        if let Some(app_id) = crate::browser_bridge::flatpak_app_id() {
            crate::browser_bridge::install_flatpak(&app_id)?;
            return write_flatpak_menu(&path, &app_id);
        }
        let executable = crate::browser_bridge::executable()?;
        ensure!(
            executable.is_absolute() && executable.is_file(),
            "Не найден исполняемый файл приложения"
        );
        crate::browser_bridge::install(&executable)?;
        return write_menu(&path, &executable);
    }
    remove_menu(&path)?;
    crate::browser_bridge::uninstall()
}

fn remove_menu(target: &Path) -> Result<()> {
    if crate::browser_bridge::path_exists(target)? {
        ensure!(
            managed(target),
            "Существующая запись Dolphin создана другим приложением"
        );
        fs::remove_file(target)?;
    }
    Ok(())
}

fn write_menu_with_command(target: &Path, command_prefix: &str) -> Result<()> {
    ensure!(
        !crate::browser_bridge::path_exists(target)? || managed(target),
        "Существующая запись Dolphin создана другим приложением"
    );
    let text = format!(
        r#"[Desktop Entry]
Type=Service
MimeType=all/allfiles;
X-KDE-Protocols=file
X-KDE-RequiredNumberOfUrls=1
Actions=OpenDownloadPage;OpenDownloadFileURL;
{MENU_MARKER}

[Desktop Action OpenDownloadPage]
Name=Open Download Page
Name[ru]=Открыть страницу загрузки
Icon=internet-web-browser
Exec={command_prefix} --open-download-page %f

[Desktop Action OpenDownloadFileURL]
Name=Open File Download Link
Name[ru]=Открыть ссылку на файл
Icon=insert-link
Exec={command_prefix} --open-download-file-url %f
"#
    );
    crate::browser_bridge::refresh_file(target, text.as_bytes(), 0o700)
}

fn write_menu(target: &Path, executable: &Path) -> Result<()> {
    let executable = crate::autostart::executable_argument(executable)?;
    write_menu_with_command(target, &format!("/usr/bin/env -- {executable}"))
}

fn write_flatpak_menu(target: &Path, app_id: &str) -> Result<()> {
    ensure!(
        crate::browser_bridge::is_valid_flatpak_id(app_id),
        "Недопустимый ID Flatpak"
    );
    write_menu_with_command(target, &format!("flatpak run {app_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{self, Config};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn existing_history_gains_verification_cache_without_resetting_hidden_files() {
        let temp = tempfile::tempdir().unwrap();
        let db = database_in(temp.path()).unwrap();
        db.execute_batch("DROP TABLE download_checks; INSERT INTO download_hidden VALUES(42);")
            .unwrap();
        drop(db);
        let reopened = database_in(temp.path()).unwrap();
        let count = |sql| {
            reopened
                .query_row(sql, [], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(count("SELECT count(*) FROM download_checks"), 0);
        assert_eq!(count("SELECT origin FROM download_hidden"), 42);
    }

    #[test]
    fn dolphin_metadata_survives_cross_device_moves_and_undo_for_files_and_bundles() {
        let temp = tempfile::tempdir().unwrap();
        let other = crate::core::tests::other_device();
        let engine =
            crate::core::Engine::open(&temp.path().join("cfg"), &temp.path().join("state"))
                .unwrap();
        engine.source_entries(temp.path()).unwrap();
        let attributes = [
            ("user.xdg.tags", "избранное,важное"),
            ("user.xdg.comment", "Проверить позже"),
            ("user.baloo.rating", "8"),
            ("user.xdg.origin.url", "https://example.test/download"),
            ("user.xdg.referrer.url", "https://example.test/page"),
        ];
        for (id, name) in [(1, "picture.png"), (2, "Game")] {
            let from = temp.path().join(name);
            let to = other.path().join(name);
            let entries = |path: &Path| {
                let mut paths = vec![path.to_owned()];
                if id == 2 {
                    paths.push(path.join("sub"));
                    paths.push(path.join("sub/data.bin"));
                }
                paths
            };
            let check = |root: &Path| {
                for path in entries(root) {
                    for (key, value) in attributes {
                        assert_eq!(read_xattr_text(&path, key).as_deref(), Some(value));
                    }
                }
            };
            if id == 2 {
                fs::create_dir_all(from.join("sub")).unwrap();
            }
            fs::write(entries(&from).last().unwrap(), b"payload").unwrap();
            for path in entries(&from) {
                for (key, value) in attributes {
                    write_xattr(&path, key, value);
                }
            }
            check(&from);
            let initial = Snapshot::read(&from).unwrap();
            let moved = engine
                .transfer(
                    id,
                    "move",
                    &from,
                    &to,
                    &initial,
                    std::os::unix::fs::MetadataExt::dev(&fs::metadata(other.path()).unwrap()),
                )
                .unwrap();
            moved.verify(&to).unwrap();
            check(&to);
            let restored = engine
                .transfer(id, "undo", &to, &from, &moved, initial.stamp.dev)
                .unwrap();
            restored.verify(&from).unwrap();
            check(&from);
        }
    }

    #[test]
    fn stored_hashes_keep_leading_zeroes_and_sizes_never_wrap() {
        let directory = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        create_tables(&db).unwrap();
        let path = directory.path().join("download");
        fs::write(&path, "286").unwrap();
        let mut snapshot = Snapshot::read(&path).unwrap();
        assert_eq!(
            snapshot.hash,
            "00328ce57bbc14b33bd6695bc8eb32cdf2fb5f3a7d89ec14a42825e15d39df60"
        );
        let link = links("https://example.org/item", "https://example.org/file");
        snapshot.stamp.size = i64::MAX as u64;
        save(&db, &snapshot, &link).unwrap();
        assert_eq!(saved(&db, &snapshot, true).unwrap(), [link]);
        snapshot.stamp.size += 1;
        let other = links("https://example.org/other", "https://example.org/file");
        assert!(save(&db, &snapshot, &other).is_err());
        let count: i64 = db
            .query_row("SELECT count(*) FROM download_origins", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn moves_match_by_identity_or_content_without_guessing_ambiguous_sources() {
        let directory = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        create_tables(&db).unwrap();
        let original = directory.path().join("download.zip");
        let renamed = directory.path().join("renamed.zip");
        let copied = directory.path().join("copied.zip");
        let unidentified = directory.path().join("unidentified.zip");
        fs::write(&original, "downloaded bytes").unwrap();
        let link = links("https://one.example/item", "https://one.example/file.zip");
        save(&db, &Snapshot::read(&original).unwrap(), &link).unwrap();

        fs::rename(&original, &renamed).unwrap();
        fs::copy(&renamed, &copied).unwrap();
        fs::copy(&renamed, &unidentified).unwrap();
        assert_eq!(lookup(&db, &renamed, true).unwrap(), link.page);
        assert_eq!(lookup(&db, &copied, false).unwrap(), link.file);

        let other_download = directory.path().join("from-elsewhere.zip");
        fs::copy(&renamed, &other_download).unwrap();
        let other = links("https://two.example/item", "https://two.example/file.zip");
        save(&db, &Snapshot::read(&other_download).unwrap(), &other).unwrap();
        assert_eq!(lookup(&db, &other_download, true).unwrap(), other.page);
        assert!(lookup(&db, &copied, true).is_err());
        let ambiguous = lookup(&db, &unidentified, true).unwrap_err().to_string();
        assert!(ambiguous.contains("несколько") || ambiguous.contains("Multiple"));

        fs::write(&copied, "changed data").unwrap();
        assert!(lookup(&db, &copied, true).is_err());
        assert!(web_url("file:///tmp/index.html").is_empty());
        assert!(web_url("https://user:password@example.test/path").is_empty());
    }

    #[test]
    fn service_menu_covers_single_local_files_and_respects_existing_entries() {
        let directory = tempfile::tempdir().unwrap();
        let desktop = directory.path().join(MENU_NAME);
        let application = directory.path().join("Downloads Triage %.AppImage");
        fs::write(&application, "").unwrap();
        write_menu(&desktop, &application).unwrap();
        let content = fs::read_to_string(&desktop).unwrap();
        assert!(content.contains("MimeType=all/allfiles;"));
        assert!(content.contains("X-KDE-Protocols=file"));
        assert!(content.contains("%%.AppImage\" --open-download-page %f"));
        assert_eq!(
            fs::metadata(&desktop).unwrap().permissions().mode() & 0o777,
            0o700
        );
        remove_menu(&desktop).unwrap();
        assert!(!desktop.exists());
        fs::write(&desktop, "user data").unwrap();
        assert!(write_menu(&desktop, &application).is_err());
    }

    #[test]
    fn flatpak_service_menu_uses_flatpak_run() {
        let directory = tempfile::tempdir().unwrap();
        let desktop = directory.path().join(MENU_NAME);
        write_flatpak_menu(&desktop, "net.skyarse.DownloadsTriage").unwrap();
        let content = fs::read_to_string(&desktop).unwrap();
        let page_exec = "Exec=flatpak run net.skyarse.DownloadsTriage --open-download-page %f";
        let file_exec = "Exec=flatpak run net.skyarse.DownloadsTriage --open-download-file-url %f";
        assert!(content.contains(page_exec));
        assert!(content.contains(file_exec));
        assert!(write_flatpak_menu(&desktop, "invalid id").is_err());
    }

    #[test]
    fn numeric_filenames_rename_cleanly_from_page_and_episode_titles() {
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_133337474.mp4"),
                "О моём перерождении в меч (второй сезон) — 6 серия",
                &[],
            )
            .unwrap(),
            "О моём перерождении в меч (второй сезон) — 6 серия.mp4"
        );
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/133337474 (2).mp4"),
                "О моём перерождении в меч [1-11 из 12] | AnimeVost",
                &[],
            )
            .unwrap(),
            "О моём перерождении в меч [133337474].mp4"
        );
        assert_eq!(
            numeric_renamed_filename(Path::new("/tmp/report_2026.pdf"), "Annual Report", &[]),
            None
        );
        assert_eq!(
            numeric_renamed_filename(Path::new("/tmp/1080.mp4"), "Short Number", &[]),
            None
        );

        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("_1070765499.mp4");
        let second = dir.path().join("_1070765500.mp4");
        fs::write(&first, b"ep1").unwrap();
        fs::write(&second, b"ep1-dup").unwrap();
        let rename = |path: &Path| {
            let name = numeric_renamed_filename(path, "Аниме — 1 серия", &[]).unwrap();
            maybe_rename_in_place(path, name).unwrap()
        };
        let renamed_first = rename(&first);
        assert_eq!(renamed_first, dir.path().join("Аниме — 1 серия.mp4"));
        assert!(!first.exists() && renamed_first.is_file());
        let renamed_second = rename(&second);
        assert_eq!(renamed_second, dir.path().join("Аниме — 1 серия (2).mp4"));
        assert!(!second.exists() && renamed_second.is_file());

        // Word-boundary check: "Новая" contains "ова" but is NOT an OVA marker
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_133337474.mp4"),
                "[TV-2] Новая жизнь в другом мире [1-12 из 12]",
                &[],
            )
            .unwrap(),
            "[TV-2] Новая жизнь в другом мире [133337474].mp4"
        );
        // UTF-8 byte cap <= 255 NAME_MAX even for 120+ Cyrillic chars
        let long_cyrillic = "Оченьдлинноеназваниеанимепроперерождение".repeat(5);
        let renamed_long =
            numeric_renamed_filename(Path::new("/tmp/_133337474.mp4"), &long_cyrillic, &[])
                .unwrap();
        assert!(renamed_long.to_string_lossy().len() <= 200);
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_133337474.mp4"),
                "О моём перерождении в меч — S02E06",
                &[],
            )
            .unwrap(),
            "О моём перерождении в меч — S02E06.mp4"
        );
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_133337474.mp4"),
                "Вечная воля — 4 сезон 01 серия",
                &[],
            )
            .unwrap(),
            "Вечная воля — 4 сезон 01 серия.mp4"
        );
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_720_1301427092.mp4"),
                "Изгнанный рыцарь — 1 сезон 26 серия",
                &[],
            )
            .unwrap(),
            "Изгнанный рыцарь — 1 сезон 26 серия.mp4"
        );
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_1080p_822595566 (2).mp4"),
                "Аниме без номера",
                &[],
            )
            .unwrap(),
            "Аниме без номера [822595566].mp4"
        );
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_hd_822595566.mp4"),
                "Аниме — 1 сезон 02 серия",
                &[],
            )
            .unwrap(),
            "Аниме — 1 сезон 02 серия.mp4"
        );
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_720_822595566(1).mp4"),
                "Аниме — 1 сезон 03 серия",
                &[],
            )
            .unwrap(),
            "Аниме — 1 сезон 03 серия.mp4"
        );
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_133337474(2).mp4"),
                "Аниме без указания номера",
                &[],
            )
            .unwrap(),
            "Аниме без указания номера [133337474].mp4"
        );
        assert_eq!(
            numeric_renamed_filename(
                Path::new("/tmp/_hd_720_822595566.mp4"),
                "Аниме — 2 сезон 01 серия",
                &[],
            )
            .unwrap(),
            "Аниме — 2 сезон 01 серия.mp4"
        );
        assert_eq!(
            numeric_renamed_filename(Path::new("/tmp/_720_movie.mp4"), "Some Movie", &[]),
            None
        );
        assert_eq!(
            numeric_renamed_filename(Path::new("/tmp/2026_123456.mp4"), "Date Video", &[]),
            None
        );
    }

    #[test]
    fn instant_rename_respects_exclusions_and_setup_complete() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("_133337474.mp4");
        fs::write(&file, b"video").unwrap();
        let stamp = Stamp::of(&fs::metadata(&file).unwrap());
        let history = dir.path().join("history.sqlite3");
        let db = Connection::open(&history).unwrap();
        db.execute_batch(
            "CREATE TABLE manual_only(path BLOB PRIMARY KEY);
             CREATE TABLE deferred(path BLOB PRIMARY KEY);",
        )
        .unwrap();
        let allowed = |config: &Config| {
            can_instant_rename_with_settings(&file, Some("v14.vost.pw"), &stamp, config, &history)
        };
        let mut config = Config::initial();
        config.root = dir.path().into();
        config.mode = "automatic".into();
        assert!(!allowed(&config));
        config.setup_complete = true;
        config.exclusions.push(core::Condition {
            extensions: vec!["mp4".into()],
            domain: "vost.pw".into(),
            ..Default::default()
        });
        assert!(!allowed(&config));
        config.exclusions.pop();
        assert!(allowed(&config));
        for table in ["deferred", "manual_only"] {
            db.execute(
                &format!("INSERT INTO {table}(path) VALUES(?1)"),
                [bytes(&file)],
            )
            .unwrap();
            assert!(!allowed(&config));
            db.execute(&format!("DELETE FROM {table}"), []).unwrap();
            assert!(allowed(&config));
        }
        fs::write(dir.path().join("_133337474.mp4.aria2"), b"paused").unwrap();
        assert!(!allowed(&config));
    }

    #[test]
    fn instant_rename_honors_queue_marks_for_the_current_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Downloads");
        fs::create_dir(&root).unwrap();
        let file = root.join("123456.png");
        fs::write(&file, b"original").unwrap();
        let state = dir.path().join("state");
        let history = state.join("history.sqlite3");
        let mut config = Config::initial();
        config.root = dir.path().join("Other");
        config.sources.push(core::Source {
            path: root.clone(),
            automatic: true,
            only_new: true,
        });
        config.mode = "automatic".into();
        config.setup_complete = true;
        let allowed = |config: &Config| {
            let stamp = Stamp::of(&fs::metadata(&file).unwrap());
            can_instant_rename_with_settings(&file, None, &stamp, config, &history)
        };
        assert!(!allowed(&config));
        assert!(!history.exists());
        fs::create_dir(&state).unwrap();
        drop(Connection::open(&history).unwrap());
        assert!(!allowed(&config));
        let engine = core::Engine::open(&dir.path().join("config"), &state).unwrap();
        let db = &engine.db;
        assert!(allowed(&config));
        let volume = core::volume_id(&root).unwrap();
        for table in ["deferred", "manual_only"] {
            let identity = core::mark_identity(&volume, &fs::metadata(&file).unwrap());
            db.execute(
                &format!("INSERT INTO {table}(path) VALUES(?1)"),
                [bytes(&file)],
            )
            .unwrap();
            assert!(!allowed(&config));
            db.execute(&format!("UPDATE {table} SET identity=?1"), [&identity])
                .unwrap();
            fs::write(&file, b"ordinary edit").unwrap();
            assert!(!allowed(&config));
            let replacement = root.join("new.part");
            fs::write(&replacement, b"replacement").unwrap();
            fs::rename(&replacement, &file).unwrap();
            assert!(allowed(&config));
        }
        let metadata = fs::metadata(&file).unwrap();
        let stamp = Stamp::of(&metadata);
        let id = core::file_identity(&volume, &metadata);
        db.execute(
            "INSERT INTO existing_files(root,path,identity) VALUES(?1,?2,?3)",
            params![bytes(&root), bytes(&file), id],
        )
        .unwrap();
        assert!(!allowed(&config));
        db.execute(
            "UPDATE existing_files SET identity=?1",
            [format!("{}:{}", stamp.dev, stamp.ino)],
        )
        .unwrap();
        assert!(!allowed(&config));
        if let Some(birth) = core::created_ns(&metadata) {
            db.execute("UPDATE existing_files SET created_ns=?1", [birth - 1])
                .unwrap();
            assert!(allowed(&config));
        }
        db.execute("ALTER TABLE existing_files DROP COLUMN created_ns", [])
            .unwrap();
        assert!(!allowed(&config));
        config.sources[0].only_new = false;
        assert!(allowed(&config));
        engine.source_entries(&root).unwrap();
        let offline = dir.path().join("offline");
        fs::rename(&root, &offline).unwrap();
        fs::create_dir(&root).unwrap();
        fs::write(&file, b"on a different disk").unwrap();
        assert!(!allowed(&config));
        fs::rename(&root, dir.path().join("other-disk")).unwrap();
        fs::rename(&offline, &root).unwrap();
        assert!(allowed(&config));
        config.sources[0].automatic = false;
        assert!(!allowed(&config));
    }
}
