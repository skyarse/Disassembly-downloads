use anyhow::{bail, ensure, Context, Result};
use fs2::FileExt;
use globset::GlobBuilder;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    ffi::{CString, OsString},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub(crate) mod download_origin;
mod media;
mod moves;
mod payload;
pub(crate) mod reverse_download;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    pub extensions: Vec<String>,
    pub pattern: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub domain: String,
}
impl Condition {
    #[cfg(test)]
    fn validate(&self) -> Result<()> {
        self.validate_for(crate::i18n::configured_language())
    }
    fn validate_for(&self, lang: &str) -> Result<()> {
        ensure!(
            !self.extensions.is_empty() || !self.pattern.is_empty() || !self.domain.is_empty(),
            "{}",
            crate::i18n::text(lang, "err.condition_empty")
        );
        for ext in &self.extensions {
            ensure!(
                !ext.split('.').any(str::is_empty) && !ext.contains(['/', '\\', '*', '?']),
                "{}",
                crate::i18n::text(lang, "err.condition_extension")
            );
        }
        if !self.pattern.is_empty() {
            self.glob()?;
        }
        if !self.domain.is_empty() {
            let domain = self.domain.trim();
            ensure!(
                domain == self.domain
                    && !domain.starts_with('.')
                    && !domain.ends_with('.')
                    && !domain.contains("..")
                    && !domain.chars().any(|ch| {
                        ch.is_whitespace()
                            || ch.is_control()
                            || matches!(ch, '/' | '\\' | ':' | '*' | '?')
                    }),
                "{}",
                crate::i18n::text(lang, "err.condition_domain")
            );
        }
        Ok(())
    }
    fn glob(&self) -> Result<globset::GlobMatcher> {
        Ok(GlobBuilder::new(&self.pattern)
            .case_insensitive(true)
            .literal_separator(true)
            .build()?
            .compile_matcher())
    }
    pub fn matches(&self, path: &Path) -> bool {
        self.matches_with_origin(path, None)
    }
    pub fn matches_with_origin(&self, path: &Path, origin_host: Option<&str>) -> bool {
        let ext_ok = self.extensions.is_empty()
            || path.file_name().is_some_and(|name| {
                let name = name.as_bytes();
                self.extensions.iter().any(|extension| {
                    let extension = extension.as_bytes();
                    let start = name.len().saturating_sub(extension.len());
                    start > 1
                        && name[start - 1] == b'.'
                        && name[start..].eq_ignore_ascii_case(extension)
                })
            });
        let name_ok = self.pattern.is_empty()
            || self
                .glob()
                .is_ok_and(|g| g.is_match(path.file_name().unwrap_or_default()));
        let domain_ok = self.domain.is_empty()
            || origin_host.is_some_and(|host| {
                let target = self.domain.to_ascii_lowercase();
                let host = host.to_ascii_lowercase();
                host == target || host.ends_with(&format!(".{target}"))
            });
        ext_ok && name_ok && domain_ok
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Category {
    pub id: String,
    pub name: String,
    pub folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub condition: Condition,
    pub category_id: String,
    pub action: String,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub seasons: bool,
}
fn is_false(value: &bool) -> bool {
    !*value
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub path: PathBuf,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default)]
    pub only_new: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    pub root: PathBuf,
    #[serde(default = "default_root_automatic")]
    pub root_automatic: bool,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default)]
    pub only_new: bool,
    pub categories: Vec<Category>,
    pub rules: Vec<Rule>,
    pub exclusions: Vec<Condition>,
    #[serde(default = "manual_mode")]
    pub mode: String,
    #[serde(default = "system_theme")]
    pub theme: String,
    #[serde(default = "system_language")]
    pub language: String,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default = "default_rename_numeric")]
    pub rename_numeric_from_page: bool,
    #[serde(default = "legacy_setup_complete")]
    pub setup_complete: bool,
}
fn manual_mode() -> String {
    "manual".into()
}
fn default_root_automatic() -> bool {
    true
}
fn default_rename_numeric() -> bool {
    true
}
fn system_theme() -> String {
    "system".into()
}
fn system_language() -> String {
    "system".into()
}
fn legacy_setup_complete() -> bool {
    true
}
impl Config {
    fn initial() -> Self {
        Self::initial_for(crate::i18n::detect_system_language(), system_language())
    }
    fn initial_for(catalog_lang: &str, language: String) -> Self {
        let pictures = crate::i18n::text(catalog_lang, "default.category.pictures");
        let documents = crate::i18n::text(catalog_lang, "default.category.documents");
        let music = crate::i18n::text(catalog_lang, "default.category.music");
        Self {
            version: 1,
            mode: manual_mode(),
            theme: system_theme(),
            language,
            autostart: false,
            rename_numeric_from_page: true,
            setup_complete: false,
            root_automatic: true,
            sources: Vec::new(),
            only_new: false,
            root: dirs::download_dir()
                .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Downloads")),
            categories: vec![
                Category {
                    id: "pictures".into(),
                    name: pictures.clone(),
                    folder: pictures,
                    device: None,
                    volume: None,
                },
                Category {
                    id: "documents".into(),
                    name: documents.clone(),
                    folder: documents,
                    device: None,
                    volume: None,
                },
                Category {
                    id: "music".into(),
                    name: music.clone(),
                    folder: music,
                    device: None,
                    volume: None,
                },
            ],
            rules: vec![
                Rule {
                    id: "pictures".into(),
                    name: crate::i18n::text(catalog_lang, "default.rule.pictures"),
                    condition: Condition {
                        extensions: vec![
                            "png".into(),
                            "jpg".into(),
                            "jpeg".into(),
                            "webp".into(),
                            "avif".into(),
                        ],
                        pattern: String::new(),
                        domain: String::new(),
                    },
                    category_id: "pictures".into(),
                    action: "move".into(),
                    active: true,
                    source: None,
                    seasons: false,
                },
                Rule {
                    id: "documents".into(),
                    name: crate::i18n::text(catalog_lang, "default.rule.documents"),
                    condition: Condition {
                        extensions: vec!["pdf".into(), "docx".into(), "odt".into(), "txt".into()],
                        pattern: String::new(),
                        domain: String::new(),
                    },
                    category_id: "documents".into(),
                    action: "move".into(),
                    active: true,
                    source: None,
                    seasons: false,
                },
                Rule {
                    id: "music".into(),
                    name: crate::i18n::text(catalog_lang, "default.rule.music"),
                    condition: Condition {
                        extensions: vec!["flac".into(), "mp3".into(), "ogg".into(), "opus".into()],
                        pattern: String::new(),
                        domain: String::new(),
                    },
                    category_id: "music".into(),
                    action: "move".into(),
                    active: true,
                    source: None,
                    seasons: false,
                },
            ],
            exclusions: vec![Condition {
                extensions: Vec::new(),
                pattern: ".*".into(),
                domain: String::new(),
            }],
        }
    }
    pub fn validate(&self) -> Result<()> {
        let lang = crate::i18n::resolve_language(&self.language);
        ensure!(
            self.version == 1,
            "{}",
            crate::i18n::text(lang, "err.unsupported_version")
        );
        ensure!(
            ["manual", "automatic", "paused"].contains(&self.mode.as_str()),
            "{}",
            crate::i18n::text(lang, "err.unknown_mode")
        );
        ensure!(
            ["system", "light", "dark"].contains(&self.theme.as_str()),
            "{}",
            crate::i18n::text(lang, "err.unknown_theme")
        );
        ensure!(
            ["system", "en", "ru"].contains(&self.language.as_str()),
            "{}",
            crate::i18n::text(lang, "err.unknown_language")
        );
        ensure!(
            self.root.is_absolute() && self.sources.iter().all(|source| source.path.is_absolute()),
            "{}",
            crate::i18n::text(lang, "err.choose_downloads_folder")
        );
        let mut roots = vec![self.root.as_path()];
        for source in &self.sources {
            ensure!(
                roots
                    .iter()
                    .all(|root| !source.path.starts_with(root) && !root.starts_with(&source.path)),
                "{}",
                crate::i18n::text(lang, "err.overlapping_sources")
            );
            roots.push(&source.path);
        }
        let mut ids = HashSet::new();
        for category in &self.categories {
            ensure!(
                !category.id.is_empty() && ids.insert(&category.id),
                "{}",
                crate::i18n::text(lang, "err.category_duplicate_id")
            );
            ensure!(
                !category.name.trim().is_empty(),
                "{}",
                crate::i18n::text(lang, "err.category_empty_name")
            );
            let folder = Path::new(&category.folder);
            if folder.is_absolute() && (category.volume.is_some() || category.device.is_some()) {
                ensure!(
                    folder.parent().is_some(),
                    "{}",
                    crate::i18n::text(lang, "err.category_drive_root")
                );
                ensure!(
                    self.watched_folders().all(|source| folder != source.path),
                    "{}",
                    crate::i18n::text(lang, "err.category_matches_source")
                );
            } else {
                relative_destination_for(&self.root, folder, lang)?;
            }
        }
        let mut rules = HashSet::new();
        for rule in &self.rules {
            ensure!(
                !rule.id.is_empty() && rules.insert(&rule.id),
                "{}",
                crate::i18n::text(lang, "err.rule_duplicate_id")
            );
            ensure!(
                !rule.name.trim().is_empty(),
                "{}",
                crate::i18n::text(lang, "err.rule_empty_name")
            );
            ensure!(
                ids.contains(&rule.category_id),
                "{}",
                crate::i18n::text(lang, "err.rule_missing_category")
            );
            ensure!(
                ["move", "suggest"].contains(&rule.action.as_str()),
                "{}",
                crate::i18n::text(lang, "err.rule_unknown_action")
            );
            rule.condition.validate_for(lang)?;
            ensure!(
                rule.source
                    .as_ref()
                    .is_none_or(|source| source.is_absolute()),
                "{}",
                crate::i18n::text(lang, "err.rule_invalid_source")
            );
        }
        for exclusion in &self.exclusions {
            exclusion.validate_for(lang)?;
        }
        Ok(())
    }
    #[cfg(test)]
    fn decision(&self, path: &Path) -> Option<(&Rule, &Category)> {
        self.decision_with_origin(path, None)
    }
    fn decision_with_origin(
        &self,
        path: &Path,
        origin_host: Option<&str>,
    ) -> Option<(&Rule, &Category)> {
        if self
            .exclusions
            .iter()
            .any(|c| c.matches_with_origin(path, origin_host))
        {
            return None;
        }
        let rule = self.rules.iter().find(|r| {
            r.active
                && r.source
                    .as_deref()
                    .is_none_or(|source| path.parent() == Some(source))
                && r.condition.matches_with_origin(path, origin_host)
        })?;
        let category = self.categories.iter().find(|c| c.id == rule.category_id)?;
        Some((rule, category))
    }
    fn watched_folders(&self) -> impl Iterator<Item = Source> + '_ {
        std::iter::once(Source {
            path: self.root.clone(),
            automatic: self.root_automatic,
            only_new: self.only_new,
        })
        .chain(self.sources.iter().cloned())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
}
impl Stamp {
    fn of(meta: &fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime: meta.mtime(),
            mtime_ns: meta.mtime_nsec(),
            ctime: meta.ctime(),
            ctime_ns: meta.ctime_nsec(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Snapshot {
    stamp: Stamp,
    hash: String,
    #[serde(default, skip_serializing_if = "is_false")]
    directory: bool,
}
impl Snapshot {
    fn read(path: &Path) -> Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.is_dir() {
            return payload::directory_snapshot(path, &metadata);
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let before = file.metadata()?;
        ensure!(before.is_file(), "Разрешены только обычные файлы");
        let mut digest = Sha256::new();
        let mut buffer = vec![0u8; 1_048_576];
        loop {
            let count = match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            digest.update(&buffer[..count]);
        }
        let after = file.metadata()?;
        ensure!(
            Stamp::of(&before) == Stamp::of(&after),
            "Файл изменился во время проверки"
        );
        let stamp = Stamp::of(&after);
        ensure!(
            Stamp::of(&fs::symlink_metadata(path)?) == stamp,
            "Файл был подменён"
        );
        Ok(Self {
            stamp,
            hash: format!("{:x}", digest.finalize()),
            directory: false,
        })
    }
    fn verify_stamp(&self, path: &Path) -> Result<()> {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_dir() == self.directory && Stamp::of(&metadata) == self.stamp,
            "{}",
            crate::i18n::text(crate::i18n::configured_language(), "err.file_changed")
        );
        Ok(())
    }
    fn verify(&self, path: &Path) -> Result<()> {
        let current = Self::read(path)?;
        ensure!(
            current.stamp == self.stamp && current.hash == self.hash,
            "{}",
            crate::i18n::text(crate::i18n::configured_language(), "err.file_changed")
        );
        Ok(())
    }
    fn same_content(&self, other: &Self) -> bool {
        self.same_payload(other)
            && self.stamp.dev == other.stamp.dev
            && self.stamp.ino == other.stamp.ino
            && self.stamp.size == other.stamp.size
            && self.stamp.mtime == other.stamp.mtime
            && self.stamp.mtime_ns == other.stamp.mtime_ns
    }
    fn same_payload(&self, other: &Self) -> bool {
        self.directory == other.directory
            && self.hash == other.hash
            && (self.directory || self.stamp.size == other.stamp.size)
    }
}
#[derive(Clone)]
struct Pending {
    path: PathBuf,
    snapshot: Option<Snapshot>,
    companions: Vec<PathBuf>,
}
#[derive(Clone)]
struct PlannedEntry {
    source: PathBuf,
    destination: PathBuf,
    snapshot: Snapshot,
    device: u64,
}
struct MoveGroup {
    token: String,
    folder: String,
    entries: Vec<PlannedEntry>,
}
struct MovePlan {
    id: u64,
    groups: Vec<MoveGroup>,
    bundle: bool,
}
pub struct Engine {
    pub config: Config,
    config_path: PathBuf,
    state_directory: PathBuf,
    db: Connection,
    _lock: File,
    _shared_lock: Option<File>,
    pending: HashMap<String, Pending>,
    observed: HashMap<PathBuf, (Stamp, Instant)>,
    snapshots: HashMap<PathBuf, Snapshot>,
    tokens: HashMap<PathBuf, (Stamp, String)>,
    pause_guard: Arc<AtomicBool>,
    queue: Vec<Value>,
    sequence: u64,
    message: String,
    rule_test: Vec<String>,
    source_errors: Vec<String>,
    directories: HashSet<PathBuf>,
    preview: Option<MovePlan>,
    duplicates: Vec<String>,
    startup_warning: Option<String>,
    first_run: bool,
}
impl Drop for Engine {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self._lock);
        if let Some(shared_lock) = &self._shared_lock {
            let _ = FileExt::unlock(shared_lock);
        }
    }
}
fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}
fn unescape_mountinfo(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let mut oct = String::new();
            for _ in 0..3 {
                if let Some(d) = chars.next() {
                    oct.push(d);
                }
            }
            if oct.len() == 3 {
                if let Ok(code) = u8::from_str_radix(&oct, 8) {
                    output.push(code as char);
                    continue;
                }
            }
            output.push('\\');
            output.push_str(&oct);
        } else {
            output.push(ch);
        }
    }
    output
}
fn device_uuid(source: &str) -> Option<String> {
    if !source.starts_with("/dev/") {
        return None;
    }
    let target = Path::new(source).canonicalize().ok()?;
    let entries = fs::read_dir("/dev/disk/by-uuid").ok()?;
    for entry in entries.flatten() {
        if entry.path().canonicalize().ok().as_deref() == Some(target.as_path()) {
            return Some(entry.file_name().to_string_lossy().into_owned());
        }
    }
    None
}
pub(crate) fn volume_id(path: &Path) -> Result<String> {
    let meta = fs::metadata(path)?;
    let dev = meta.dev();
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let fsid = vfs.f_fsid;
    let major = ((dev & 0x0000_0000_000f_ff00) >> 8) | ((dev & 0xffff_f000_0000_0000) >> 32);
    let minor = (dev & 0x0000_0000_0000_00ff) | ((dev & 0x0000_0fff_fff0_0000) >> 12);
    let dev_key = format!("{major}:{minor}");
    if let Ok(mountinfo) = fs::read_to_string("/proc/self/mountinfo") {
        let mut fallback: Option<String> = None;
        let mut best: Option<(usize, String)> = None;
        for line in mountinfo.lines() {
            let Some((before, after)) = line.split_once(" - ") else {
                continue;
            };
            let left: Vec<&str> = before.split(' ').collect();
            let right: Vec<&str> = after.split(' ').collect();
            if left.len() >= 5 && right.len() >= 2 && left[2] == dev_key {
                let root = left[3];
                let mount_point = left[4];
                let fstype = right[0];
                let source = right[1];
                let value = if fsid != 0 {
                    format!("fsid:{fstype}:{fsid:x}:{root}")
                } else if let Some(uuid) = device_uuid(source) {
                    format!("uuid:{fstype}:{uuid}:{root}")
                } else {
                    format!("mount:{fstype}:{source}:{mount_point}:{root}")
                };
                if fallback.is_none() {
                    fallback = Some(value.clone());
                }
                let unescaped = unescape_mountinfo(mount_point);
                let mp = Path::new(&unescaped);
                if canonical.starts_with(mp) {
                    let len = unescaped.len();
                    if best.as_ref().is_none_or(|(best_len, _)| len > *best_len) {
                        best = Some((len, value));
                    }
                }
            }
        }
        if let Some((_, value)) = best {
            return Ok(value);
        }
        if let Some(value) = fallback {
            return Ok(value);
        }
    }
    if fsid != 0 {
        Ok(format!("fsid:{fsid:x}"))
    } else {
        Ok(format!("dev:{dev}"))
    }
}
pub(crate) fn host_command(program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    let appdir = std::env::var_os("APPDIR").map(|value| value.to_string_lossy().into_owned());
    let in_appimage = std::env::var_os("APPIMAGE").is_some() || appdir.is_some();
    if in_appimage {
        command.env_remove("QT_QUICK_CONTROLS_STYLE");
        command.env_remove("QT_QPA_PLATFORM_PLUGIN_PATH");
        for variable in [
            "LD_LIBRARY_PATH",
            "QT_PLUGIN_PATH",
            "QML2_IMPORT_PATH",
            "QML_IMPORT_PATH",
            "XDG_DATA_DIRS",
        ] {
            match (std::env::var_os(variable), appdir.as_deref()) {
                (Some(value), Some(prefix)) if !prefix.is_empty() => {
                    let kept = std::env::split_paths(&value)
                        .filter(|entry| !entry.starts_with(prefix))
                        .collect::<Vec<_>>();
                    if kept.is_empty() {
                        command.env_remove(variable);
                    } else if let Ok(joined) = std::env::join_paths(kept) {
                        command.env(variable, joined);
                    }
                }
                (Some(_), None) if variable != "XDG_DATA_DIRS" => {
                    command.env_remove(variable);
                }
                _ => {}
            }
        }
    }
    command
}
pub(crate) fn spawn_reaped(command: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    let _ = std::thread::Builder::new()
        .name("reap-child".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}
pub(crate) fn gvariant_string(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('\'', "\\'")
        .replace('\r', "")
        .replace('\n', " ");
    format!("'{escaped}'")
}
fn file_identity(volume: &str, metadata: &fs::Metadata) -> String {
    format!("{volume}:{}", metadata.ino())
}
fn from_bytes(value: Vec<u8>) -> PathBuf {
    OsString::from_vec(value).into()
}
pub(super) fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}
fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}
fn temporary(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    [
        ".part",
        ".crdownload",
        ".download",
        ".tmp",
        ".partial",
        ".aria2",
    ]
    .iter()
    .any(|e| name.ends_with(e))
}
fn relative_destination_for<'a>(root: &Path, input: &'a Path, lang: &str) -> Result<&'a Path> {
    let relative = if input.is_absolute() {
        input
            .strip_prefix(root)
            .context(crate::i18n::text(lang, "err.destination_inside_root"))?
    } else {
        input
    };
    ensure!(
        relative.components().next().is_some(),
        "{}",
        crate::i18n::text(lang, "err.destination_subfolder")
    );
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(_))),
        "{}",
        crate::i18n::text(lang, "err.destination_invalid")
    );
    Ok(relative)
}
#[cfg(test)]
fn safe_destination(root: &Path, input: &Path, create: bool) -> Result<PathBuf> {
    safe_destination_for(root, input, create, crate::i18n::configured_language())
}
fn safe_destination_for(root: &Path, input: &Path, create: bool, lang: &str) -> Result<PathBuf> {
    let relative = relative_destination_for(root, input, lang)?;
    let mut path = root.to_path_buf();
    for part in relative.components() {
        let Component::Normal(name) = part else {
            bail!("{}", crate::i18n::text(lang, "err.destination_invalid"))
        };
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                ensure!(
                    meta.is_dir() && !meta.file_type().is_symlink(),
                    "{}",
                    crate::i18n::text(lang, "err.destination_symlink_or_file")
                );
                ensure!(
                    meta.dev() == fs::metadata(root)?.dev(),
                    "{}",
                    crate::i18n::text(lang, "err.destination_other_drive")
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    fs::create_dir(&path)?;
                    sync_dir(path.parent().unwrap())?;
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(path)
}
pub(super) fn rename_noreplace(source: &Path, destination: &Path) -> Result<()> {
    let source_parent = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(source.parent().context("Нет исходной папки")?)?;
    let destination_parent = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(destination.parent().context("Нет целевой папки")?)?;
    let source_name = CString::new(source.file_name().context("Нет имени")?.as_bytes())?;
    let destination_name = CString::new(destination.file_name().context("Нет имени")?.as_bytes())?;
    let result = unsafe {
        libc::renameat2(
            source_parent.as_raw_fd(),
            source_name.as_ptr(),
            destination_parent.as_raw_fd(),
            destination_name.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        if matches!(
            error.raw_os_error(),
            Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
        ) {
            if present(destination) {
                return Err(std::io::Error::from_raw_os_error(libc::EEXIST).into());
            }
            fs::rename(source, destination)?;
        } else {
            return Err(error.into());
        }
    }
    destination_parent.sync_all()?;
    source_parent.sync_all()?;
    Ok(())
}
impl Engine {
    pub fn open_default() -> Result<Self> {
        let config = dirs::config_dir()
            .context("Не найдена папка настроек")?
            .join("downloads-triage");
        let state = dirs::data_local_dir()
            .context("Не найдена папка данных")?
            .join("downloads-triage");
        let shared_lock = if crate::browser_bridge::is_flatpak_sandbox_path(&state) {
            if let Some(host_data) = crate::browser_bridge::host_data_local_dir() {
                let shared_dir = host_data.join("downloads-triage");
                fs::create_dir_all(&shared_dir)?;
                let lock = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(shared_dir.join("instance.lock"))?;
                let startup_lang = crate::i18n::configured_language();
                lock.try_lock_exclusive()
                    .context(crate::i18n::text(startup_lang, "err.already_running"))?;
                Some(lock)
            } else {
                None
            }
        } else {
            None
        };
        let mut engine = Self::open(&config, &state)?;
        engine._shared_lock = shared_lock;
        let autostart_dir = engine.autostart_directory()?;
        let lang = crate::i18n::resolve_language(&engine.config.language);
        engine.config.autostart = crate::autostart::enabled(&autostart_dir);
        if engine.config.autostart {
            let autostart_result = if let Some(app_id) = crate::browser_bridge::flatpak_app_id() {
                crate::autostart::set_flatpak(&autostart_dir, &app_id, true)
            } else if let Ok(executable) = crate::browser_bridge::executable() {
                crate::autostart::set(&autostart_dir, &executable, true)
            } else {
                Ok(())
            };
            if let Err(error) = autostart_result {
                let warning = crate::i18n::format(
                    lang,
                    "err.startup_autostart",
                    &[("error", format!("{error:#}"))],
                );
                eprintln!("{warning}");
                engine.startup_warning = Some(warning);
            }
        }
        if download_origin::enabled() {
            if let Err(error) = download_origin::set_enabled(true) {
                let warning = crate::i18n::format(
                    lang,
                    "err.startup_browser",
                    &[("error", format!("{error:#}"))],
                );
                eprintln!("{warning}");
                engine.startup_warning = Some(warning);
            }
        }
        Ok(engine)
    }
    fn open(config_directory: &Path, state: &Path) -> Result<Self> {
        let startup_lang = crate::i18n::configured_language();
        fs::create_dir_all(config_directory)?;
        fs::create_dir_all(state)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(state.join("instance.lock"))?;
        lock.try_lock_exclusive()
            .context(crate::i18n::text(startup_lang, "err.already_running"))?;
        let config_path = config_directory.join("settings.json");
        let first_run = !config_path.exists();
        let config: Config = if first_run {
            Config::initial()
        } else {
            serde_json::from_slice(&fs::read(&config_path)?)
                .context(crate::i18n::text(startup_lang, "err.corrupt_settings"))?
        };
        let first_run = first_run || !config.setup_complete;
        let history_path = state.join("history.sqlite3");
        let db = Connection::open(&history_path)?;
        let _ = fs::set_permissions(&history_path, fs::Permissions::from_mode(0o600));
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS operations(id INTEGER PRIMARY KEY, created TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, source BLOB NOT NULL, destination BLOB NOT NULL, snapshot TEXT NOT NULL, state TEXT NOT NULL, message TEXT NOT NULL DEFAULT '');
            CREATE INDEX IF NOT EXISTS operations_state ON operations(state);
            CREATE TABLE IF NOT EXISTS manual_only(path BLOB PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS deferred(path BLOB PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS existing_files(root BLOB NOT NULL, path BLOB NOT NULL, identity TEXT NOT NULL, PRIMARY KEY(root,path));
            CREATE TABLE IF NOT EXISTS origin_transfers(
                id INTEGER PRIMARY KEY, source BLOB NOT NULL, destination BLOB NOT NULL,
                hash TEXT NOT NULL, before TEXT NOT NULL, after TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS origin_transfer_source ON origin_transfers(source, hash, id);
            CREATE TABLE IF NOT EXISTS batches(id INTEGER PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS batch_members(operation INTEGER PRIMARY KEY, batch INTEGER NOT NULL, group_head INTEGER NOT NULL, original_device TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS member_groups ON batch_members(group_head);
            CREATE INDEX IF NOT EXISTS member_batches ON batch_members(batch);
            CREATE TABLE IF NOT EXISTS copies(operation INTEGER PRIMARY KEY, direction TEXT NOT NULL, temporary BLOB NOT NULL, holding BLOB NOT NULL, fingerprint TEXT);")?;
        let mut engine = Self {
            config,
            config_path,
            state_directory: state.canonicalize()?,
            db,
            _lock: lock,
            _shared_lock: None,
            pending: HashMap::new(),
            observed: HashMap::new(),
            snapshots: HashMap::new(),
            tokens: HashMap::new(),
            pause_guard: Arc::new(AtomicBool::new(false)),
            queue: Vec::new(),
            sequence: 0,
            message: String::new(),
            rule_test: Vec::new(),
            source_errors: Vec::new(),
            directories: HashSet::new(),
            preview: None,
            duplicates: Vec::new(),
            startup_warning: None,
            first_run,
        };
        engine.recover()?;
        Ok(engine)
    }
    fn validate_watch_root(&self, root: &Path) -> Result<()> {
        let config_directory = self.config_path.parent().unwrap().canonicalize()?;
        ensure!(
            !root.starts_with(config_directory) && !root.starts_with(&self.state_directory),
            "Нельзя сортировать папки настроек и журнала приложения"
        );
        Ok(())
    }
    fn autostart_directory(&self) -> Result<PathBuf> {
        if crate::browser_bridge::flatpak_app_id().is_some() {
            let default_cfg = dirs::config_dir().map(|dir| dir.join("downloads-triage"));
            if default_cfg.as_deref() == self.config_path.parent() {
                if let Some(host) = crate::browser_bridge::host_config_dir() {
                    return Ok(host.join("autostart"));
                }
            }
        }
        Ok(self
            .config_path
            .parent()
            .and_then(Path::parent)
            .context("Не найдена папка автозапуска")?
            .join("autostart"))
    }
    fn persist(&mut self, mut config: Config) -> Result<()> {
        let lang = crate::i18n::resolve_language(&config.language);
        let previous = self.config.watched_folders().collect::<Vec<_>>();
        config.root = self.normalize_source(&config.root, &previous)?;
        for source in &mut config.sources {
            source.path = self.normalize_source(&source.path, &previous)?;
        }
        for rule in &mut config.rules {
            if let Some(source) = rule.source.as_ref() {
                if let Ok(canon) = source.canonicalize() {
                    rule.source = Some(canon);
                }
            }
        }
        for category in &mut config.categories {
            let folder = Path::new(&category.folder);
            if folder.is_absolute()
                && !folder.starts_with(&self.config.root)
                && !folder.starts_with(&config.root)
            {
                let canonical_folder = folder
                    .canonicalize()
                    .unwrap_or_else(|_| folder.to_path_buf());
                if canonical_folder.starts_with(&config.root) {
                    category.device = None;
                    category.volume = None;
                    category.folder =
                        relative_destination_for(&config.root, &canonical_folder, lang)?
                            .to_string_lossy()
                            .into_owned();
                    if config.root.is_dir() {
                        safe_destination_for(
                            &config.root,
                            Path::new(&category.folder),
                            false,
                            lang,
                        )?;
                    }
                    continue;
                }
                let previous = self.config.categories.iter().find(|old| {
                    old.id == category.id
                        && (old.folder == category.folder
                            || Path::new(&old.folder) == canonical_folder)
                });
                let keep_existing = category.volume.is_some() || category.device.is_some();
                if let Some(old) = previous.filter(|_| keep_existing) {
                    category.folder = canonical_folder.to_string_lossy().into_owned();
                    if old.volume.is_some() {
                        category.volume = old.volume.clone();
                        category.device = old.device;
                        continue;
                    }
                    if old.device.is_some() {
                        category.device = old.device;
                        category.volume = volume_id(&canonical_folder).ok();
                        continue;
                    }
                }
                let (device, volume) = self.external_volume(&canonical_folder, None, None)?;
                category.folder = canonical_folder.to_string_lossy().into_owned();
                category.device = Some(device);
                category.volume = Some(volume);
                continue;
            }
            category.device = None;
            category.volume = None;
            let base = if !folder.starts_with(&config.root) && folder.starts_with(&self.config.root)
            {
                &self.config.root
            } else {
                &config.root
            };
            category.folder = relative_destination_for(base, folder, lang)?
                .to_string_lossy()
                .into_owned();
            if config.root.is_dir() {
                safe_destination_for(&config.root, Path::new(&category.folder), false, lang)?;
            }
        }
        config.validate()?;
        if self.first_run || self.config.root != config.root {
            config.mode = manual_mode();
            if self.config.root != config.root {
                config.only_new = false;
            }
        }
        let mut needs_preview = config.categories.iter().any(|category| {
            (category.volume.is_some() || category.device.is_some())
                && !self.config.categories.iter().any(|previous| {
                    previous.id == category.id
                        && previous.folder == category.folder
                        && ((previous.volume.is_some() && previous.volume == category.volume)
                            || (previous.volume.is_none()
                                && previous.device.is_some()
                                && previous.device == category.device))
                })
        });
        for source in config.watched_folders() {
            let old = previous.iter().find(|old| old.path == source.path);
            if source.only_new && (self.first_run || !old.is_some_and(|old| old.only_new)) {
                self.record_existing_files(&source.path)?;
            }
            if old.is_some_and(|old| old.only_new && !source.only_new)
                || (source.automatic && !old.is_some_and(|old| old.automatic))
            {
                needs_preview = true;
            }
        }
        if needs_preview {
            config.mode = manual_mode();
        }
        config.setup_complete = true;
        self.write_settings(&config)?;
        if self.config.root != config.root {
            self.observed.clear();
            self.snapshots.clear();
            self.tokens.clear();
        }
        self.config = config;
        self.first_run = false;
        self.pending.clear();
        self.preview = None;
        self.prune_unwatched_entries()?;
        Ok(())
    }
    fn prune_unwatched_entries(&mut self) -> Result<()> {
        let watched: HashSet<PathBuf> = self
            .config
            .watched_folders()
            .map(|source| source.path)
            .collect();
        self.directories
            .retain(|path| path.parent().is_some_and(|parent| watched.contains(parent)));
        for table in ["deferred", "manual_only"] {
            let stale = self
                .db
                .prepare(&format!("SELECT path FROM {table}"))?
                .query_map([], |row| row.get::<_, Vec<u8>>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|raw| {
                    let path = from_bytes(raw.clone());
                    !path.parent().is_some_and(|parent| watched.contains(parent))
                })
                .collect::<Vec<_>>();
            if !stale.is_empty() {
                let mut delete = self
                    .db
                    .prepare(&format!("DELETE FROM {table} WHERE path=?1"))?;
                for raw in stale {
                    delete.execute([raw])?;
                }
            }
        }
        let stale_roots = self
            .db
            .prepare("SELECT DISTINCT root FROM existing_files")?
            .query_map([], |row| row.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|raw| !watched.contains(&from_bytes(raw.clone())))
            .collect::<Vec<_>>();
        if !stale_roots.is_empty() {
            let mut delete = self
                .db
                .prepare("DELETE FROM existing_files WHERE root=?1")?;
            for raw in stale_roots {
                delete.execute([raw])?;
            }
        }
        Ok(())
    }
    fn external_volume(
        &self,
        path: &Path,
        expected_volume: Option<&str>,
        expected_device: Option<u64>,
    ) -> Result<(u64, String)> {
        ensure!(
            path.is_absolute() && path.parent().is_some(),
            "Выберите папку назначения"
        );
        ensure!(
            path.canonicalize()
                .with_context(|| format!("Папка назначения недоступна: {}", path.display()))?
                == path,
            "Путь назначения содержит ссылку или изменился"
        );
        self.validate_watch_root(path)?;
        let metadata = fs::metadata(path)?;
        ensure!(metadata.is_dir(), "Назначение не является папкой");
        let current_volume = volume_id(path)?;
        if let Some(expected) = expected_volume {
            ensure!(
                expected == current_volume,
                "Диск назначения отключён или изменился"
            );
        } else if let Some(expected) = expected_device {
            ensure!(
                expected == metadata.dev(),
                "Диск назначения отключён или изменился"
            );
        }
        Ok((metadata.dev(), current_volume))
    }
    fn resolve_destination(
        &self,
        root: &Path,
        input: &Path,
        create: bool,
    ) -> Result<(PathBuf, u64)> {
        ensure!(
            self.config
                .watched_folders()
                .all(|source| if input.is_absolute() {
                    input != source.path
                } else {
                    root.join(input) != source.path
                }),
            "Нельзя перемещать файлы прямо во входящую папку"
        );
        let lang = crate::i18n::resolve_language(&self.config.language);
        if !input.is_absolute() || input.starts_with(root) {
            return Ok((
                safe_destination_for(root, input, create, lang)?,
                fs::metadata(root)?.dev(),
            ));
        }
        let canonical_input = input.canonicalize().unwrap_or_else(|_| input.to_path_buf());
        if canonical_input.starts_with(root) {
            return Ok((
                safe_destination_for(root, &canonical_input, create, lang)?,
                fs::metadata(root)?.dev(),
            ));
        }
        let anchor = self
            .config
            .categories
            .iter()
            .filter_map(|category| {
                let base = Path::new(&category.folder);
                ((category.volume.is_some() || category.device.is_some())
                    && canonical_input.starts_with(base))
                .then_some((base, category.volume.as_deref(), category.device))
            })
            .max_by_key(|(path, _, _)| path.components().count());
        if let Some((base, expected_volume, expected_device)) = anchor {
            let (device, _) = self.external_volume(base, expected_volume, expected_device)?;
            let output = if base == canonical_input {
                base.to_path_buf()
            } else {
                safe_destination_for(base, &canonical_input, create, lang)?
            };
            Ok((output, device))
        } else {
            let (device, _) = self.external_volume(&canonical_input, None, None)?;
            Ok((canonical_input, device))
        }
    }
    fn normalize_source(&self, path: &Path, previous: &[Source]) -> Result<PathBuf> {
        ensure!(path.is_absolute(), "Выберите существующую папку загрузок");
        if !self.first_run && previous.iter().any(|source| source.path == path) {
            self.validate_watch_root(path)?;
            return Ok(path.to_path_buf());
        }
        let root = path.canonicalize().context("Папка наблюдения недоступна")?;
        ensure!(root.is_dir(), "Выберите существующую папку загрузок");
        self.validate_watch_root(&root)?;
        Ok(root)
    }
    fn source_entries(&self, root: &Path) -> Result<Vec<PathBuf>> {
        ensure!(root.canonicalize()? == root, "Путь к папке изменился");
        self.validate_watch_root(root)?;
        let mut paths = fs::read_dir(root)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        paths.sort();
        Ok(paths)
    }
    fn record_existing_files(&mut self, root: &Path) -> Result<()> {
        let paths = self.source_entries(root)?;
        let volume = volume_id(root)?;
        let transaction = self.db.transaction()?;
        transaction.execute("DELETE FROM existing_files WHERE root=?1", [bytes(root)])?;
        {
            let mut insert = transaction
                .prepare("INSERT INTO existing_files(root,path,identity) VALUES(?1,?2,?3)")?;
            for path in paths {
                let metadata = match fs::symlink_metadata(&path) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                if metadata.is_file() {
                    insert.execute(params![
                        bytes(root),
                        bytes(&path),
                        file_identity(&volume, &metadata)
                    ])?;
                }
            }
        }
        transaction.commit()?;
        Ok(())
    }
    fn prune_missing_entries(&mut self, root: &Path, entries: &[PathBuf]) -> Result<()> {
        let present_paths: HashSet<&Path> = entries.iter().map(PathBuf::as_path).collect();
        self.directories
            .retain(|path| path.parent() != Some(root) || present_paths.contains(path.as_path()));
        for table in ["deferred", "manual_only"] {
            let stale = self
                .db
                .prepare(&format!("SELECT path FROM {table}"))?
                .query_map([], |row| row.get::<_, Vec<u8>>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|raw| {
                    let path = from_bytes(raw.clone());
                    path.parent() == Some(root) && !present_paths.contains(path.as_path())
                })
                .collect::<Vec<_>>();
            if !stale.is_empty() {
                let mut delete = self
                    .db
                    .prepare(&format!("DELETE FROM {table} WHERE path=?1"))?;
                for raw in stale {
                    delete.execute([raw])?;
                }
            }
        }
        Ok(())
    }
    fn write_settings(&self, config: &Config) -> Result<()> {
        let temporary = self.config_path.with_extension("json.new");
        let result = (|| -> Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .custom_flags(libc::O_NOFOLLOW)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(&serde_json::to_vec_pretty(config)?)?;
            file.sync_all()?;
            fs::rename(&temporary, &self.config_path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
            return result;
        }
        sync_dir(self.config_path.parent().unwrap())?;
        Ok(())
    }
    fn snapshot(&mut self, path: &Path, stamp: &Stamp) -> Result<Snapshot> {
        if let Some(value) = self.snapshots.get(path) {
            if value.stamp == *stamp {
                return Ok(value.clone());
            }
        }
        let value = Snapshot::read(path)?;
        ensure!(
            value.stamp == *stamp,
            "Файл изменился во время предпросмотра"
        );
        self.snapshots.insert(path.to_path_buf(), value.clone());
        Ok(value)
    }
    fn scan_at(&mut self, now: Instant) -> Result<()> {
        self.config.validate()?;
        self.pending.clear();
        self.queue.clear();
        self.source_errors.clear();
        let mut seen = HashSet::new();
        for source in self.config.watched_folders().collect::<Vec<_>>() {
            if let Err(error) = self.scan_source(&source, now, &mut seen) {
                self.source_errors
                    .push(format!("{}: {error:#}", source.path.display()));
                self.queue
                    .retain(|row| row["source"].as_str() != source.path.to_str());
                self.pending
                    .retain(|_, file| file.path.parent() != Some(&source.path));
                seen.retain(|path| path.parent() != Some(&source.path));
            }
        }
        self.observed.retain(|path, _| seen.contains(path));
        self.snapshots.retain(|path, _| seen.contains(path));
        self.tokens.retain(|path, _| seen.contains(path));
        Ok(())
    }
    fn scan_source(
        &mut self,
        source: &Source,
        now: Instant,
        seen: &mut HashSet<PathBuf>,
    ) -> Result<()> {
        let lang = crate::i18n::resolve_language(&self.config.language);
        let paths = self.source_entries(&source.path)?;
        self.prune_missing_entries(&source.path, &paths)?;
        let source_volume = volume_id(&source.path)?;
        let origins_db = download_origin::open_readonly(&self.state_directory);
        let subtitle_groups = self.subtitle_catalog(&paths, origins_db.as_ref());
        let deferred_set: HashSet<Vec<u8>> = self
            .db
            .prepare("SELECT path FROM deferred")?
            .query_map([], |row| row.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let manual_set: HashSet<Vec<u8>> = self
            .db
            .prepare("SELECT path FROM manual_only")?
            .query_map([], |row| row.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let existing_set: HashMap<Vec<u8>, String> = if source.only_new {
            self.db
                .prepare("SELECT path,identity FROM existing_files WHERE root=?1")?
                .query_map([bytes(&source.path)], |row| {
                    Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?
        } else {
            HashMap::new()
        };
        let rule_extensions: Vec<String> = self
            .config
            .rules
            .iter()
            .flat_map(|rule| rule.condition.extensions.iter().cloned())
            .collect();
        let rule_ext_refs: Vec<&str> = rule_extensions.iter().map(String::as_str).collect();
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()) as i64;
        let start = self.queue.len();
        for path in paths {
            let meta = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let directory = meta.is_dir() && self.directories.contains(&path);
            if (!meta.is_file() && !directory) || temporary(&path) {
                continue;
            }
            seen.insert(path.clone());
            let stamp = Stamp::of(&meta);
            let (origin_page, origin_file) = if directory {
                (String::new(), String::new())
            } else {
                origins_db
                    .as_ref()
                    .and_then(|db| download_origin::origin_for_file(db, &path, &stamp))
                    .unwrap_or_default()
            };
            let origin_host = download_origin::url_host(&origin_page)
                .or_else(|| download_origin::url_host(&origin_file));
            if self
                .config
                .exclusions
                .iter()
                .any(|c| c.matches_with_origin(&path, origin_host.as_deref()))
            {
                continue;
            }
            if deferred_set.contains(bytes(&path)) {
                continue;
            }
            let observation = self.observed.entry(path.clone()).or_insert_with(|| {
                let old_enough = now_unix.saturating_sub(stamp.mtime) >= 65
                    && now_unix.saturating_sub(stamp.ctime) >= 65;
                let observed_at = if old_enough {
                    now.checked_sub(Duration::from_secs(60)).unwrap_or(now)
                } else {
                    now
                };
                (stamp.clone(), observed_at)
            });
            if observation.0 != stamp {
                *observation = (stamp.clone(), now);
            }
            let elapsed = now.saturating_duration_since(observation.1);
            let stable = elapsed >= Duration::from_secs(60);
            let wait_seconds = if stable {
                0
            } else {
                60u64.saturating_sub(elapsed.as_secs()).max(1)
            };
            let restored = manual_set.contains(bytes(&path));
            let legacy_identity = format!("{}:{}", meta.dev(), meta.ino());
            let current_identity = file_identity(&source_volume, &meta);
            let existing = source.only_new
                && existing_set
                    .get(bytes(&path))
                    .is_some_and(|id| *id == current_identity || *id == legacy_identity);
            let planned_name = if self.config.rename_numeric_from_page && !directory {
                origins_db
                    .as_ref()
                    .and_then(|db| download_origin::title_for_file(db, &path, &stamp))
                    .and_then(|title| {
                        download_origin::numeric_renamed_filename(&path, &title, &rule_ext_refs)
                    })
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let decision = if restored {
                None
            } else {
                self.config
                    .decision_with_origin(&path, origin_host.as_deref())
            };
            let category_id = decision.map(|(_, c)| c.id.clone()).unwrap_or_default();
            let mut destination = decision
                .map(|(_, c)| {
                    if c.volume.is_some() || c.device.is_some() {
                        Ok(Path::new(&c.folder))
                    } else {
                        relative_destination_for(&self.config.root, Path::new(&c.folder), lang)
                    }
                })
                .transpose()?
                .map(|folder| folder.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut action = decision.map(|(r, _)| r.action.clone()).unwrap_or_default();
            let mut season_missing = false;
            if decision.is_some_and(|(rule, _)| rule.seasons) && media::video(&path) {
                let season_path = if planned_name.is_empty() {
                    path.as_path()
                } else {
                    Path::new(&planned_name)
                };
                if let Some(season) = media::season(season_path).or_else(|| media::season(&path)) {
                    let folder_name =
                        crate::i18n::format(lang, "season.folder", &[("season", season)]);
                    destination = Path::new(&destination)
                        .join(folder_name)
                        .to_string_lossy()
                        .into_owned();
                } else {
                    season_missing = true;
                    action = "suggest".into();
                }
            }
            let mut reason = if existing {
                crate::i18n::text(lang, "reason.existing")
            } else if restored {
                crate::i18n::text(lang, "reason.restored")
            } else if let Some((rule, _)) = decision {
                let key = if rule.action == "suggest" {
                    "reason.rule_suggest"
                } else {
                    "reason.rule_move"
                };
                crate::i18n::format(lang, key, &[("name", rule.name.clone())])
            } else {
                crate::i18n::text(lang, "reason.no_rule")
            };
            if directory {
                reason = crate::i18n::text(lang, "reason.bundle_dir");
                action = "suggest".into();
            }
            if season_missing && !directory && !existing {
                reason = crate::i18n::text(lang, "reason.season_missing");
            }
            let snapshot = if stable {
                match self.snapshot(&path, &stamp) {
                    Ok(value) => Some(value),
                    Err(error) => {
                        reason = format!("{error:#}");
                        None
                    }
                }
            } else {
                reason = crate::i18n::format(
                    lang,
                    "reason.waiting",
                    &[("seconds", wait_seconds.to_string())],
                );
                None
            };
            let current_stamp = Stamp::of(&meta);
            let token = match self.tokens.get(&path) {
                Some((previous, token)) if previous == &current_stamp => token.clone(),
                _ => {
                    self.sequence += 1;
                    let token = self.sequence.to_string();
                    self.tokens
                        .insert(path.clone(), (current_stamp, token.clone()));
                    token
                }
            };
            self.queue.push(json!({"id":token, "name":path.file_name().unwrap().to_string_lossy(), "planned_name":planned_name, "path":path.to_string_lossy(), "source":source.path.to_string_lossy(), "size":meta.len(), "mtime":meta.mtime(), "category_id":category_id, "destination":destination, "reason":reason, "ready":snapshot.is_some(), "wait_seconds":wait_seconds, "origin_page":origin_page, "origin_file":origin_file, "origin_host":origin_host.unwrap_or_default(), "action":action, "directory": directory, "manual_only":restored || existing || directory, "automatic":source.automatic}));
            self.pending.insert(
                token,
                Pending {
                    path,
                    snapshot,
                    companions: Vec::new(),
                },
            );
        }
        self.attach_subtitles(start, subtitle_groups);
        Ok(())
    }
    fn subtitle_catalog(
        &self,
        paths: &[PathBuf],
        origins_db: Option<&Connection>,
    ) -> media::Subtitles {
        let candidates = paths
            .iter()
            .filter(|path| {
                if !media::is_media_or_subtitle(path) {
                    return false;
                }
                let Ok(metadata) = fs::symlink_metadata(path) else {
                    return false;
                };
                if !metadata.is_file() {
                    return false;
                }
                let origin_host = origins_db.and_then(|db| {
                    let (page, file) =
                        download_origin::origin_for_file(db, path, &Stamp::of(&metadata))?;
                    download_origin::url_host(&page).or_else(|| download_origin::url_host(&file))
                });
                !self
                    .config
                    .exclusions
                    .iter()
                    .any(|condition| condition.matches_with_origin(path, origin_host.as_deref()))
            })
            .cloned()
            .collect::<Vec<_>>();
        media::subtitles(&candidates)
    }
    fn attach_subtitles(&mut self, start: usize, groups: media::Subtitles) {
        let lang = crate::i18n::resolve_language(&self.config.language);
        let indices: HashMap<PathBuf, usize> = self.queue[start..]
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let path = self.pending.get(row["id"].as_str()?)?.path.clone();
                Some((path, start + index))
            })
            .collect();
        for path in &groups.ambiguous {
            if let Some(&index) = indices.get(path) {
                self.queue[index]["manual_only"] = json!(true);
                self.queue[index]["reason"] =
                    json!(crate::i18n::text(lang, "reason.ambiguous_subtitles"));
            }
        }
        let mut combined = HashSet::new();
        for (video, subtitles) in groups.files {
            let Some(&index) = indices.get(&video) else {
                continue;
            };
            let mut ready = self.queue[index]["ready"] == true;
            let mut manual = self.queue[index]["manual_only"] == true;
            let mut companions = Vec::new();
            let mut waiting_for_temp = false;
            for subtitle in subtitles {
                if !fs::symlink_metadata(&subtitle).is_ok_and(|meta| meta.is_file()) {
                    continue;
                }
                if temporary(&subtitle) {
                    ready = false;
                    waiting_for_temp = true;
                    continue;
                }
                if let Some(&sub_index) = indices.get(&subtitle) {
                    ready &= self.queue[sub_index]["ready"] == true;
                    manual |= self.queue[sub_index]["manual_only"] == true;
                    companions.push(subtitle);
                    if let Some(id) = self.queue[sub_index]["id"].as_str() {
                        combined.insert(id.to_owned());
                    }
                } else {
                    manual = true;
                    self.queue[index]["reason"] =
                        json!(crate::i18n::text(lang, "reason.deferred_subtitles"));
                }
            }
            let row = &mut self.queue[index];
            if waiting_for_temp || !companions.is_empty() {
                let description = if ready {
                    crate::i18n::format(
                        lang,
                        "reason.with_subtitles",
                        &[
                            ("reason", row["reason"].as_str().unwrap_or_default().into()),
                            ("count", companions.len().to_string()),
                        ],
                    )
                } else {
                    crate::i18n::text(lang, "reason.waiting_subtitles")
                };
                row["reason"] = json!(description);
                row["ready"] = json!(ready);
                row["companions"] = json!(companions
                    .iter()
                    .map(|path| path.file_name().unwrap().to_string_lossy())
                    .collect::<Vec<_>>());
            }
            row["manual_only"] = json!(manual);
            let pending = self.pending.get_mut(row["id"].as_str().unwrap()).unwrap();
            pending.companions = companions;
            if !ready {
                pending.snapshot = None;
            }
        }
        self.queue
            .retain(|row| !row["id"].as_str().is_some_and(|id| combined.contains(id)));
        self.pending.retain(|id, _| !combined.contains(id));
    }
    pub fn set_pause_guard(&mut self, guard: Arc<AtomicBool>) {
        self.pause_guard = guard;
    }
    pub fn state_directory(&self) -> &Path {
        &self.state_directory
    }
    fn last_operation_id(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row("SELECT coalesce(max(id),0) FROM operations", [], |row| {
                row.get(0)
            })?)
    }
    fn automatic_moves(&mut self) -> Result<usize> {
        if self.first_run || self.config.mode != "automatic" {
            return Ok(0);
        }
        let candidates = self
            .queue
            .iter()
            .filter(|row| {
                row["ready"] == true
                    && row["automatic"] == true
                    && row["action"] == "move"
                    && row["manual_only"] != true
            })
            .map(|row| {
                (
                    row["id"].as_str().unwrap().to_string(),
                    row["destination"].as_str().unwrap().to_string(),
                )
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() || self.pause_guard.load(Ordering::Acquire) {
            return Ok(0);
        }
        let mut batch = None;
        let mut moved = 0;
        for (token, folder) in candidates {
            if self.pause_guard.load(Ordering::Acquire) {
                break;
            }
            let Some(pending) = self.pending.get(&token) else {
                continue;
            };
            let batch_id = match batch {
                Some(id) => id,
                None => {
                    let id = self.new_batch()?;
                    batch = Some(id);
                    id
                }
            };
            let source = pending.path.clone();
            let snapshot = pending.snapshot.clone();
            let held = pending.companions.clone();
            let last_id = self.last_operation_id()?;
            match self.move_one_in_batch(&token, &folder, batch_id) {
                Ok(()) => moved += 1,
                Err(error) => {
                    self.pending.remove(&token);
                    if self.last_operation_id()? == last_id {
                        let target = source
                            .parent()
                            .unwrap()
                            .join(&folder)
                            .join(source.file_name().unwrap());
                        self.db.execute("INSERT INTO operations(source,destination,snapshot,state,message) VALUES(?1,?2,?3,'error',?4)",
                            params![bytes(&source), bytes(&target), serde_json::to_string(&snapshot)?, format!("{error:#}")])?;
                    }
                    for path in std::iter::once(&source).chain(held.iter()) {
                        self.db.execute(
                            "INSERT OR IGNORE INTO manual_only(path) VALUES(?1)",
                            [bytes(path)],
                        )?;
                    }
                }
            }
        }
        Ok(moved)
    }
    fn notify_desktop(&self, body: &str) {
        if cfg!(test)
            || body.is_empty()
            || std::env::args_os().any(|arg| arg == "--smoke-test" || arg == "--automation-test")
        {
            return;
        }
        let lang = crate::i18n::resolve_language(&self.config.language);
        let title = crate::i18n::text(lang, "app.name");
        let mut notify_cmd = host_command("notify-send");
        notify_cmd
            .args([
                "--app-name",
                &title,
                "--icon",
                "folder-download",
                &title,
                body,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if spawn_reaped(&mut notify_cmd).is_err() {
            let title_arg = gvariant_string(&title);
            let body_arg = gvariant_string(body);
            let mut gdbus_cmd = host_command("gdbus");
            gdbus_cmd
                .args([
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.Notifications",
                    "--object-path",
                    "/org/freedesktop/Notifications",
                    "--method",
                    "org.freedesktop.Notifications.Notify",
                    &title_arg,
                    "0",
                    "'folder-download'",
                    &title_arg,
                    &body_arg,
                    "[]",
                    "{}",
                    "-1",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = spawn_reaped(&mut gdbus_cmd);
        }
    }
    fn tick_at(&mut self, now: Instant) -> Result<()> {
        if self.first_run {
            return Ok(());
        }
        self.scan_at(now)?;
        let before = self.pending.len();
        let moved = self.automatic_moves()?;
        if self.pending.len() != before {
            self.scan_at(now)?;
        }
        if moved > 0 {
            let lang = crate::i18n::resolve_language(&self.config.language);
            self.message =
                crate::i18n::format(lang, "notice.auto_moved", &[("count", moved.to_string())]);
        }
        Ok(())
    }
    #[cfg(test)]
    fn move_one(&mut self, token: &str, folder: &str) -> Result<()> {
        let batch = self.new_batch()?;
        self.move_one_in_batch(token, folder, batch)
    }
    fn undo(&mut self, id: i64) -> Result<()> {
        let (source, destination, snapshot, state): (Vec<u8>, Vec<u8>, String, String) =
            self.db.query_row(
                "SELECT source,destination,snapshot,state FROM operations WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
        ensure!(state == "moved", "Эта операция недоступна для отмены");
        let source = from_bytes(source);
        let destination = from_bytes(destination);
        ensure!(
            !present(&source),
            "Исходный путь уже занят; отмена ничего не перезаписала"
        );
        let snapshot: Snapshot = serde_json::from_str(&snapshot)?;
        snapshot.verify_stamp(&destination)?;
        ensure!(
            source.parent().is_some_and(Path::is_dir),
            "Исходная папка недоступна"
        );
        let original_device = self.db.query_row(
            "SELECT original_device FROM batch_members WHERE operation=?1",
            [id],
            |row| row.get::<_, String>(0),
        );
        let original_parent = source.parent().context("Нет исходной папки")?;
        ensure!(
            original_parent.canonicalize()? == original_parent,
            "Диск исходной папки отключён или изменился"
        );
        let current_dev = fs::metadata(original_parent)?.dev();
        let current_volume = volume_id(original_parent)?;
        match original_device {
            Ok(expected) => {
                if let Ok(legacy_dev) = expected.parse::<u64>() {
                    ensure!(
                        current_dev == legacy_dev,
                        "Диск исходной папки отключён или изменился"
                    );
                } else {
                    ensure!(
                        current_volume == expected,
                        "Диск исходной папки отключён или изменился"
                    );
                }
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                ensure!(
                    current_dev == snapshot.stamp.dev,
                    "Диск исходной папки отключён или изменился"
                );
            }
            Err(error) => return Err(error.into()),
        }
        let transaction = self.db.transaction()?;
        transaction.execute(
            "INSERT OR IGNORE INTO manual_only(path) VALUES(?1)",
            params![bytes(&source)],
        )?;
        transaction.execute(
            "UPDATE operations SET state='undo_planned' WHERE id=?1",
            [id],
        )?;
        transaction.commit()?;
        let result = (|| -> Result<()> {
            let restored =
                self.transfer(id, "undo", &destination, &source, &snapshot, current_dev)?;
            self.finish_transfer(
                id,
                &destination,
                &source,
                &snapshot,
                &restored,
                "undone",
                "",
            )?;
            if snapshot.directory {
                self.directories.insert(source.clone());
            }
            Ok(())
        })();
        if let Err(error) = result {
            let untouched =
                present(&destination) && !present(&source) && !self.copy_has_progress(id)?;
            let next_state = if untouched { "moved" } else { "needs_review" };
            let next_message = if untouched {
                String::new()
            } else {
                format!("{error:#}")
            };
            self.db.execute(
                "UPDATE operations SET state=?2,message=?3 WHERE id=?1",
                params![id, next_state, next_message],
            )?;
            if untouched {
                let _ = self
                    .db
                    .execute("DELETE FROM copies WHERE operation=?1", [id]);
            }
            return Err(error);
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    fn finish_transfer(
        &mut self,
        id: i64,
        source: &Path,
        destination: &Path,
        before: &Snapshot,
        after: &Snapshot,
        state: &str,
        message: &str,
    ) -> Result<()> {
        let transaction = self.db.transaction()?;
        let after_json = serde_json::to_string(after)?;
        transaction.execute(
            "UPDATE operations SET state=?2,message=?3,snapshot=?4 WHERE id=?1",
            params![id, state, message, after_json],
        )?;
        transaction.execute("DELETE FROM copies WHERE operation=?1", [id])?;
        if !before.directory {
            transaction.execute(
                "INSERT INTO origin_transfers(source,destination,hash,before,after) VALUES(?1,?2,?3,?4,?5)",
                params![bytes(source), bytes(destination), before.hash, serde_json::to_string(before)?, after_json],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
    fn recover(&mut self) -> Result<()> {
        let rows = self.db.prepare("SELECT id,source,destination,snapshot,state FROM operations WHERE state IN ('planned','undo_planned')")?
            .query_map([], |r| Ok((r.get::<_,i64>(0)?, r.get::<_,Vec<u8>>(1)?, r.get::<_,Vec<u8>>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, source, destination, encoded, state) in rows {
            let source = from_bytes(source);
            let destination = from_bytes(destination);
            let snapshot: Snapshot = serde_json::from_str(&encoded)?;
            let (old, new, completed) = if state == "planned" {
                (&source, &destination, "moved")
            } else {
                (&destination, &source, "undone")
            };
            let direction = if state == "planned" { "move" } else { "undo" };
            if let Some((done, current, message)) =
                self.recover_copy(id, direction, old, new, &snapshot)?
            {
                if let (true, Some(current)) = (done, current.as_ref()) {
                    let _ = download_origin::carry_in(
                        &self.state_directory,
                        &snapshot,
                        current,
                        Some(new),
                    );
                    self.finish_transfer(id, old, new, &snapshot, current, completed, &message)?;
                    continue;
                }
                let updated = "needs_review";
                self.db.execute(
                    "UPDATE operations SET state=?2,message=?3,snapshot=?4 WHERE id=?1",
                    params![
                        id,
                        updated,
                        message,
                        serde_json::to_string(&current.unwrap_or(snapshot))?
                    ],
                )?;
                if !done && direction == "move" {
                    self.db.execute(
                        "INSERT OR IGNORE INTO manual_only(path) VALUES(?1)",
                        [bytes(old)],
                    )?;
                }
                continue;
            }
            let current = Snapshot::read(new).ok();
            let (new_state, message) =
                if !present(old) && current.as_ref().is_some_and(|s| snapshot.same_content(s)) {
                    (completed, "Операция восстановлена по журналу")
                } else if present(old) && !present(new) {
                    (
                        if state == "planned" { "error" } else { "moved" },
                        "Перенос не завершился; исходный файл сохранён",
                    )
                } else {
                    (
                        "needs_review",
                        "Неоднозначное состояние после сбоя. Автоматическое удаление отключено",
                    )
                };
            if state == "planned" && new_state != "moved" {
                self.db.execute(
                    "INSERT OR IGNORE INTO manual_only(path) VALUES(?1)",
                    [bytes(old)],
                )?;
            }
            if new_state == completed {
                let current = current.context("Не найден результат восстановленного переноса")?;
                let _ = download_origin::carry_in(
                    &self.state_directory,
                    &snapshot,
                    &current,
                    Some(new),
                );
                self.finish_transfer(id, old, new, &snapshot, &current, completed, message)?;
                continue;
            }
            self.db.execute(
                "UPDATE operations SET state=?2,message=?3,snapshot=?4 WHERE id=?1",
                params![id, new_state, message, encoded],
            )?;
        }
        Ok(())
    }
    fn history(&self) -> Result<Vec<Value>> {
        Ok(self.db.prepare("SELECT o.id,o.created,o.source,o.destination,o.state,o.message,b.batch,b.group_head,(SELECT count(*) FROM batch_members WHERE group_head=b.group_head) FROM operations o LEFT JOIN batch_members b ON o.id=b.operation ORDER BY o.id DESC LIMIT 500")?.query_map([], |r| {
            let source = from_bytes(r.get(2)?);
            let destination = from_bytes(r.get(3)?);
            Ok(json!({"id":r.get::<_,i64>(0)?, "created":r.get::<_,String>(1)?, "source":source.to_string_lossy(), "destination":destination.to_string_lossy(), "state":r.get::<_,String>(4)?, "message":r.get::<_,String>(5)?,"batch":r.get::<_,Option<i64>>(6)?,"group":r.get::<_,Option<i64>>(7)?,"group_size":r.get::<_,i64>(8)?}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?)
    }
    fn execute(&mut self, request: Value) -> Result<()> {
        let lang = crate::i18n::resolve_language(&self.config.language);
        self.rule_test.clear();
        match request["op"].as_str().unwrap_or("") {
            "init" | "scan" | "tick" => self.tick_at(Instant::now())?,
            "tray_tick" => {
                self.tick_at(Instant::now())?;
                if !self.message.is_empty() {
                    self.notify_desktop(&self.message);
                }
            }
            "open_external" => {
                let target = if let Some(url) = request["url"].as_str() {
                    let clean = download_origin::web_url(url);
                    ensure!(
                        !clean.is_empty(),
                        "{}",
                        crate::i18n::text(lang, "err.browser_open_failed")
                    );
                    clean
                } else if let Some(path) = request["path"].as_str() {
                    let local = Path::new(path);
                    ensure!(
                        local.is_absolute() && present(local),
                        "{}",
                        crate::i18n::text(lang, "err.folder_open_failed")
                    );
                    path.to_owned()
                } else {
                    bail!("{}", crate::i18n::text(lang, "err.folder_open_failed"));
                };
                let mut open_cmd = host_command("xdg-open");
                open_cmd
                    .arg(&target)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                spawn_reaped(&mut open_cmd)
                    .with_context(|| crate::i18n::text(lang, "err.folder_open_failed"))?;
            }
            "reveal_file" => {
                let raw = request["path"]
                    .as_str()
                    .context(crate::i18n::text(lang, "err.folder_open_failed"))?;
                let path = Path::new(raw);
                ensure!(
                    path.is_absolute() && present(path),
                    "{}",
                    crate::i18n::text(lang, "err.folder_open_failed")
                );
                reverse_download::reveal_in_file_manager(path)?;
            }
            "set_theme" => {
                let theme = request["theme"].as_str().context("Missing theme")?;
                ensure!(
                    ["system", "light", "dark"].contains(&theme),
                    "{}",
                    crate::i18n::text(lang, "err.unknown_theme")
                );
                let mut config = self.config.clone();
                config.theme = theme.into();
                self.write_settings(&config)?;
                self.config = config;
            }
            "set_language" => {
                let language = request["language"].as_str().context("Missing language")?;
                ensure!(
                    ["system", "en", "ru"].contains(&language),
                    "{}",
                    crate::i18n::text(lang, "err.unknown_language")
                );
                let mut config = self.config.clone();
                config.language = language.into();
                self.write_settings(&config)?;
                self.config = config;
                if !self.first_run {
                    self.scan_at(Instant::now())?;
                }
            }
            "set_mode" => {
                let result = (|| -> Result<()> {
                    ensure!(
                        !self.first_run,
                        "{}",
                        crate::i18n::text(lang, "err.setup_first")
                    );
                    let mut config = self.config.clone();
                    config.mode = request["mode"].as_str().context("Missing mode")?.into();
                    self.persist(config)?;
                    Ok(())
                })();
                self.pause_guard
                    .store(self.config.mode != "automatic", Ordering::Release);
                result?;
                self.tick_at(Instant::now())?;
            }
            "set_download_origins" => {
                let enabled = request["enabled"]
                    .as_bool()
                    .context("Missing download origins flag")?;
                download_origin::set_enabled(enabled)?;
                if enabled {
                    self.message = crate::i18n::text(lang, "notice.browser_configured");
                }
            }
            "set_autostart" => {
                ensure!(
                    !self.first_run,
                    "{}",
                    crate::i18n::text(lang, "err.save_folder_first")
                );
                let enabled = request["enabled"]
                    .as_bool()
                    .context("Missing autostart flag")?;
                let directory = self.autostart_directory()?;
                let previous = self.config.autostart;
                let flatpak_id = crate::browser_bridge::flatpak_app_id();
                if let Some(app_id) = flatpak_id.as_deref() {
                    crate::autostart::set_flatpak(&directory, app_id, enabled)?;
                } else {
                    let executable = crate::browser_bridge::executable()?;
                    crate::autostart::set(&directory, &executable, enabled)?;
                }
                let mut config = self.config.clone();
                config.autostart = enabled;
                if let Err(error) = self.persist(config) {
                    let restore = if let Some(app_id) = flatpak_id.as_deref() {
                        crate::autostart::set_flatpak(&directory, app_id, previous)
                    } else {
                        crate::browser_bridge::executable().and_then(|executable| {
                            crate::autostart::set(&directory, &executable, previous)
                        })
                    };
                    restore.context(format!(
                        "Настройки не сохранены: {error:#}; не удалось восстановить автозапуск"
                    ))?;
                    return Err(error);
                }
                self.scan_at(Instant::now())?;
                self.message = crate::i18n::text(
                    lang,
                    if enabled {
                        "notice.autostart_enabled"
                    } else {
                        "notice.autostart_disabled"
                    },
                );
            }
            "save" => {
                let mut config: Config = serde_json::from_value(request["config"].clone())?;
                config.autostart = self.config.autostart;
                self.persist(config)?;
                self.scan_at(Instant::now())?;
                let updated_lang = crate::i18n::resolve_language(&self.config.language);
                self.message = crate::i18n::text(updated_lang, "notice.settings_saved");
            }
            "test" => {
                let condition: Condition = serde_json::from_value(request["condition"].clone())?;
                condition.validate_for(lang)?;
                let scope: Option<PathBuf> = serde_json::from_value(request["source"].clone())?;
                let multiple = !self.config.sources.is_empty();
                let origins_db = download_origin::open_readonly(&self.state_directory);
                let mut unavailable = Vec::new();
                for source in self
                    .config
                    .watched_folders()
                    .filter(|source| scope.as_ref().is_none_or(|path| path == &source.path))
                {
                    let paths = match self.source_entries(&source.path) {
                        Ok(paths) => paths,
                        Err(_) => {
                            unavailable.push(source.path.display().to_string());
                            continue;
                        }
                    };
                    for path in paths {
                        let Ok(metadata) = fs::symlink_metadata(&path) else {
                            continue;
                        };
                        if !metadata.is_file() || temporary(&path) {
                            continue;
                        }
                        let origin_host = origins_db.as_ref().and_then(|db| {
                            let (page, file) =
                                download_origin::origin_for_file(db, &path, &Stamp::of(&metadata))?;
                            download_origin::url_host(&page)
                                .or_else(|| download_origin::url_host(&file))
                        });
                        if condition.matches_with_origin(&path, origin_host.as_deref()) {
                            let display = if multiple {
                                path.as_path().as_os_str()
                            } else {
                                path.file_name().unwrap()
                            };
                            self.rule_test.push(display.to_string_lossy().into_owned());
                        }
                    }
                }
                ensure!(
                    unavailable.is_empty(),
                    "Предпросмотр недоступен для папок: {}",
                    unavailable.join(", ")
                );
                self.message = crate::i18n::format(
                    lang,
                    "notice.rule_matches",
                    &[("count", self.rule_test.len().to_string())],
                );
            }
            "plan_move" => {
                let items = request["items"]
                    .as_array()
                    .context(crate::i18n::text(lang, "err.no_files_selected"))?;
                ensure!(
                    !items.is_empty(),
                    "{}",
                    crate::i18n::text(lang, "err.no_files_selected")
                );
                self.preview = None;
                let bundle = request["bundle"] == true;
                let mut reserved = HashSet::new();
                let mut groups = Vec::new();
                for item in items {
                    let token = item["id"].as_str().context("Нет ID")?;
                    let folder = item["folder"].as_str().context("Нет назначения")?;
                    match self.plan_group(token, folder, &mut reserved, bundle) {
                        Ok(group) => groups.push(group),
                        Err(error) => {
                            if let Some(pending) = self.pending.get(token) {
                                if let Some(snapshot) = &pending.snapshot {
                                    let destination = pending
                                        .path
                                        .parent()
                                        .unwrap()
                                        .join(folder)
                                        .join(pending.path.file_name().unwrap());
                                    self.record_move_error(
                                        &pending.path,
                                        &destination,
                                        snapshot,
                                        &error,
                                    )?;
                                }
                            }
                            return Err(error);
                        }
                    }
                }
                let entries = groups
                    .iter()
                    .flat_map(|group| &group.entries)
                    .collect::<Vec<_>>();
                ensure!(
                    entries
                        .iter()
                        .filter(|item| item.snapshot.directory)
                        .all(|folder| entries
                            .iter()
                            .all(|item| !item.destination.starts_with(&folder.source))),
                    "Назначение находится внутри папки, выбранной для переноса"
                );
                if bundle {
                    let first = &groups[0].entries[0];
                    ensure!(
                        groups
                            .iter()
                            .flat_map(|group| &group.entries)
                            .all(|item| item.source.parent() == first.source.parent()
                                && item.destination.parent() == first.destination.parent()),
                        "Для комплекта выберите файлы из одной папки и общее назначение"
                    );
                }
                self.sequence += 1;
                self.preview = Some(MovePlan {
                    id: self.sequence,
                    groups,
                    bundle,
                });
            }
            "apply_move" => {
                let plan = self
                    .preview
                    .take()
                    .context(crate::i18n::text(lang, "err.preview_stale"))?;
                ensure!(
                    request["id"] == plan.id,
                    "{}",
                    crate::i18n::text(lang, "err.preview_stale")
                );
                let batch = self.new_batch()?;
                let mut failures = Vec::new();
                let mut moved = 0;
                let groups = if plan.bundle {
                    vec![plan.groups.as_slice()]
                } else {
                    plan.groups.chunks(1).collect()
                };
                for group in groups {
                    let last_id = self.last_operation_id()?;
                    match self.execute_groups(group, batch) {
                        Ok(()) => {
                            moved += group.iter().map(|item| item.entries.len()).sum::<usize>()
                        }
                        Err(error) => {
                            if self.last_operation_id()? == last_id {
                                let item = &group[0].entries[0];
                                self.record_move_error(
                                    &item.source,
                                    &item.destination,
                                    &item.snapshot,
                                    &error,
                                )?;
                            }
                            failures.push(format!("{error:#}"));
                        }
                    }
                }
                self.scan_at(Instant::now())?;
                if !failures.is_empty() {
                    bail!("Перемещено: {moved}. {}", failures.join("; "));
                }
                self.message =
                    crate::i18n::format(lang, "notice.moved", &[("count", moved.to_string())]);
            }
            "undo" | "undo_batch" => {
                let id = request["id"].as_i64().context("Нет операции")?;
                let is_batch = request["op"] == "undo_batch";
                let (restored, errors) = self.undo_selection(id, is_batch)?;
                self.scan_at(Instant::now())?;
                if !errors.is_empty() {
                    bail!("Восстановлено: {restored}. {}", errors.join("; "));
                }
                self.message = crate::i18n::format(
                    lang,
                    "notice.restored",
                    &[("count", restored.to_string())],
                );
            }
            "add_directory" => {
                let raw = PathBuf::from(
                    request["path"]
                        .as_str()
                        .context(crate::i18n::text(lang, "err.bundle_dir_invalid"))?,
                );
                ensure!(
                    raw.is_absolute() && fs::symlink_metadata(&raw)?.is_dir(),
                    "{}",
                    crate::i18n::text(lang, "err.bundle_dir_invalid")
                );
                let path = raw.canonicalize()?;
                let root = path
                    .parent()
                    .context(crate::i18n::text(lang, "err.bundle_dir_outside"))?;
                ensure!(
                    self.config
                        .watched_folders()
                        .any(|source| source.path == root),
                    "{}",
                    crate::i18n::text(lang, "err.bundle_dir_outside")
                );
                ensure!(
                    !self
                        .config
                        .exclusions
                        .iter()
                        .any(|rule| rule.matches(&path)),
                    "{}",
                    crate::i18n::text(lang, "err.bundle_dir_excluded")
                );
                self.directories.insert(path);
                self.scan_at(Instant::now())?;
                self.message = crate::i18n::text(lang, "notice.bundle_added");
            }
            "find_duplicates" => {
                self.duplicates.clear();
                let token = request["id"].as_str().context("Нет ID файла")?;
                let root = Path::new(request["path"].as_str().context("Выберите папку")?);
                let (duplicates, skipped) = self.find_duplicates(token, root)?;
                self.duplicates = duplicates;
                if skipped > 0 {
                    self.message = crate::i18n::format(
                        lang,
                        "notice.duplicates_skipped",
                        &[("count", skipped.to_string())],
                    );
                }
            }
            "defer" => {
                let token = request["id"].as_str().context("Нет ID")?;
                let item = self.pending.get(token).context("Предпросмотр устарел")?;
                for path in std::iter::once(&item.path).chain(item.companions.iter()) {
                    self.db.execute(
                        "INSERT OR IGNORE INTO deferred(path) VALUES(?1)",
                        [bytes(path)],
                    )?;
                }
                self.scan_at(Instant::now())?;
            }
            "trash" => {
                let ids = if let Some(list) = request["ids"].as_array() {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                } else {
                    vec![request["id"]
                        .as_str()
                        .context(crate::i18n::text(lang, "err.no_files_selected"))?
                        .to_owned()]
                };
                ensure!(
                    !ids.is_empty(),
                    "{}",
                    crate::i18n::text(lang, "err.no_files_selected")
                );
                let (trashed, error) = self.trash_items(&ids);
                self.scan_at(Instant::now())?;
                if let Some(error) = error {
                    if trashed > 0 {
                        bail!(
                            "{}",
                            crate::i18n::format(
                                lang,
                                "notice.trash_partial",
                                &[
                                    ("count", trashed.to_string()),
                                    ("error", format!("{error:#}")),
                                ],
                            )
                        );
                    }
                    return Err(error);
                }
                self.message =
                    crate::i18n::format(lang, "notice.trashed", &[("count", trashed.to_string())]);
            }
            "show_deferred" => {
                self.db.execute("DELETE FROM deferred", [])?;
                self.scan_at(Instant::now())?;
            }
            "import" => {
                let path = Path::new(request["path"].as_str().context("Нет файла")?);
                ensure!(
                    fs::metadata(path)?.len() <= 2_000_000,
                    "{}",
                    crate::i18n::text(lang, "err.settings_too_large")
                );
                let mut config: Config = serde_json::from_slice(&fs::read(path)?)?;
                config.mode = manual_mode();
                config.only_new = false;
                for source in &mut config.sources {
                    source.only_new = false;
                }
                config.autostart = self.config.autostart;
                self.persist(config)?;
                self.scan_at(Instant::now())?;
                let updated_lang = crate::i18n::resolve_language(&self.config.language);
                self.message = crate::i18n::text(updated_lang, "notice.settings_imported");
            }
            "export" => {
                let path = Path::new(request["path"].as_str().context("Нет файла")?);
                let mut file = match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)
                {
                    Ok(file) => file,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        bail!("{}", crate::i18n::text(lang, "err.export_exists"));
                    }
                    Err(error) => return Err(error.into()),
                };
                let write_res = (|| -> Result<()> {
                    file.write_all(&serde_json::to_vec_pretty(&self.config)?)?;
                    file.sync_all()?;
                    Ok(())
                })();
                if write_res.is_err() {
                    let _ = fs::remove_file(path);
                    return write_res;
                }
                self.message = crate::i18n::text(lang, "notice.settings_exported");
            }
            _ => bail!("{}", crate::i18n::text(lang, "err.unknown_command")),
        }
        Ok(())
    }
    pub fn command(&mut self, command: &str) -> String {
        self.message.clear();
        self.duplicates.clear();
        let request = serde_json::from_str::<Value>(command);
        let request_id = request
            .as_ref()
            .ok()
            .map(|r| r["request_id"].clone())
            .unwrap_or(Value::Null);
        let operation = request
            .as_ref()
            .ok()
            .map(|r| r["op"].clone())
            .unwrap_or(Value::Null);
        let result = request
            .map_err(anyhow::Error::from)
            .and_then(|r| self.execute(r));
        let error = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
        if operation == "init" {
            if let Some(warning) = self.startup_warning.take() {
                self.source_errors.push(warning);
            }
        }
        let resolved_lang = crate::i18n::resolve_language(&self.config.language);
        let strings = crate::i18n::catalog(resolved_lang);
        if operation == "tray_tick" {
            return json!({
                "config": {"mode": self.config.mode, "root": self.config.root, "language": self.config.language},
                "language": resolved_lang,
                "strings": strings,
                "first_run": self.first_run, "operation": operation, "error": error
            })
            .to_string();
        }
        let deferred_count: i64 = self
            .db
            .query_row("SELECT count(*) FROM deferred", [], |row| row.get(0))
            .unwrap_or(0);
        let bridge_health = json!({
            "browsers": crate::browser_bridge::registered_browsers(),
            "recorded": download_origin::recorded_count(&self.state_directory),
        });
        json!({"config":self.config,"language":resolved_lang,"strings":strings,"download_origins":download_origin::enabled(),"browser_extensions":crate::browser_bridge::extension_directory().ok(),"bridge_health":bridge_health,"deferred_count":deferred_count,"first_run":self.first_run,"queue":self.queue,"history":self.history().unwrap_or_default(),"source_errors": self.source_errors,"plan":self.plan_view(),"duplicates":self.duplicates,"message":self.message,"error":error,"matches":self.rule_test,"request_id":request_id,"operation":operation}).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn command(engine: &mut Engine, request: Value) -> Value {
        serde_json::from_str(&engine.command(&request.to_string())).unwrap()
    }

    #[test]
    fn compound_extensions_work_in_preview_and_automatic_sorting() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let matching = ["backup.TAR.GZ", "package.zip"];
        let unmatched = ["notes.gz", "notes.notar.gz", "download.tar.gz.part"];
        for name in matching.into_iter().chain(unmatched) {
            fs::write(root.join(name), name.as_bytes()).unwrap();
        }

        let condition = json!({"extensions": ["tar.gz", "zip"], "pattern": ""});
        let preview = command(&mut engine, json!({"op": "test", "condition": condition}));
        assert_eq!(preview["error"], "");
        let mut matches = preview["matches"].as_array().unwrap().clone();
        matches.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        assert_eq!(matches, json!(matching).as_array().unwrap().as_slice());

        let mut config = engine.config.clone();
        config.rules[0].condition = serde_json::from_value(condition).unwrap();
        config.categories[0].folder = "Архивы".into();
        config.mode = "automatic".into();
        let response = command(&mut engine, json!({"op": "save", "config": config}));
        assert_eq!(response["error"], "");
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        engine.tick_at(now + Duration::from_secs(61)).unwrap();
        for name in matching {
            assert!(root.join("Архивы").join(name).is_file());
        }
        for name in unmatched {
            assert!(root.join(name).is_file());
        }
    }

    #[test]
    fn extension_validation_still_rejects_empty_parts_and_globs() {
        for extension in [
            "",
            ".tar.gz",
            "tar..gz",
            "tar.",
            "*.tar.gz",
            "tar.?z",
            "dir/tar.gz",
            "dir\\tar.gz",
        ] {
            let condition = Condition {
                extensions: vec![extension.into()],
                pattern: String::new(),
                domain: String::new(),
            };
            assert!(condition.validate().is_err(), "{extension:?}");
        }
    }

    #[test]
    fn series_waits_for_subtitles_and_keeps_their_name_after_collision() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        engine.config.mode = "automatic".into();
        engine.config.rules[0].condition.extensions = vec!["mkv".into()];
        engine.config.rules[0].condition.pattern = "Show*".into();
        engine.config.rules[0].seasons = true;
        let video = "Show.S02E03.mkv";
        let subtitle = "Show.S02E03.ru.ass";
        let partial = root.join(format!("{subtitle}.part"));
        fs::write(root.join(video), b"video").unwrap();
        fs::write(&partial, b"subtitle").unwrap();
        let target = root.join("Картинки/Сезон 02");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join(video), b"previous video").unwrap();
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        engine.tick_at(now + Duration::from_secs(61)).unwrap();
        assert!(root.join(video).is_file());
        fs::rename(partial, root.join(subtitle)).unwrap();
        engine.tick_at(now + Duration::from_secs(62)).unwrap();
        assert!(root.join(video).is_file());
        engine.tick_at(now + Duration::from_secs(122)).unwrap();
        assert_eq!(
            fs::read(target.join("Show.S02E03 (2).mkv")).unwrap(),
            b"video"
        );
        assert_eq!(
            fs::read(target.join("Show.S02E03 (2).ru.ass")).unwrap(),
            b"subtitle"
        );
        assert_eq!(fs::read(target.join(video)).unwrap(), b"previous video");
        let history = engine.history().unwrap();
        assert_eq!(history[0]["group"], history[1]["group"]);
        assert_eq!(
            engine
                .undo_selection(history[0]["id"].as_i64().unwrap(), false)
                .unwrap()
                .0,
            2
        );
        assert!(root.join(video).is_file() && root.join(subtitle).is_file());
    }

    #[test]
    fn exact_preview_refuses_a_later_collision_and_batch_undo_restores_files() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let folder = root.join("Картинки");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.png"), b"existing").unwrap();
        fs::write(root.join("a.png"), b"move a").unwrap();
        fs::write(root.join("b.png"), b"move b").unwrap();
        let _ = ready(&mut engine);
        let selections = engine
            .queue
            .iter()
            .map(|row| json!({"id":row["id"],"folder":"Картинки"}))
            .collect::<Vec<_>>();
        let response = command(&mut engine, json!({"op":"plan_move", "items":&selections}));
        let plan = &response["plan"];
        assert_eq!(
            plan["entries"][0]["destination"],
            json!(folder.join("a (2).png"))
        );
        fs::write(folder.join("a (2).png"), b"late collision").unwrap();
        let response = command(&mut engine, json!({"op":"apply_move", "id":plan["id"]}));
        assert!(!response["error"].as_str().unwrap().is_empty());
        assert!(root.join("a.png").exists());
        assert_eq!(
            fs::read(folder.join("a (2).png")).unwrap(),
            b"late collision"
        );
        assert!(folder.join("b.png").exists());
        let response = command(
            &mut engine,
            json!({"op":"undo_batch","id":response["history"][0]["batch"]}),
        );
        assert_eq!(response["error"], "");
        assert!(root.join("b.png").exists());
    }

    #[test]
    fn external_destination_preserves_source_when_missing_and_moves_between_devices() {
        let (_temp, mut engine) = fixture();
        let other = TempDir::new_in("/dev/shm").unwrap();
        let folder = other.path().join("archive");
        fs::create_dir(&folder).unwrap();
        let root = engine.config.root.clone();
        assert_ne!(
            fs::metadata(&root).unwrap().dev(),
            fs::metadata(&folder).unwrap().dev()
        );
        let mut config = engine.config.clone();
        config.categories[0].folder = folder.to_string_lossy().into_owned();
        engine.persist(config).unwrap();
        let source = root.join("image.png");
        fs::write(&source, b"verified payload").unwrap();
        let token = ready(&mut engine);
        let selected = json!([{"id":token,"folder":folder}]);
        let plan = command(&mut engine, json!({"op":"plan_move","items":selected}))["plan"].clone();
        assert_eq!(plan["entries"][0]["copy"], true);
        let disconnected = other.path().join("disconnected");
        fs::rename(&folder, &disconnected).unwrap();
        let stopped = command(&mut engine, json!({"op":"apply_move","id":plan["id"]}));
        assert!(!stopped["error"].as_str().unwrap().is_empty());
        assert_eq!(fs::read(&source).unwrap(), b"verified payload");
        assert!(!folder.exists());
        fs::rename(disconnected, &folder).unwrap();
        let token = ready(&mut engine);
        engine.move_one(&token, folder.to_str().unwrap()).unwrap();
        assert!(!source.exists());
        assert_eq!(
            fs::read(folder.join("image.png")).unwrap(),
            b"verified payload"
        );
        let id = engine.history().unwrap()[0]["id"].as_i64().unwrap();
        engine.undo(id).unwrap();
        assert_eq!(fs::read(source).unwrap(), b"verified payload");
        assert!(!folder.join("image.png").exists());

        let game = root.join("Game");
        fs::create_dir_all(game.join("resources")).unwrap();
        fs::write(game.join("resources/assets.bin"), b"game payload").unwrap();
        assert_eq!(
            command(&mut engine, json!({"op":"add_directory","path":game}))["error"],
            ""
        );
        let _ = ready(&mut engine);
        let token = engine
            .queue
            .iter()
            .find(|row| row["directory"] == true)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        engine.move_one(&token, folder.to_str().unwrap()).unwrap();
        let id = engine.history().unwrap()[0]["id"].as_i64().unwrap();
        assert_eq!(
            fs::read(folder.join("Game/resources/assets.bin")).unwrap(),
            b"game payload"
        );
        assert!(!game.exists());
        engine.undo(id).unwrap();
        assert_eq!(
            fs::read(game.join("resources/assets.bin")).unwrap(),
            b"game payload"
        );
        assert!(!folder.join("Game").exists());
    }

    #[test]
    fn interrupted_copy_keeps_source_and_records_the_partial_path() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let source = root.join("a.png");
        fs::write(&source, b"original").unwrap();
        let target = root.join("Картинки/a.png");
        let temporary = root.join(".stage.part");
        fs::write(&temporary, b"incomplete").unwrap();
        let snapshot = serde_json::to_string(&Snapshot::read(&source).unwrap()).unwrap();
        engine.db.execute(
            "INSERT INTO operations(source,destination,snapshot,state) VALUES(?1,?2,?3,'planned')",
            params![bytes(&source), bytes(&target), snapshot],
        ).unwrap();
        engine
            .db
            .execute(
                "INSERT INTO copies(operation,direction,temporary,holding) VALUES(1,'move',?1,?2)",
                params![bytes(&temporary), bytes(&root.join(".source.part"))],
            )
            .unwrap();
        engine.recover().unwrap();
        let history = engine.history().unwrap();
        assert_eq!(history[0]["state"], "needs_review");
        assert!(history[0]["message"]
            .as_str()
            .unwrap()
            .contains(".stage.part"));
        assert_eq!(fs::read(source).unwrap(), b"original");
        assert!(temporary.exists() && !target.exists());
    }
    #[test]
    fn interrupted_write_preserves_source() {
        use std::os::unix::process::CommandExt;
        if let Some(source) = std::env::var_os("TRIAGE_TEST_LIMITED_SOURCE") {
            let source = PathBuf::from(source);
            let temporary = PathBuf::from(std::env::var_os("TRIAGE_TEST_LIMITED_TARGET").unwrap());
            let expected = Snapshot::read(&source).unwrap();
            let error = payload::stage(&source, &temporary, &expected).unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<std::io::Error>()
                    .unwrap()
                    .raw_os_error(),
                Some(libc::EFBIG)
            );
            expected.verify(&source).unwrap();
            assert!(!temporary.exists());
            return;
        }
        let source_dir = TempDir::new().unwrap();
        let target_dir = TempDir::new_in("/dev/shm").unwrap();
        let source = source_dir.path().join("installer.bin");
        fs::write(&source, vec![7u8; 256 * 1024]).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "core::tests::interrupted_write_preserves_source"])
            .env("TRIAGE_TEST_LIMITED_SOURCE", &source)
            .env(
                "TRIAGE_TEST_LIMITED_TARGET",
                target_dir.path().join(".partial"),
            );
        unsafe {
            child.pre_exec(|| {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                let limit = libc::rlimit {
                    rlim_cur: 64 * 1024,
                    rlim_max: 64 * 1024,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        assert_eq!(fs::read(&source).unwrap(), vec![7u8; 256 * 1024]);
    }

    #[test]
    fn game_folder_and_duplicate_search_preserve_content() {
        let (temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let game = root.join("Game.v2");
        fs::create_dir_all(game.join("data")).unwrap();
        fs::write(game.join("data/level.bin"), b"assets").unwrap();
        assert_eq!(
            command(&mut engine, json!({"op":"add_directory","path":game}))["error"],
            ""
        );
        let id = ready(&mut engine);
        engine.move_one(&id, "Games").unwrap();
        assert_eq!(
            fs::read(root.join("Games/Game.v2/data/level.bin")).unwrap(),
            b"assets"
        );
        assert!(!game.exists());
        engine.undo(1).unwrap();
        assert!(game.join("data/level.bin").exists());
        fs::write(root.join("installer.bin"), b"same data").unwrap();
        fs::write(temp.path().join("renamed.bin"), b"same data").unwrap();
        fs::write(temp.path().join("different.bin"), b"some data").unwrap();
        let folder = temp.path().join("archive");
        fs::create_dir(&folder).unwrap();
        fs::rename(temp.path().join("renamed.bin"), folder.join("renamed.bin")).unwrap();
        fs::rename(
            temp.path().join("different.bin"),
            folder.join("different.bin"),
        )
        .unwrap();
        let _ = ready(&mut engine);
        let id = engine
            .queue
            .iter()
            .find(|row| row["name"] == "installer.bin")
            .unwrap()["id"]
            .clone();
        let response = command(
            &mut engine,
            json!({"op":"find_duplicates","id":id,"path":folder}),
        );
        assert_eq!(response["error"], "");
        assert_eq!(response["duplicates"], json!([folder.join("renamed.bin")]));
        assert!(root.join("installer.bin").exists());

        fs::write(root.join("installer.exe"), b"installer file").unwrap();
        let _ = ready(&mut engine);
        let selections = engine
            .queue
            .iter()
            .filter(|row| row["name"].as_str().unwrap().starts_with("installer."))
            .map(|row| json!({"id": row["id"], "folder": "Installers"}))
            .collect::<Vec<_>>();
        let preview = command(
            &mut engine,
            json!({"op":"plan_move","items":selections,"bundle":true}),
        );
        assert_eq!(preview["error"], "");
        assert_eq!(preview["plan"]["entries"].as_array().unwrap().len(), 2);
        let applied = command(
            &mut engine,
            json!({"op":"apply_move","id":preview["plan"]["id"]}),
        );
        assert_eq!(applied["error"], "");
        assert_eq!(
            applied["history"][0]["group"],
            applied["history"][1]["group"]
        );
        assert!(
            root.join("Installers/installer.exe").exists()
                && root.join("Installers/installer.bin").exists()
        );
    }
    fn fixture() -> (TempDir, Engine) {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("Downloads");
        fs::create_dir(&root).unwrap();
        let mut engine =
            Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
        engine.config = Config::initial_for("ru", "ru".into());
        engine.config.root = root;
        engine.persist(engine.config.clone()).unwrap();
        (temp, engine)
    }
    fn ready(engine: &mut Engine) -> String {
        let now = Instant::now();
        engine.scan_at(now).unwrap();
        engine.scan_at(now + Duration::from_secs(61)).unwrap();
        engine.queue.iter().find(|r| r["ready"] == true).unwrap()["id"]
            .as_str()
            .unwrap()
            .into()
    }
    #[test]
    fn precise_rules_win_and_conditions_are_combined() {
        let mut config = Config::initial();
        let mut rule = config.rules[0].clone();
        rule.name = "Screenshot".into();
        rule.condition.pattern = "Screenshot*".into();
        config.rules.insert(0, rule);
        assert_eq!(
            config
                .decision(Path::new("Screenshot01.PNG"))
                .unwrap()
                .0
                .name,
            "Screenshot"
        );
        assert!(config.decision(Path::new("Screenshot01.zip")).is_none());
        config.exclusions.push(Condition {
            extensions: vec![],
            pattern: "Screenshot*".into(),
            domain: String::new(),
        });
        assert!(config.decision(Path::new("Screenshot01.png")).is_none());
    }
    #[test]
    fn collision_undo_and_manual_suppression() {
        let (_temp, mut engine) = fixture();
        let source = engine.config.root.join("photo.png");
        fs::write(&source, b"new").unwrap();
        let dest = engine.config.root.join("Картинки");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("photo.png"), b"existing").unwrap();
        let id = ready(&mut engine);
        engine.move_one(&id, "Картинки").unwrap();
        assert_eq!(fs::read(dest.join("photo.png")).unwrap(), b"existing");
        assert_eq!(fs::read(dest.join("photo (2).png")).unwrap(), b"new");
        engine.undo(1).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"new");
        engine.scan_at(Instant::now()).unwrap();
        assert_eq!(engine.queue[0]["destination"], "");
    }
    #[test]
    fn changed_source_cannot_be_moved_even_at_same_size() {
        let (_temp, mut engine) = fixture();
        let source = engine.config.root.join("a.png");
        fs::write(&source, b"123").unwrap();
        let id = ready(&mut engine);
        fs::write(&source, b"456").unwrap();
        assert!(engine.move_one(&id, "Картинки").is_err());
        assert_eq!(fs::read(source).unwrap(), b"456");
    }
    #[test]
    fn temporary_files_and_recent_changes_stay_put() {
        let (_temp, mut engine) = fixture();
        fs::write(engine.config.root.join("a.png.crdownload"), b"x").unwrap();
        fs::write(engine.config.root.join("b.png.part"), b"x").unwrap();
        let source = engine.config.root.join("c.png");
        fs::write(&source, b"x").unwrap();
        let now = Instant::now();
        engine.scan_at(now).unwrap();
        assert_eq!(engine.queue.len(), 1);
        assert_eq!(engine.queue[0]["ready"], false);
        fs::write(source, b"xx").unwrap();
        engine.scan_at(now + Duration::from_secs(61)).unwrap();
        assert_eq!(engine.queue[0]["ready"], false);
    }
    #[test]
    fn undo_refuses_occupied_source_or_modified_destination() {
        let (_temp, mut engine) = fixture();
        let source = engine.config.root.join("a.png");
        fs::write(&source, b"original").unwrap();
        let id = ready(&mut engine);
        engine.move_one(&id, "Картинки").unwrap();
        fs::write(&source, b"occupied").unwrap();
        assert!(engine.undo(1).is_err());
        fs::remove_file(&source).unwrap();
        fs::write(engine.config.root.join("Картинки/a.png"), b"changed").unwrap();
        assert!(engine.undo(1).is_err());
        assert!(!source.exists());
    }
    #[test]
    fn paths_cannot_escape_or_follow_symlinks() {
        let (_temp, engine) = fixture();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), engine.config.root.join("link")).unwrap();
        assert!(safe_destination(&engine.config.root, Path::new("../escape"), true).is_err());
        assert!(safe_destination(&engine.config.root, Path::new("link/child"), true).is_err());
        assert!(safe_destination(&engine.config.root, outside.path(), true).is_err());
    }
    #[test]
    fn interrupted_rename_is_reconciled_without_deleting_files() {
        let (_temp, mut engine) = fixture();
        let source = engine.config.root.join("a.png");
        fs::write(&source, b"data").unwrap();
        let snapshot = Snapshot::read(&source).unwrap();
        let target = safe_destination(&engine.config.root, Path::new("Картинки"), true)
            .unwrap()
            .join("a.png");
        engine.db.execute("INSERT INTO operations(source,destination,snapshot,state) VALUES(?1,?2,?3,'planned')", params![bytes(&source), bytes(&target), serde_json::to_string(&snapshot).unwrap()]).unwrap();
        rename_noreplace(&source, &target).unwrap();
        engine.recover().unwrap();
        assert_eq!(engine.history().unwrap()[0]["state"], "moved");
        engine.undo(1).unwrap();
        assert_eq!(fs::read(source).unwrap(), b"data");
    }
    #[test]
    fn rename_does_not_overwrite_even_if_destination_appears_late() {
        let temp = TempDir::new().unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        fs::write(&a, b"source").unwrap();
        fs::write(&b, b"target").unwrap();
        assert!(rename_noreplace(&a, &b).is_err());
        assert_eq!(fs::read(a).unwrap(), b"source");
        assert_eq!(fs::read(b).unwrap(), b"target");
    }
    #[test]
    fn malformed_import_does_not_replace_settings() {
        let (temp, mut engine) = fixture();
        let previous = fs::read(&engine.config_path).unwrap();
        let import = temp.path().join("bad.json");
        fs::write(&import, b"{\"version\":999}").unwrap();
        let output = engine.command(&json!({"op":"import","path":import}).to_string());
        assert!(!serde_json::from_str::<Value>(&output).unwrap()["error"]
            .as_str()
            .unwrap()
            .is_empty());
        assert_eq!(fs::read(&engine.config_path).unwrap(), previous);
    }
    #[test]
    fn internal_settings_and_journal_cannot_be_sorted() {
        let (temp, mut engine) = fixture();
        let mut config = engine.config.clone();
        config.root = temp.path().join("state");
        assert!(engine.persist(config).is_err());
        let mut config = engine.config.clone();
        config.root = temp.path().join("config");
        assert!(engine.persist(config).is_err());
    }
    #[test]
    fn hidden_files_are_controlled_by_editable_exclusions() {
        let (_temp, mut engine) = fixture();
        fs::write(engine.config.root.join(".hidden.png"), b"data").unwrap();
        engine.scan_at(Instant::now()).unwrap();
        assert!(engine.queue.is_empty());
        engine.config.exclusions.clear();
        let token = ready(&mut engine);
        engine.move_one(&token, "Картинки").unwrap();
        assert!(engine.config.root.join("Картинки/.hidden.png").exists());
    }
    #[test]
    fn another_instance_cannot_open_the_same_journal() {
        let (temp, _engine) = fixture();
        assert!(Engine::open(&temp.path().join("config"), &temp.path().join("state")).is_err());
    }
    #[test]
    fn automatic_moves_only_finished_known_files() {
        let (_temp, mut engine) = fixture();
        engine.config.mode = "automatic".into();
        let root = engine.config.root.clone();
        fs::write(root.join("image.png"), b"image").unwrap();
        fs::write(root.join("unknown.iso"), b"archive").unwrap();
        fs::write(root.join("unfinished.png.part"), b"partial").unwrap();
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        assert!(root.join("image.png").exists());
        engine.tick_at(now + Duration::from_secs(59)).unwrap();
        assert!(root.join("image.png").exists());
        engine.tick_at(now + Duration::from_secs(61)).unwrap();
        assert!(root.join("Картинки/image.png").exists());
        assert!(root.join("unknown.iso").exists());
        assert!(root.join("unfinished.png.part").exists());
        assert_eq!(engine.history().unwrap().len(), 1);
    }
    #[test]
    fn source_scoped_rules_and_manual_folders_keep_destinations_separate() {
        let (temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let extra = temp.path().join("Screenshots");
        fs::create_dir(&extra).unwrap();
        fs::write(root.join("test.png"), b"from Downloads").unwrap();
        fs::write(extra.join("test.png"), b"from Screenshots").unwrap();
        let mut config = engine.config.clone();
        config.mode = "automatic".into();
        config.sources.push(Source {
            path: extra.clone(),
            automatic: false,
            only_new: false,
        });
        config.categories.push(Category {
            id: "screenshots".into(),
            name: "Скриншоты".into(),
            folder: "Скриншоты".into(),
            device: None,
            volume: None,
        });
        let mut scoped = config.rules[0].clone();
        scoped.id = "scoped".into();
        scoped.source = Some(extra.clone());
        scoped.category_id = "screenshots".into();
        config.rules.insert(0, scoped);
        engine.persist(config).unwrap();
        let response: Value = serde_json::from_str(&engine.command(&json!({
            "op": "test", "source": extra, "condition": {"extensions": ["png"], "pattern": ""}
        }).to_string())).unwrap();
        assert_eq!(response["matches"], json!([extra.join("test.png")]));
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        engine.tick_at(now + Duration::from_secs(60)).unwrap();
        assert!(root.join("Картинки/test.png").exists());
        assert!(extra.join("test.png").exists());
        assert_eq!(engine.queue[0]["destination"], "Скриншоты");
        let mut config = engine.config.clone();
        config.sources[0].automatic = true;
        engine.persist(config).unwrap();
        assert_eq!(engine.config.mode, "manual");
        engine.config.mode = "automatic".into();
        engine.tick_at(now + Duration::from_secs(61)).unwrap();
        assert_eq!(
            fs::read(extra.join("Скриншоты/test.png")).unwrap(),
            b"from Screenshots"
        );
        assert!(!root.join("Скриншоты").exists());
    }
    #[test]
    fn backlog_protection_survives_restart_and_disabling_requests_preview() {
        let (temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        fs::write(root.join("existing.png"), b"keep").unwrap();
        let mut config = engine.config.clone();
        config.only_new = true;
        config.mode = "automatic".into();
        engine.persist(config).unwrap();
        drop(engine);
        fs::write(root.join("new.png"), b"move").unwrap();
        let mut engine =
            Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        engine.tick_at(now + Duration::from_secs(60)).unwrap();
        assert!(root.join("Картинки/new.png").exists());
        assert!(root.join("existing.png").exists());
        assert_eq!(engine.queue[0]["manual_only"], true);
        let mut config = engine.config.clone();
        config.only_new = false;
        engine.persist(config).unwrap();
        assert_eq!(engine.config.mode, "manual");
        engine.tick_at(now + Duration::from_secs(61)).unwrap();
        assert!(root.join("existing.png").exists());
    }
    #[test]
    fn unavailable_source_does_not_interrupt_other_folders() {
        let (temp, mut engine) = fixture();
        let extra = temp.path().join("Offline");
        fs::create_dir(&extra).unwrap();
        let mut config = engine.config.clone();
        config.sources.push(Source {
            path: extra.clone(),
            automatic: false,
            only_new: false,
        });
        engine.persist(config).unwrap();
        fs::remove_dir(extra).unwrap();
        let root = engine.config.root.clone();
        fs::write(root.join("new.png"), b"move").unwrap();
        engine.config.mode = "automatic".into();
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        engine.tick_at(now + Duration::from_secs(60)).unwrap();
        assert!(root.join("Картинки/new.png").exists());
        assert_eq!(engine.source_errors.len(), 1);
    }
    #[test]
    fn suggested_files_and_exclusions_are_not_automatic() {
        let (_temp, mut engine) = fixture();
        engine.config.mode = "automatic".into();
        engine.config.rules[0].action = "suggest".into();
        fs::write(engine.config.root.join("image.png"), b"image").unwrap();
        fs::write(engine.config.root.join(".hidden.txt"), b"hidden").unwrap();
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        engine.tick_at(now + Duration::from_secs(61)).unwrap();
        assert!(engine.config.root.join("image.png").exists());
        assert!(engine.config.root.join(".hidden.txt").exists());
        assert!(engine.history().unwrap().is_empty());
        assert_eq!(engine.queue.len(), 1);
        assert_eq!(engine.queue[0]["action"], "suggest");
    }
    #[test]
    fn paused_mode_and_pause_guard_stop_automatic_moves() {
        let (_temp, mut engine) = fixture();
        fs::write(engine.config.root.join("image.png"), b"image").unwrap();
        engine.config.mode = "paused".into();
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        engine.tick_at(now + Duration::from_secs(61)).unwrap();
        assert!(engine.config.root.join("image.png").exists());
        engine.config.mode = "automatic".into();
        engine.pause_guard.store(true, Ordering::Release);
        engine.tick_at(now + Duration::from_secs(62)).unwrap();
        assert!(engine.config.root.join("image.png").exists());
        engine.pause_guard.store(false, Ordering::Release);
        engine.tick_at(now + Duration::from_secs(63)).unwrap();
        assert!(engine.config.root.join("Картинки/image.png").exists());
    }
    #[test]
    fn restored_and_deferred_files_stay_manual_in_auto_mode() {
        let (_temp, mut engine) = fixture();
        let source = engine.config.root.join("image.png");
        fs::write(&source, b"image").unwrap();
        let id = ready(&mut engine);
        engine.move_one(&id, "Картинки").unwrap();
        engine.undo(1).unwrap();
        engine.config.mode = "automatic".into();
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        engine.tick_at(now + Duration::from_secs(61)).unwrap();
        assert!(source.exists());
        let other = engine.config.root.join("other.png");
        fs::write(&other, b"other").unwrap();
        engine
            .db
            .execute(
                "INSERT INTO deferred(path) VALUES(?1)",
                params![bytes(&other)],
            )
            .unwrap();
        engine.tick_at(now + Duration::from_secs(62)).unwrap();
        engine.tick_at(now + Duration::from_secs(123)).unwrap();
        assert!(other.exists());
        assert!(source.exists());
    }
    #[test]
    fn automatic_failure_is_recorded_and_is_not_retried_silently() {
        let (_temp, mut engine) = fixture();
        let source = engine.config.root.join("image.png");
        fs::write(&source, b"old").unwrap();
        let _id = ready(&mut engine);
        fs::write(&source, b"changed").unwrap();
        engine.config.mode = "automatic".into();
        assert_eq!(engine.automatic_moves().unwrap(), 0);
        assert_eq!(engine.history().unwrap()[0]["state"], "error");
        assert_eq!(fs::read(&source).unwrap(), b"changed");
        let now = Instant::now();
        engine.tick_at(now).unwrap();
        engine.tick_at(now + Duration::from_secs(61)).unwrap();
        assert!(source.exists());
        assert_eq!(engine.history().unwrap().len(), 1);
        assert_eq!(engine.queue[0]["manual_only"], true);
    }
    #[test]
    fn preview_tokens_survive_background_scans_but_not_file_changes() {
        let (_temp, mut engine) = fixture();
        let source = engine.config.root.join("image.png");
        fs::write(&source, b"old").unwrap();
        let now = Instant::now();
        engine.scan_at(now).unwrap();
        let id = engine.queue[0]["id"].clone();
        engine.scan_at(now + Duration::from_secs(15)).unwrap();
        assert_eq!(engine.queue[0]["id"], id);
        fs::write(source, b"different").unwrap();
        engine.scan_at(now + Duration::from_secs(16)).unwrap();
        assert_ne!(engine.queue[0]["id"], id);
        assert_eq!(engine.queue[0]["ready"], false);
    }
    #[test]
    fn import_and_folder_changes_require_fresh_auto_confirmation() {
        let (temp, mut engine) = fixture();
        let mut imported = engine.config.clone();
        imported.mode = "automatic".into();
        let file = temp.path().join("import.json");
        fs::write(&file, serde_json::to_vec(&imported).unwrap()).unwrap();
        let response = engine.command(&json!({"op":"import","path":file}).to_string());
        assert_eq!(
            serde_json::from_str::<Value>(&response).unwrap()["error"],
            ""
        );
        assert_eq!(engine.config.mode, "manual");
        let other = temp.path().join("Other downloads");
        fs::create_dir(&other).unwrap();
        let mut config = engine.config.clone();
        config.root = other;
        config.mode = "automatic".into();
        engine.persist(config).unwrap();
        assert_eq!(engine.config.mode, "manual");
    }
    #[test]
    fn first_run_cannot_enable_automatic_mode() {
        let temp = TempDir::new().unwrap();
        let mut engine =
            Engine::open(&temp.path().join("config"), &temp.path().join("state")).unwrap();
        let response: Value = serde_json::from_str(
            &engine.command("{\"op\":\"set_mode\",\"mode\":\"automatic\",\"request_id\":42}"),
        )
        .unwrap();
        assert!(!response["error"].as_str().unwrap().is_empty());
        assert_eq!(response["request_id"], 42);
        assert_eq!(response["operation"], "set_mode");
        assert_eq!(engine.config.mode, "manual");
    }
    #[test]
    fn old_json_defaults_to_manual_and_system_theme() {
        let (_temp, engine) = fixture();
        let mut json = serde_json::to_value(&engine.config).unwrap();
        for key in ["mode", "theme", "autostart", "setup_complete"] {
            json.as_object_mut().unwrap().remove(key);
        }
        let config: Config = serde_json::from_value(json).unwrap();
        assert_eq!(config.mode, "manual");
        assert_eq!(config.theme, "system");
        assert!(!config.autostart);
        assert!(config.setup_complete);
    }
    #[test]
    fn theme_before_setup_does_not_start_watching_or_enable_automation() {
        let temp = TempDir::new().unwrap();
        let config = temp.path().join("config");
        let state = temp.path().join("state");
        let mut engine = Engine::open(&config, &state).unwrap();
        let response: Value =
            serde_json::from_str(&engine.command("{\"op\":\"set_theme\",\"theme\":\"dark\"}"))
                .unwrap();
        assert_eq!(response["error"], "");
        assert_eq!(response["first_run"], true);
        drop(engine);
        let mut restarted = Engine::open(&config, &state).unwrap();
        assert_eq!(restarted.config.theme, "dark");
        assert!(restarted.first_run);
        assert_eq!(restarted.config.mode, "manual");
        let reply: Value = serde_json::from_str(
            &restarted.command("{\"op\":\"set_mode\",\"mode\":\"automatic\"}"),
        )
        .unwrap();
        assert!(!reply["error"].as_str().unwrap().is_empty());
    }
    #[test]
    fn compound_extension_collision_preserves_tar_gz_suffix() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let dest = root.join("Картинки");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("backup.tar.gz"), b"old").unwrap();
        fs::write(root.join("backup.tar.gz"), b"new").unwrap();
        let id = ready(&mut engine);
        engine.move_one(&id, "Картинки").unwrap();
        assert_eq!(fs::read(dest.join("backup (2).tar.gz")).unwrap(), b"new");
    }
    #[test]
    fn stale_deferred_and_manual_only_entries_are_pruned_when_removed() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let deferred_file = root.join("later.png");
        let manual_file = root.join("restored.png");
        fs::write(&deferred_file, b"one").unwrap();
        fs::write(&manual_file, b"two").unwrap();
        engine
            .db
            .execute(
                "INSERT INTO deferred(path) VALUES(?1)",
                [bytes(&deferred_file)],
            )
            .unwrap();
        engine
            .db
            .execute(
                "INSERT INTO manual_only(path) VALUES(?1)",
                [bytes(&manual_file)],
            )
            .unwrap();
        fs::remove_file(&deferred_file).unwrap();
        fs::remove_file(&manual_file).unwrap();
        engine.scan_at(Instant::now()).unwrap();
        fs::write(&deferred_file, b"fresh one").unwrap();
        fs::write(&manual_file, b"fresh two").unwrap();
        engine.scan_at(Instant::now()).unwrap();
        assert_eq!(engine.queue.len(), 2);
        assert!(engine.queue.iter().all(|row| row["manual_only"] == false));
    }
    #[test]
    fn read_only_directory_bundle_moves_across_devices() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp, mut engine) = fixture();
        let other = TempDir::new_in("/dev/shm").unwrap();
        let folder = other.path().join("archive");
        fs::create_dir(&folder).unwrap();
        let root = engine.config.root.clone();
        let game = root.join("ReadOnlyGame");
        let locked = game.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("data.bin"), b"assets").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let added = command(&mut engine, json!({"op": "add_directory", "path": game}));
        assert_eq!(added["error"], "");
        let token = ready(&mut engine);
        engine.move_one(&token, folder.to_str().unwrap()).unwrap();
        assert!(!game.exists());
        assert_eq!(
            fs::read(folder.join("ReadOnlyGame/locked/data.bin")).unwrap(),
            b"assets"
        );
        payload::remove_tree(&folder.join("ReadOnlyGame")).unwrap();
    }
    #[test]
    fn directory_tree_manifest_detects_nested_file_edits_after_rename() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("Bundle");
        let nested = source.join("sub");
        fs::create_dir_all(&nested).unwrap();
        let file = nested.join("data.bin");
        fs::write(&file, b"before").unwrap();

        let manifest = payload::tree_manifest(&source).unwrap();
        let outer_before = Stamp::of(&fs::symlink_metadata(&source).unwrap());
        let holding = temp.path().join(".holding");
        fs::rename(&source, &holding).unwrap();
        assert!(manifest.verify(&holding, true).is_ok());

        std::thread::sleep(Duration::from_millis(20));
        let held_file = holding.join("sub/data.bin");
        fs::write(&held_file, b"after!").unwrap();
        let outer_after = Stamp::of(&fs::symlink_metadata(&holding).unwrap());
        assert_eq!(outer_after.mtime, outer_before.mtime);
        assert_eq!(outer_after.mtime_ns, outer_before.mtime_ns);
        assert!(manifest.verify(&holding, true).is_err());

        let updated = payload::tree_manifest(&holding).unwrap();
        fs::write(holding.join("sub/extra.txt"), b"new").unwrap();
        assert!(updated.verify(&holding, true).is_err());
    }
    #[test]
    fn failed_set_mode_restores_pause_guard_and_avoids_empty_batches() {
        let (_temp, mut engine) = fixture();
        engine.config.mode = "automatic".into();
        engine.pause_guard.store(true, Ordering::Release);
        let reply = command(
            &mut engine,
            json!({"op": "set_mode", "mode": "invalid_mode"}),
        );
        assert!(!reply["error"].as_str().unwrap().is_empty());
        assert!(!engine.pause_guard.load(Ordering::Acquire));
        fs::write(engine.config.root.join("image.png"), b"image").unwrap();
        let _ = ready(&mut engine);
        engine.pause_guard.store(true, Ordering::Release);
        assert_eq!(engine.automatic_moves().unwrap(), 0);
        let batch_count: i64 = engine
            .db
            .query_row("SELECT count(*) FROM batches", [], |row| row.get(0))
            .unwrap();
        assert_eq!(batch_count, 0);
    }
    #[test]
    fn duplicate_search_skips_unreadable_subdirectories() {
        use std::os::unix::fs::PermissionsExt;
        let (temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        fs::write(root.join("target.bin"), b"same bytes").unwrap();
        let search = temp.path().join("search");
        let denied = search.join("denied");
        let visible = search.join("visible");
        fs::create_dir_all(&denied).unwrap();
        fs::create_dir_all(&visible).unwrap();
        fs::write(visible.join("copy.bin"), b"same bytes").unwrap();
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
        let token = ready(&mut engine);
        let reply = command(
            &mut engine,
            json!({"op": "find_duplicates", "id": token, "path": search}),
        );
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(reply["error"], "");
        assert_eq!(reply["duplicates"], json!([visible.join("copy.bin")]));
    }
    #[test]
    fn domain_condition_matches_exact_and_subdomains() {
        let condition = Condition {
            extensions: vec!["zip".into()],
            pattern: String::new(),
            domain: "nexusmods.com".into(),
        };
        assert!(condition.validate().is_ok());
        assert!(condition.matches_with_origin(Path::new("mod.zip"), Some("nexusmods.com")));
        assert!(condition.matches_with_origin(Path::new("mod.zip"), Some("files.nexusmods.com")));
        assert!(!condition.matches_with_origin(Path::new("mod.zip"), Some("evilnexusmods.com")));
        assert!(!condition.matches_with_origin(Path::new("mod.zip"), None));
        let bad = Condition {
            extensions: vec![],
            pattern: String::new(),
            domain: "https://nexusmods.com".into(),
        };
        assert!(bad.validate().is_err());
    }
    #[test]
    fn language_switch_updates_catalog_and_persists_before_setup() {
        let temp = TempDir::new().unwrap();
        let config = temp.path().join("config");
        let state = temp.path().join("state");
        let mut engine = Engine::open(&config, &state).unwrap();
        let en = command(&mut engine, json!({"op": "set_language", "language": "en"}));
        assert_eq!(en["error"], "");
        assert_eq!(en["language"], "en");
        assert_eq!(en["strings"]["nav.queue"], "Queue");
        let ru = command(&mut engine, json!({"op": "set_language", "language": "ru"}));
        assert_eq!(ru["error"], "");
        assert_eq!(ru["language"], "ru");
        assert_eq!(ru["strings"]["nav.queue"], "Очередь");
        drop(engine);
        let restarted = Engine::open(&config, &state).unwrap();
        assert_eq!(restarted.config.language, "ru");
        assert!(restarted.first_run);
    }
    #[test]
    fn numeric_download_renames_on_move_using_saved_page_title() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let file = root.join("_133337474.mp4");
        fs::write(&file, b"video bytes").unwrap();
        let db = Connection::open(engine.state_directory.join("download-origins.sqlite3")).unwrap();
        download_origin::create_tables(&db).unwrap();
        let snapshot = Snapshot::read(&file).unwrap();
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
                "https://v14.vost.pw/tip/tv/4056.html",
                "https://d2.vost.pw/133337474.mp4"
            ],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO download_titles VALUES(?1,?2)",
            params![id, "О моём перерождении в меч 2 — 6 серия"],
        )
        .unwrap();
        drop(db);

        let token = ready(&mut engine);
        let plan = command(
            &mut engine,
            json!({"op": "plan_move", "items": [{"id": token, "folder": "Картинки"}]}),
        );
        assert_eq!(plan["error"], "");
        let expected = root.join("Картинки/О моём перерождении в меч 2 — 6 серия.mp4");
        assert_eq!(plan["plan"]["entries"][0]["destination"], json!(expected));
        let applied = command(
            &mut engine,
            json!({"op": "apply_move", "id": plan["plan"]["id"]}),
        );
        assert_eq!(applied["error"], "");
        assert!(expected.is_file());
        assert!(!file.exists());
    }
    #[test]
    fn trash_rejects_unready_file_without_deleting() {
        let (_temp, mut engine) = fixture();
        let file = engine.config.root.join("fresh.bin");
        fs::write(&file, b"still downloading").unwrap();
        engine.scan_at(Instant::now()).unwrap();
        let token = engine.queue[0]["id"].as_str().unwrap().to_owned();
        let reply = command(&mut engine, json!({"op": "trash", "ids": [token]}));
        assert!(!reply["error"].as_str().unwrap().is_empty());
        assert!(file.is_file());
    }
    #[test]
    fn set_autostart_preserves_queue_and_pending() {
        let (_temp, mut engine) = fixture();
        let file = engine.config.root.join("note.txt");
        fs::write(&file, b"hello").unwrap();
        let _ = ready(&mut engine);
        let reply = command(&mut engine, json!({"op": "set_autostart", "enabled": true}));
        assert_eq!(reply["error"], "");
        assert_eq!(reply["queue"].as_array().unwrap().len(), 1);
        assert!(!engine.pending.is_empty());
        let off = command(
            &mut engine,
            json!({"op": "set_autostart", "enabled": false}),
        );
        assert_eq!(off["error"], "");
        assert_eq!(off["queue"].as_array().unwrap().len(), 1);
    }
    #[test]
    fn domain_exclusion_on_subtitle_does_not_block_video_move() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let video = root.join("Show.S01E01.mkv");
        let sub = root.join("Show.S01E01.ru.srt");
        fs::write(&video, b"video data").unwrap();
        fs::write(&sub, b"subtitle data").unwrap();

        let db = Connection::open(engine.state_directory.join("download-origins.sqlite3")).unwrap();
        download_origin::create_tables(&db).unwrap();
        let sub_snap = Snapshot::read(&sub).unwrap();
        let s = sub_snap.stamp;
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
                sub_snap.hash,
                "https://ignored-subs.example/sub",
                "https://ignored-subs.example/Show.S01E01.ru.srt"
            ],
        )
        .unwrap();
        drop(db);

        let mut config = engine.config.clone();
        config.exclusions.push(Condition {
            extensions: vec!["srt".into()],
            pattern: String::new(),
            domain: "ignored-subs.example".into(),
        });
        config.rules.insert(
            0,
            Rule {
                id: "videos".into(),
                name: "Videos".into(),
                condition: Condition {
                    extensions: vec!["mkv".into()],
                    pattern: String::new(),
                    domain: String::new(),
                },
                category_id: "pictures".into(),
                action: "move".into(),
                active: true,
                source: None,
                seasons: false,
            },
        );
        let saved = command(&mut engine, json!({"op": "save", "config": config}));
        assert_eq!(saved["error"], "");
        let now = Instant::now();
        engine.scan_at(now).unwrap();
        engine.scan_at(now + Duration::from_secs(61)).unwrap();
        assert_eq!(engine.queue.len(), 1);
        assert_eq!(engine.queue[0]["name"], "Show.S01E01.mkv");
        assert_eq!(engine.queue[0]["ready"], true);
        let token = engine.queue[0]["id"].as_str().unwrap().to_owned();
        let plan = command(
            &mut engine,
            json!({"op": "plan_move", "items": [{"id": token, "folder": "Картинки"}]}),
        );
        assert_eq!(plan["error"], "");
        let applied = command(
            &mut engine,
            json!({"op": "apply_move", "id": plan["plan"]["id"]}),
        );
        assert_eq!(applied["error"], "");
        assert!(root.join("Картинки/Show.S01E01.mkv").is_file());
        assert!(sub.is_file());
    }
    #[test]
    fn carry_in_preserves_hidden_and_location_metadata_after_move() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let file = root.join("clip.png");
        fs::write(&file, b"png payload").unwrap();
        let db = Connection::open(engine.state_directory.join("download-origins.sqlite3")).unwrap();
        download_origin::create_tables(&db).unwrap();
        let snap = Snapshot::read(&file).unwrap();
        let s = snap.stamp;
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
                snap.hash,
                "https://example.org/gallery",
                "https://example.org/clip.png"
            ],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO download_locations VALUES(?1,?2)",
            params![id, bytes(&file)],
        )
        .unwrap();
        db.execute(
            "INSERT INTO download_titles VALUES(?1,?2)",
            params![id, "Gallery clip"],
        )
        .unwrap();
        db.execute("INSERT INTO download_hidden VALUES(?1)", params![id])
            .unwrap();
        drop(db);

        let token = ready(&mut engine);
        let plan = command(
            &mut engine,
            json!({"op": "plan_move", "items": [{"id": token, "folder": "Картинки"}]}),
        );
        let applied = command(
            &mut engine,
            json!({"op": "apply_move", "id": plan["plan"]["id"]}),
        );
        assert_eq!(applied["error"], "");
        let moved = root.join("Картинки/clip.png");
        assert!(moved.is_file());

        let db = Connection::open(engine.state_directory.join("download-origins.sqlite3")).unwrap();
        let moved_snap = Snapshot::read(&moved).unwrap();
        let title = download_origin::title_for_file(&db, &moved, &moved_snap.stamp);
        assert_eq!(title.as_deref(), Some("Gallery clip"));
        let hidden_rows: i64 = db
            .query_row("SELECT count(*) FROM download_hidden", [], |row| row.get(0))
            .unwrap();
        assert!(hidden_rows >= 1);
        let moved_location: Vec<u8> = db
            .query_row(
                "SELECT path FROM download_locations ORDER BY origin DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(from_bytes(moved_location), moved);
    }
    #[test]
    fn planned_numeric_rename_drives_season_folder_and_category_id() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let mut config = engine.config.clone();
        config.rules.insert(
            0,
            Rule {
                id: "anime".into(),
                name: "Anime".into(),
                condition: Condition {
                    extensions: vec!["mp4".into()],
                    pattern: String::new(),
                    domain: String::new(),
                },
                category_id: "pictures".into(),
                action: "move".into(),
                active: true,
                source: None,
                seasons: true,
            },
        );
        let saved = command(&mut engine, json!({"op": "save", "config": config}));
        assert_eq!(saved["error"], "");

        let file = root.join("_133337474.mp4");
        fs::write(&file, b"anime video bytes").unwrap();
        let db = Connection::open(engine.state_directory.join("download-origins.sqlite3")).unwrap();
        download_origin::create_tables(&db).unwrap();
        let snap = Snapshot::read(&file).unwrap();
        let s = snap.stamp;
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
                snap.hash,
                "https://v14.vost.pw/tip/tv/4056.html",
                "https://d2.vost.pw/_133337474.mp4"
            ],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO download_titles VALUES(?1,?2)",
            params![id, "О моём перерождении в меч — S02E06"],
        )
        .unwrap();
        drop(db);

        let token = ready(&mut engine);
        let row = &engine.queue[0];
        assert_eq!(
            row["planned_name"],
            "О моём перерождении в меч — S02E06.mp4"
        );
        assert_eq!(row["category_id"], "pictures");
        assert_eq!(row["destination"], "Картинки/Сезон 02");
        assert_eq!(row["action"], "move");
        let dest = row["destination"].clone();

        let plan = command(
            &mut engine,
            json!({"op": "plan_move", "items": [{"id": token, "folder": dest}]}),
        );
        assert_eq!(plan["error"], "");
        let applied = command(
            &mut engine,
            json!({"op": "apply_move", "id": plan["plan"]["id"]}),
        );
        assert_eq!(applied["error"], "");
        assert!(root
            .join("Картинки/Сезон 02/О моём перерождении в меч — S02E06.mp4")
            .is_file());
    }
    #[test]
    fn failed_undo_without_partial_copy_stays_retryable() {
        let (_temp, mut engine) = fixture();
        let root = engine.config.root.clone();
        let file = root.join("retry.png");
        fs::write(&file, b"bytes").unwrap();
        let token = ready(&mut engine);
        let plan = command(
            &mut engine,
            json!({"op": "plan_move", "items": [{"id": token, "folder": "Картинки"}]}),
        );
        let applied = command(
            &mut engine,
            json!({"op": "apply_move", "id": plan["plan"]["id"]}),
        );
        assert_eq!(applied["error"], "");
        let op_id = applied["history"][0]["id"].as_i64().unwrap();

        fs::write(&file, b"blocker").unwrap();
        let blocked = command(&mut engine, json!({"op": "undo", "id": op_id}));
        assert!(!blocked["error"].as_str().unwrap().is_empty());
        let state: String = engine
            .db
            .query_row("SELECT state FROM operations WHERE id=?1", [op_id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(state, "moved");

        fs::remove_file(&file).unwrap();
        let retried = command(&mut engine, json!({"op": "undo", "id": op_id}));
        assert_eq!(retried["error"], "");
        assert!(file.is_file());
    }
}
