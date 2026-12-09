use super::{bytes, host_command, Snapshot, Stamp};
use anyhow::{bail, ensure, Context, Result};
use cxx_qt_lib::QUrl;
use rusqlite::{params, Connection, OpenFlags};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::OpenOptionsExt,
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

pub(super) fn origin_for_file(
    db: &Connection,
    path: &Path,
    stamp: &Stamp,
) -> Option<(String, String)> {
    if let Ok(found) = matching_current_stamp(db, stamp) {
        if let Some(link) = found.into_iter().next() {
            return Some((web_url(&link.page), web_url(&link.file)));
        }
    }
    db.query_row(
        "SELECT o.page,o.url FROM download_locations l
         JOIN download_origins o ON o.rowid=l.origin
         WHERE l.path=?1 AND o.size=?2 AND o.mtime=?3 AND o.ns=?4
         ORDER BY o.rowid DESC LIMIT 1",
        params![bytes(path), stamp.size, stamp.mtime, stamp.mtime_ns],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )
    .ok()
    .map(|(page, file)| (web_url(&page), web_url(&file)))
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
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
    create_tables(&db)?;
    Ok(db)
}

pub(super) fn database() -> Result<Connection> {
    let directory = dirs::data_local_dir()
        .context("Не найдена папка данных")?
        .join("downloads-triage");
    database_in(&directory)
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
            origin INTEGER PRIMARY KEY, path BLOB NOT NULL);",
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

pub(crate) fn record(path: &Path, page: &str, file: &str, size: Option<u64>) -> Result<()> {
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
    let snapshot = Snapshot::read(&path)?;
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
    let mut db = database()?;
    let transaction = db.transaction()?;
    let origin = save(&transaction, &snapshot, &links)?;
    transaction.execute(
        "INSERT OR IGNORE INTO download_locations(origin,path) VALUES(?1,?2)",
        params![origin, bytes(&path)],
    )?;
    transaction.commit()?;
    Ok(())
}

pub(super) fn carry_in(state_directory: &Path, source: &Snapshot, target: &Snapshot) -> Result<()> {
    if !source.directory
        && crate::browser_bridge::path_exists(&state_directory.join("download-origins.sqlite3"))?
    {
        let db = database_in(state_directory)?;
        for links in saved(&db, source, true)? {
            save(&db, target, &links)?;
        }
    }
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
        known = saved(db, &snapshot, true)?;
        if let [links] = known.as_slice() {
            save(db, &snapshot, links)?;
        }
        if known.is_empty() {
            known = saved(db, &snapshot, false)?;
        }
    }
    let mut urls = known
        .into_iter()
        .map(|link| if as_page { link.page } else { link.file })
        .map(|url| web_url(&url))
        .collect::<Vec<_>>();
    urls.sort();
    urls.dedup();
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
        host_command("/usr/bin/xdg-open")
            .arg(url)
            .status()?
            .success(),
        "{}",
        crate::i18n::text(lang, "err.browser_open_failed")
    );
    Ok(())
}

fn menu() -> Result<PathBuf> {
    Ok(dirs::data_local_dir()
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
        let executable = crate::browser_bridge::executable()?;
        ensure!(
            !crate::browser_bridge::path_exists(&path)? || managed(&path),
            "Существующая запись Dolphin создана другим приложением"
        );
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

fn write_menu(target: &Path, executable: &Path) -> Result<()> {
    ensure!(
        !crate::browser_bridge::path_exists(target)? || managed(target),
        "Существующая запись Dolphin создана другим приложением"
    );
    let executable = crate::autostart::executable_argument(executable)?;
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
Exec=/usr/bin/env -- {executable} --open-download-page %f

[Desktop Action OpenDownloadFileURL]
Name=Open File Download Link
Name[ru]=Открыть ссылку на файл
Icon=insert-link
Exec=/usr/bin/env -- {executable} --open-download-file-url %f
"#
    );
    crate::browser_bridge::refresh_file(target, text.as_bytes(), 0o700)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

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
}
