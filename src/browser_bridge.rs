use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const HOST: &str = "net.skyarse.downloads_triage";
const FIREFOX_ID: &str = "download-origins@downloads-triage.skyarse.net";
const CHROMIUM_ID: &str = "bkleepapemahlodlkpmndjnlgjcjkcke";
const WRAPPER_MARKER: &str = "# downloads-triage-browser-bridge";
use crate::core::{download_origin, reverse_download};

const MAX_MESSAGE_SIZE: usize = 256 * 1024;
pub(crate) const MAX_RESPONSE_SIZE: usize = 900 * 1024;
const SOCKET_PROXY_PY: &str = r#"import socket, struct, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(5)
try:
    s.connect(sys.argv[1])
except OSError:
    sys.exit(75)
hdr = sys.stdin.buffer.read(4)
if len(hdr) < 4:
    sys.exit(1)
n = struct.unpack("=I", hdr)[0]
if n == 0 or n > 262144:
    sys.exit(1)
body = sys.stdin.buffer.read(n)
if len(body) < n:
    sys.exit(1)
s.settimeout(120)
s.sendall(hdr + body)
def rx(k):
    b = bytearray()
    while len(b) < k:
        c = s.recv(k - len(b))
        if not c:
            sys.exit(1)
        b.extend(c)
    return bytes(b)
rh = rx(4)
rn = struct.unpack("=I", rh)[0]
if rn == 0 or rn > 1048576:
    sys.exit(1)
sys.stdout.buffer.write(rh + rx(rn))
sys.stdout.buffer.flush()
"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadMessage {
    path: PathBuf,
    page: String,
    file: String,
    size: Option<u64>,
    #[serde(default)]
    title: String,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Query {
    ListDownloads {
        #[serde(default)]
        page: String,
        #[serde(default)]
        candidates: Vec<reverse_download::Candidate>,
        #[serde(default)]
        legacy_before: Option<i64>,
        #[serde(default)]
        preview: bool,
    },
    ShowDownload {
        #[serde(default)]
        page: String,
        id: i64,
    },
    OpenDownload {
        #[serde(default)]
        page: String,
        id: i64,
    },
    ForgetDownload {
        id: i64,
    },
    RestoreHidden,
    OpenApp,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Request {
    Query(Query),
    Download(DownloadMessage),
}

pub(crate) fn is_valid_flatpak_id(id: &str) -> bool {
    !id.is_empty()
        && id.contains('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

pub(crate) fn flatpak_app_id() -> Option<String> {
    if !Path::new("/.flatpak-info").is_file() {
        return None;
    }
    std::env::var("FLATPAK_ID")
        .ok()
        .filter(|id| is_valid_flatpak_id(id))
}

pub(crate) fn host_config_dir() -> Option<PathBuf> {
    if flatpak_app_id().is_some() {
        if let Some(home) = dirs::home_dir() {
            return Some(home.join(".config"));
        }
    }
    dirs::config_dir()
}

pub(crate) fn host_data_local_dir() -> Option<PathBuf> {
    if flatpak_app_id().is_some() {
        if let Some(home) = dirs::home_dir() {
            return Some(home.join(".local/share"));
        }
    }
    dirs::data_local_dir()
}

pub(crate) fn is_flatpak_sandbox_path(path: &Path) -> bool {
    let Some(app_id) = flatpak_app_id() else {
        return false;
    };
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    let sandbox_prefix = home.join(".var/app").join(app_id);
    if path.starts_with(&sandbox_prefix) {
        return true;
    }
    let canonical_path = crate::ipc::canonicalize_existing_prefix(path);
    let canonical_prefix = crate::ipc::canonicalize_existing_prefix(&sandbox_prefix);
    canonical_path.starts_with(canonical_prefix)
}

pub fn executable() -> Result<PathBuf> {
    match std::env::var_os("APPIMAGE") {
        Some(path) => Ok(PathBuf::from(path)),
        None => Ok(std::env::current_exe()?),
    }
}

pub fn extension_directory() -> Result<PathBuf> {
    Ok(bridge_directory()?.join("browser-extensions"))
}

fn data_directory() -> Result<PathBuf> {
    Ok(dirs::data_local_dir()
        .context("Не найдена папка данных")?
        .join("downloads-triage"))
}

fn bridge_directory() -> Result<PathBuf> {
    let data = data_directory()?;
    if is_flatpak_sandbox_path(&data) {
        if let Some(host_data) = host_data_local_dir() {
            return Ok(host_data.join("downloads-triage"));
        }
    }
    Ok(data)
}

fn browser_targets(
    home: &Path,
    config: &Path,
    wrapper: &Path,
) -> Vec<(String, PathBuf, Value, bool)> {
    let manifest = |permission: Value| {
        let mut document = json!({
            "name": HOST,
            "description": crate::i18n::text("en", "app.name"),
            "path": wrapper,
            "type": "stdio",
        });
        document
            .as_object_mut()
            .unwrap()
            .extend(permission.as_object().unwrap().clone());
        document
    };
    let native_name = format!("{HOST}.json");
    let firefox = manifest(json!({"allowed_extensions": [FIREFOX_ID]}));
    let chromium =
        manifest(json!({"allowed_origins": [format!("chrome-extension://{CHROMIUM_ID}/")]}));

    let mut list = vec![
        (
            "Firefox".to_owned(),
            home.join(".mozilla/native-messaging-hosts")
                .join(&native_name),
            firefox.clone(),
            true,
        ),
        (
            "Chromium".to_owned(),
            config
                .join("chromium/NativeMessagingHosts")
                .join(&native_name),
            chromium.clone(),
            true,
        ),
        (
            "Google Chrome".to_owned(),
            config
                .join("google-chrome/NativeMessagingHosts")
                .join(&native_name),
            chromium.clone(),
            true,
        ),
    ];

    let optional: [(&str, PathBuf, PathBuf, &Value); 14] = [
        (
            "Firefox (Flatpak)",
            home.join(".var/app/org.mozilla.firefox"),
            home.join(".var/app/org.mozilla.firefox/.mozilla/native-messaging-hosts"),
            &firefox,
        ),
        (
            "LibreWolf",
            home.join(".librewolf"),
            home.join(".librewolf/native-messaging-hosts"),
            &firefox,
        ),
        (
            "LibreWolf (Flatpak)",
            home.join(".var/app/io.gitlab.librewolf-community"),
            home.join(".var/app/io.gitlab.librewolf-community/.librewolf/native-messaging-hosts"),
            &firefox,
        ),
        (
            "Floorp",
            home.join(".floorp"),
            home.join(".floorp/native-messaging-hosts"),
            &firefox,
        ),
        (
            "Floorp (Flatpak)",
            home.join(".var/app/one.ablaze.floorp"),
            home.join(".var/app/one.ablaze.floorp/.floorp/native-messaging-hosts"),
            &firefox,
        ),
        (
            "Zen",
            home.join(".zen"),
            home.join(".zen/native-messaging-hosts"),
            &firefox,
        ),
        (
            "Zen (Flatpak)",
            home.join(".var/app/app.zen_browser.zen"),
            home.join(".var/app/app.zen_browser.zen/.zen/native-messaging-hosts"),
            &firefox,
        ),
        (
            "Chromium (Flatpak)",
            home.join(".var/app/org.chromium.Chromium"),
            home.join(".var/app/org.chromium.Chromium/config/chromium/NativeMessagingHosts"),
            &chromium,
        ),
        (
            "Chrome (Flatpak)",
            home.join(".var/app/com.google.Chrome"),
            home.join(".var/app/com.google.Chrome/config/google-chrome/NativeMessagingHosts"),
            &chromium,
        ),
        (
            "Brave",
            config.join("BraveSoftware/Brave-Browser"),
            config.join("BraveSoftware/Brave-Browser/NativeMessagingHosts"),
            &chromium,
        ),
        (
            "Brave (Flatpak)",
            home.join(".var/app/com.brave.Browser"),
            home.join(
                ".var/app/com.brave.Browser/config/BraveSoftware/Brave-Browser/NativeMessagingHosts",
            ),
            &chromium,
        ),
        (
            "Vivaldi",
            config.join("vivaldi"),
            config.join("vivaldi/NativeMessagingHosts"),
            &chromium,
        ),
        (
            "Edge",
            config.join("microsoft-edge"),
            config.join("microsoft-edge/NativeMessagingHosts"),
            &chromium,
        ),
        (
            "Edge (Flatpak)",
            home.join(".var/app/com.microsoft.Edge"),
            home.join(".var/app/com.microsoft.Edge/config/microsoft-edge/NativeMessagingHosts"),
            &chromium,
        ),
    ];

    for (label, probe, dir, manifest) in optional {
        let path = dir.join(&native_name);
        let present = probe.is_dir() || path_exists(&path).unwrap_or(false);
        list.push((label.to_owned(), path, manifest.clone(), present));
    }
    list
}

fn registrations(home: &Path, config: &Path, wrapper: &Path) -> Vec<(PathBuf, Value)> {
    browser_targets(home, config, wrapper)
        .into_iter()
        .filter(|(_, _, _, active)| *active)
        .map(|(_, path, manifest, _)| (path, manifest))
        .collect()
}

pub fn registered_browsers() -> Vec<String> {
    let (Some(home), Some(config), Ok(data)) =
        (dirs::home_dir(), host_config_dir(), bridge_directory())
    else {
        return Vec::new();
    };
    let wrapper = data.join("browser-bridge");
    browser_targets(&home, &config, &wrapper)
        .into_iter()
        .filter(|(_, path, _, _)| {
            path_exists(path).unwrap_or(false) && is_owned_manifest(path).unwrap_or(false)
        })
        .map(|(label, _, _, _)| label)
        .collect()
}

fn is_owned_manifest(path: &Path) -> Result<bool> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Ok(false);
    }
    let Ok(value) = serde_json::from_slice::<Value>(&fs::read(path)?) else {
        return Ok(false);
    };
    if value.get("name").and_then(Value::as_str) != Some(HOST) {
        return Ok(false);
    }
    let firefox_ok = value
        .get("allowed_extensions")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(FIREFOX_ID)));
    let chromium_origin = format!("chrome-extension://{CHROMIUM_ID}/");
    let chromium_ok = value
        .get("allowed_origins")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.as_str() == Some(chromium_origin.as_str()))
        });
    Ok(firefox_ok || chromium_ok)
}

pub fn install(executable: &Path) -> Result<()> {
    let home = dirs::home_dir().context("Не найдена домашняя папка")?;
    let config = host_config_dir().context("Не найдена папка настроек")?;
    install_in(&home, &config, &bridge_directory()?, executable)
}

pub fn install_flatpak(app_id: &str) -> Result<()> {
    let home = dirs::home_dir().context("Не найдена домашняя папка")?;
    let config = host_config_dir().context("Не найдена папка настроек")?;
    install_flatpak_in(&home, &config, &bridge_directory()?, app_id)
}

pub fn uninstall() -> Result<()> {
    let home = dirs::home_dir().context("Не найдена домашняя папка")?;
    let config = host_config_dir().context("Не найдена папка настроек")?;
    let bridge = bridge_directory()?;
    uninstall_in(&home, &config, &bridge)?;
    if let Ok(data) = data_directory() {
        if data != bridge {
            let legacy_wrapper = data.join("browser-bridge");
            if path_exists(&legacy_wrapper)?
                && fs::symlink_metadata(&legacy_wrapper)?.is_file()
                && fs::read_to_string(&legacy_wrapper)?
                    .lines()
                    .any(|line| line == WRAPPER_MARKER)
            {
                let _ = fs::remove_file(legacy_wrapper);
            }
        }
    }
    Ok(())
}

fn uninstall_in(home: &Path, config: &Path, data: &Path) -> Result<()> {
    let wrapper = data.join("browser-bridge");
    for (_, path, _, _) in browser_targets(home, config, &wrapper) {
        if path_exists(&path)? {
            ensure!(
                is_owned_manifest(&path)?,
                "Файл для связи с браузером уже занят"
            );
            fs::remove_file(path)?;
        }
    }
    if path_exists(&wrapper)? {
        ensure!(
            fs::symlink_metadata(&wrapper)?.is_file()
                && fs::read_to_string(&wrapper)?
                    .lines()
                    .any(|line| line == WRAPPER_MARKER),
            "Файл для запуска приложения из браузера уже занят"
        );
        fs::remove_file(wrapper)?;
    }
    Ok(())
}

fn shell_quote(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .context("Путь приложения должен быть в UTF-8")?;
    ensure!(!text.contains(['\n', '\r']), "Недопустимый путь приложения");
    Ok(text.replace('\'', "'\"'\"'"))
}

fn install_in(home: &Path, config: &Path, data: &Path, executable: &Path) -> Result<()> {
    let socket = crate::ipc::socket_path_in(data);
    let data_home = data.parent().unwrap_or(home);
    let quoted_data_home = shell_quote(data_home)?;
    let quoted_config_home = shell_quote(config)?;
    let quoted_socket = shell_quote(&socket)?;
    let quote = shell_quote(executable)?;
    let script = format!(
        "#!/bin/sh\n\
         {WRAPPER_MARKER}\n\
         SOCK='{quoted_socket}'\n\
         if [ -S \"$SOCK\" ] && command -v python3 >/dev/null 2>&1; then\n\
           python3 -c '{SOCKET_PROXY_PY}' \"$SOCK\"\n\
           rc=$?\n\
           if [ \"$rc\" -eq 0 ]; then\n\
             exit 0\n\
           elif [ \"$rc\" -ne 75 ]; then\n\
             exit \"$rc\"\n\
           fi\n\
         fi\n\
         if [ -f /.flatpak-info ]; then\n\
           export XDG_DATA_HOME='{quoted_data_home}'\n\
           export XDG_CONFIG_HOME='{quoted_config_home}'\n\
           export APPIMAGE_EXTRACT_AND_RUN=1\n\
         elif ! command -v fusermount3 >/dev/null 2>&1 && ! command -v fusermount >/dev/null 2>&1; then\n\
           export APPIMAGE_EXTRACT_AND_RUN=1\n\
         fi\n\
         exec '{quote}' --record-download\n"
    );
    write_bridge_files(home, config, data, &script)
}

fn install_flatpak_in(home: &Path, config: &Path, data: &Path, app_id: &str) -> Result<()> {
    ensure!(is_valid_flatpak_id(app_id), "Недопустимый ID Flatpak");
    let socket = crate::ipc::socket_path_in(data);
    let quoted_socket = shell_quote(&socket)?;
    let script = format!(
        "#!/bin/sh\n\
         {WRAPPER_MARKER}\n\
         SOCK='{quoted_socket}'\n\
         if [ -S \"$SOCK\" ] && command -v python3 >/dev/null 2>&1; then\n\
           python3 -c '{SOCKET_PROXY_PY}' \"$SOCK\"\n\
           rc=$?\n\
           if [ \"$rc\" -eq 0 ]; then\n\
             exit 0\n\
           elif [ \"$rc\" -ne 75 ]; then\n\
             exit \"$rc\"\n\
           fi\n\
         fi\n\
         if [ -f /.flatpak-info ] && command -v flatpak-spawn >/dev/null 2>&1; then\n\
           exec flatpak-spawn --host flatpak run '{app_id}' --record-download\n\
         fi\n\
         exec flatpak run '{app_id}' --record-download\n"
    );
    write_bridge_files(home, config, data, &script)
}

fn write_bridge_files(home: &Path, config: &Path, data: &Path, script: &str) -> Result<()> {
    let wrapper = data.join("browser-bridge");
    let manifests = registrations(home, config, &wrapper);
    for (path, _) in &manifests {
        if path_exists(path)? {
            ensure!(
                is_owned_manifest(path)?,
                "Файл для связи с браузером уже занят"
            );
        }
    }
    if path_exists(&wrapper)? {
        ensure!(
            fs::symlink_metadata(&wrapper)?.is_file()
                && fs::read_to_string(&wrapper)?
                    .lines()
                    .any(|line| line == WRAPPER_MARKER),
            "Файл для запуска приложения из браузера уже занят"
        );
    }
    let extensions = data.join("browser-extensions");
    let background = include_bytes!("../browser-extension/background.js");
    for (browser, manifest) in [
        (
            "firefox",
            include_bytes!("../browser-extension/firefox.json").as_slice(),
        ),
        (
            "chromium",
            include_bytes!("../browser-extension/chromium.json").as_slice(),
        ),
    ] {
        let directory = extensions.join(browser);
        let versioned;
        let manifest = if let Some(version) = option_env!("DOWNLOADS_TRIAGE_VERSION") {
            let mut document: Value = serde_json::from_slice(manifest)?;
            document["version"] = json!(version);
            versioned = serde_json::to_vec_pretty(&document)?;
            versioned.as_slice()
        } else {
            manifest
        };
        refresh_file(&directory.join("manifest.json"), manifest, 0o600)?;
        refresh_file(&directory.join("background.js"), background, 0o600)?;
        for (name, content) in [
            (
                "animevost.js",
                include_bytes!("../browser-extension/animevost.js").as_slice(),
            ),
            (
                "popup.html",
                include_bytes!("../browser-extension/popup.html").as_slice(),
            ),
            (
                "popup.js",
                include_bytes!("../browser-extension/popup.js").as_slice(),
            ),
            (
                "popup.css",
                include_bytes!("../browser-extension/popup.css").as_slice(),
            ),
            (
                "_locales/en/messages.json",
                include_bytes!("../browser-extension/_locales/en/messages.json").as_slice(),
            ),
            (
                "_locales/ru/messages.json",
                include_bytes!("../browser-extension/_locales/ru/messages.json").as_slice(),
            ),
            (
                "icons/icon.svg",
                include_bytes!("../browser-extension/icons/icon.svg").as_slice(),
            ),
            (
                "icons/icon-16.png",
                include_bytes!("../browser-extension/icons/icon-16.png").as_slice(),
            ),
            (
                "icons/icon-32.png",
                include_bytes!("../browser-extension/icons/icon-32.png").as_slice(),
            ),
            (
                "icons/icon-48.png",
                include_bytes!("../browser-extension/icons/icon-48.png").as_slice(),
            ),
            (
                "icons/icon-128.png",
                include_bytes!("../browser-extension/icons/icon-128.png").as_slice(),
            ),
        ] {
            refresh_file(&directory.join(name), content, 0o600)?;
        }
    }
    refresh_file(&wrapper, script.as_bytes(), 0o700)?;
    for (path, manifest) in manifests {
        refresh_file(&path, &serde_json::to_vec_pretty(&manifest)?, 0o600)?;
    }
    Ok(())
}

pub(crate) fn path_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn refresh_file(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    if fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o777 == mode)
        && fs::read(path).is_ok_and(|existing| existing == content)
    {
        return Ok(());
    }
    write_atomic(path, content, mode)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("Не найдена папка назначения")?;
    fs::create_dir_all(parent)?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let temporary = path.with_extension(format!("{}.{}.new", std::process::id(), timestamp));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn read_message(mut input: impl Read) -> Result<Request> {
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    let size = u32::from_ne_bytes(size) as usize;
    ensure!(
        size > 0 && size <= MAX_MESSAGE_SIZE,
        "Недопустимый размер сообщения браузера"
    );
    let mut payload = vec![0; size];
    input.read_exact(&mut payload)?;
    Ok(serde_json::from_slice(&payload)?)
}

pub(crate) fn handle_frame(payload: &[u8]) -> (Value, bool, bool) {
    match serde_json::from_slice::<Request>(payload) {
        Ok(Request::Query(Query::OpenApp)) => (json!({"ok": true}), false, true),
        Ok(Request::Download(download)) => match download_origin::record(
            &download.path,
            &download.page,
            &download.file,
            download.size,
            &download.title,
        ) {
            Ok(()) => (json!({"ok": true}), true, false),
            Err(error) => (
                json!({"ok": false, "message": error.to_string()}),
                false,
                false,
            ),
        },
        Ok(request) => match handle(request) {
            Ok(reply) => (reply, false, false),
            Err(error) => (
                json!({"ok": false, "message": error.to_string()}),
                false,
                false,
            ),
        },
        Err(error) => (
            json!({"ok": false, "message": error.to_string()}),
            false,
            false,
        ),
    }
}

pub fn serve(input: impl Read, mut output: impl Write) -> Result<()> {
    let response = match read_message(input).and_then(handle) {
        Ok(reply) => reply,
        Err(error) => json!({"ok": false, "message": error.to_string()}),
    };
    let mut payload = serde_json::to_vec(&response)?;
    if payload.len() > MAX_RESPONSE_SIZE {
        payload = serde_json::to_vec(&json!({
            "ok": false,
            "message": "Response exceeded native messaging size limit",
        }))?;
    }
    output.write_all(&(payload.len() as u32).to_ne_bytes())?;
    output.write_all(&payload)?;
    output.flush()?;
    Ok(())
}

fn handle(request: Request) -> Result<Value> {
    match request {
        Request::Download(download) => {
            download_origin::record(
                &download.path,
                &download.page,
                &download.file,
                download.size,
                &download.title,
            )?;
            Ok(json!({"ok": true}))
        }
        Request::Query(Query::ListDownloads {
            page,
            candidates,
            legacy_before,
            preview,
        }) => {
            let mut result = serde_json::to_value(reverse_download::list(
                &page,
                &candidates,
                legacy_before,
                preview,
            )?)?;
            result["ok"] = json!(true);
            Ok(result)
        }
        Request::Query(Query::ShowDownload { page, id }) => {
            Ok(json!({"ok": true, "available": reverse_download::show(&page, id)?}))
        }
        Request::Query(Query::OpenDownload { page, id }) => {
            Ok(json!({"ok": true, "available": reverse_download::open(&page, id)?}))
        }
        Request::Query(Query::ForgetDownload { id }) => {
            reverse_download::forget(id)?;
            Ok(json!({"ok": true}))
        }
        Request::Query(Query::RestoreHidden) => {
            reverse_download::restore_hidden()?;
            Ok(json!({"ok": true}))
        }
        Request::Query(Query::OpenApp) => {
            crate::ipc::show_or_launch(&bridge_directory()?, &executable()?).with_context(
                || crate::i18n::text(crate::i18n::configured_language(), "err.open_app"),
            )?;
            Ok(json!({"ok": true}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_messages_are_framed_and_bounded() {
        let json = br#"{"path":"/mnt/drive/f.zip","page":"https://test.example/page","file":"https://test.example/f.zip","size":42}"#;
        let mut frame = (json.len() as u32).to_ne_bytes().to_vec();
        frame.extend_from_slice(json);
        let Request::Download(message) = read_message(frame.as_slice()).unwrap() else {
            panic!("expected a download");
        };
        assert_eq!(message.path, Path::new("/mnt/drive/f.zip"));
        assert_eq!(message.size, Some(42));
        assert!(read_message((MAX_MESSAGE_SIZE as u32 + 1).to_ne_bytes().as_slice()).is_err());
        assert!(read_message(&frame[..frame.len() - 1]).is_err());

        let open = br#"{"action":"open_download","page":"https://test.example/p","id":42}"#;
        let mut buf = (open.len() as u32).to_ne_bytes().to_vec();
        buf.extend_from_slice(open);
        let Request::Query(Query::OpenDownload { page, id }) = read_message(&buf[..]).unwrap()
        else {
            panic!("expected an open_download query");
        };
        assert_eq!(page, "https://test.example/p");
        assert_eq!(id, 42);
    }

    #[test]
    fn installation_updates_launcher_after_appimage_moves() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = temp.path().join("config");
        let data = temp.path().join("data");
        let old = temp.path().join("Old AppImage");
        let new = temp.path().join("New AppImage");
        let launcher = data.join("browser-bridge");

        fs::write(&old, b"#!/bin/sh\nprintf old").unwrap();
        fs::write(&new, b"#!/bin/sh\nprintf new").unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o700)).unwrap();
        install_in(&home, &config, &data, &old).unwrap();
        fs::remove_file(&old).unwrap();
        assert!(!std::process::Command::new(&launcher)
            .output()
            .unwrap()
            .status
            .success());
        install_in(&home, &config, &data, &new).unwrap();
        let repaired = std::process::Command::new(&launcher).output().unwrap();
        assert!(repaired.status.success());
        assert_eq!(repaired.stdout, b"new");

        let changed = fs::metadata(&launcher).unwrap().modified().unwrap();
        install_in(&home, &config, &data, &new).unwrap();
        assert_eq!(
            fs::metadata(&launcher).unwrap().modified().unwrap(),
            changed
        );
    }

    #[test]
    fn installation_keeps_the_browser_ids_and_rejects_foreign_manifests() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = temp.path().join("config");
        let data = temp.path().join("data");
        let app = temp.path().join("Downloads Triage's AppImage");
        install_in(&home, &config, &data, &app).unwrap();
        install_in(&home, &config, &data, &app).unwrap();
        let wrapper = data.join("browser-bridge");
        let wrapper_text = fs::read_to_string(&wrapper).unwrap();
        assert!(wrapper_text.contains("Triage'\"'\"'s AppImage' --record-download"));
        assert_eq!(
            fs::metadata(&wrapper).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let regs = registrations(&home, &config, &wrapper);
        let firefox = &regs[0].0;
        let chromium = &regs[1].0;
        let text = fs::read_to_string(firefox).unwrap();
        assert!(text.contains(FIREFOX_ID));
        let manifest: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(manifest["description"], "SortBox");
        assert!(fs::read_to_string(chromium).unwrap().contains(CHROMIUM_ID));
        for (browser, source) in [
            ("firefox", include_str!("../browser-extension/firefox.json")),
            (
                "chromium",
                include_str!("../browser-extension/chromium.json"),
            ),
        ] {
            let path = data
                .join("browser-extensions")
                .join(browser)
                .join("manifest.json");
            let installed: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            let mut expected: Value = serde_json::from_str(source).unwrap();
            if let Some(version) = option_env!("DOWNLOADS_TRIAGE_VERSION") {
                expected["version"] = json!(version);
            }
            assert_eq!(installed, expected);
        }
        assert!(data
            .join("browser-extensions/chromium/popup.html")
            .is_file());
        assert!(data
            .join("browser-extensions/firefox/_locales/en/messages.json")
            .is_file());
        assert!(data
            .join("browser-extensions/chromium/_locales/ru/messages.json")
            .is_file());
        fs::write(firefox, "{}").unwrap();
        assert!(install_in(&home, &config, &data, &app).is_err());
        assert!(uninstall_in(&home, &config, &data).is_err());
    }

    #[test]
    fn installation_updates_owned_manifest_and_uninstall_cleans_up() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = temp.path().join("config");
        let old_data = temp.path().join("data-old");
        let new_data = temp.path().join("data-new");
        let app = temp.path().join("Downloads-Triage.AppImage");
        fs::create_dir_all(home.join(".var/app/org.mozilla.firefox")).unwrap();
        fs::create_dir_all(config.join("BraveSoftware/Brave-Browser")).unwrap();
        install_in(&home, &config, &old_data, &app).unwrap();
        install_in(&home, &config, &new_data, &app).unwrap();
        let wrapper = new_data.join("browser-bridge");
        let regs = registrations(&home, &config, &wrapper);
        assert!(regs.len() >= 5);
        for (path, _) in &regs {
            assert!(fs::read_to_string(path)
                .unwrap()
                .contains(&wrapper.to_string_lossy().into_owned()));
        }
        uninstall_in(&home, &config, &new_data).unwrap();
        for (path, _) in &regs {
            assert!(!path.exists());
        }
        assert!(!wrapper.exists());
    }

    #[test]
    fn wrapper_enables_extract_and_run_without_fusermount_and_preserves_host_xdg() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = home.join(".config");
        let data = home.join(".local/share/downloads-triage");
        let app = temp.path().join("Mock.AppImage");
        let wrapper = data.join("browser-bridge");

        fs::write(
            &app,
            b"#!/bin/sh\nprintf '%s' \"$APPIMAGE_EXTRACT_AND_RUN\"",
        )
        .unwrap();
        fs::set_permissions(&app, fs::Permissions::from_mode(0o700)).unwrap();
        install_in(&home, &config, &data, &app).unwrap();

        let script = fs::read_to_string(&wrapper).unwrap();
        assert!(script.contains("/.flatpak-info"));
        assert!(script.contains(&format!(
            "export XDG_DATA_HOME='{}'",
            home.join(".local/share").display()
        )));
        assert!(script.contains(&format!("export XDG_CONFIG_HOME='{}'", config.display())));

        let empty_path = temp.path().join("empty-bin");
        fs::create_dir(&empty_path).unwrap();
        let output = std::process::Command::new("/bin/sh")
            .arg(&wrapper)
            .env("PATH", &empty_path)
            .env_remove("APPIMAGE_EXTRACT_AND_RUN")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"1");
    }

    #[test]
    fn wrapper_proxies_through_daemon_socket_without_invoking_fallback() {
        assert!(!SOCKET_PROXY_PY.contains('\''));
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = home.join(".config");
        let data = home.join(".local/share/downloads-triage");
        let fallback = temp.path().join("Fallback.AppImage");
        let wrapper = data.join("browser-bridge");

        fs::write(
            &fallback,
            b"#!/bin/sh\necho FALLBACK_INVOKED >&2\nexit 99\n",
        )
        .unwrap();
        fs::set_permissions(&fallback, fs::Permissions::from_mode(0o700)).unwrap();
        install_in(&home, &config, &data, &fallback).unwrap();

        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let (cmd_tx, _cmd_rx) = std::sync::mpsc::sync_channel(4);
        let shared_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(cmd_tx)));

        let payload = br#"{"action":"open_app"}"#;
        let mut frame = (payload.len() as u32).to_ne_bytes().to_vec();
        frame.extend_from_slice(payload);

        {
            let _ipc = crate::ipc::DaemonIpc::start(&data, ui_tx, shared_tx).unwrap();
            let mut child = std::process::Command::new("/bin/sh")
                .arg(&wrapper)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&frame).unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "wrapper failed: stderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                output.stderr.is_empty(),
                "unexpected stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.stdout.len() > 4);
            let len = u32::from_ne_bytes(output.stdout[..4].try_into().unwrap()) as usize;
            assert_eq!(output.stdout.len(), 4 + len);
            let reply: Value = serde_json::from_slice(&output.stdout[4..]).unwrap();
            assert_eq!(reply["ok"], true);
            let msg = ui_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            assert_eq!(msg, r#"{"ipc_action":"show"}"#);
        }

        // After daemon exits, wrapper falls back to executable cleanly.
        let mut child = std::process::Command::new("/bin/sh")
            .arg(&wrapper)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&frame).unwrap();
        let fallback_out = child.wait_with_output().unwrap();
        assert_eq!(fallback_out.status.code(), Some(99));
        assert!(String::from_utf8_lossy(&fallback_out.stderr).contains("FALLBACK_INVOKED"));
    }

    #[test]
    fn flatpak_installation_uses_flatpak_run_in_wrapper() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = home.join(".config");
        let data = home.join(".var/app/net.skyarse.DownloadsTriage/data/downloads-triage");
        install_flatpak_in(&home, &config, &data, "net.skyarse.DownloadsTriage").unwrap();
        let wrapper = data.join("browser-bridge");
        let script = fs::read_to_string(&wrapper).unwrap();
        assert!(script.contains("exec flatpak run 'net.skyarse.DownloadsTriage' --record-download"));
        assert!(script.contains("flatpak-spawn --host flatpak run 'net.skyarse.DownloadsTriage'"));
        assert!(install_flatpak_in(&home, &config, &data, "bad id").is_err());
    }
}
