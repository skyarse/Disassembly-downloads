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
const MAX_RESPONSE_SIZE: usize = 900 * 1024;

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
    },
    ShowDownload {
        #[serde(default)]
        page: String,
        id: i64,
    },
    ForgetDownload {
        id: i64,
    },
    RestoreHidden,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Request {
    Query(Query),
    Download(DownloadMessage),
}

pub fn executable() -> Result<PathBuf> {
    match std::env::var_os("APPIMAGE") {
        Some(path) => Ok(PathBuf::from(path)),
        None => Ok(std::env::current_exe()?),
    }
}

pub fn extension_directory() -> Result<PathBuf> {
    Ok(data_directory()?.join("browser-extensions"))
}

fn data_directory() -> Result<PathBuf> {
    Ok(dirs::data_local_dir()
        .context("Не найдена папка данных")?
        .join("downloads-triage"))
}

fn registrations(home: &Path, config: &Path, wrapper: &Path) -> [(PathBuf, Value); 3] {
    let manifest = |permission: Value| {
        let mut document = json!({
            "name": HOST,
            "description": "Downloads Triage",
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
    let chromium =
        manifest(json!({"allowed_origins": [format!("chrome-extension://{CHROMIUM_ID}/")]}));
    [
        (
            home.join(".mozilla/native-messaging-hosts")
                .join(&native_name),
            manifest(json!({"allowed_extensions": [FIREFOX_ID]})),
        ),
        (
            config
                .join("chromium/NativeMessagingHosts")
                .join(&native_name),
            chromium.clone(),
        ),
        (
            config
                .join("google-chrome/NativeMessagingHosts")
                .join(&native_name),
            chromium,
        ),
    ]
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
    let config = dirs::config_dir().context("Не найдена папка настроек")?;
    install_in(&home, &config, &data_directory()?, executable)
}

pub fn uninstall() -> Result<()> {
    let home = dirs::home_dir().context("Не найдена домашняя папка")?;
    let config = dirs::config_dir().context("Не найдена папка настроек")?;
    uninstall_in(&home, &config, &data_directory()?)
}

fn uninstall_in(home: &Path, config: &Path, data: &Path) -> Result<()> {
    let wrapper = data.join("browser-bridge");
    for (path, _) in registrations(home, config, &wrapper) {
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
    let wrapper = data.join("browser-bridge");
    let data_home = data.parent().unwrap_or(home);
    let quoted_data_home = shell_quote(data_home)?;
    let quoted_config_home = shell_quote(config)?;
    let quote = shell_quote(executable)?;
    let script = format!(
        "#!/bin/sh\n\
         {WRAPPER_MARKER}\n\
         if [ -f /.flatpak-info ]; then\n\
           export XDG_DATA_HOME='{quoted_data_home}'\n\
           export XDG_CONFIG_HOME='{quoted_config_home}'\n\
           export APPIMAGE_EXTRACT_AND_RUN=1\n\
         elif ! command -v fusermount3 >/dev/null 2>&1 && ! command -v fusermount >/dev/null 2>&1; then\n\
           export APPIMAGE_EXTRACT_AND_RUN=1\n\
         fi\n\
         exec '{quote}' --record-download\n"
    );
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
        Request::Query(Query::ListDownloads { page, candidates }) => {
            let mut result = serde_json::to_value(reverse_download::list(&page, &candidates)?)?;
            result["ok"] = json!(true);
            Ok(result)
        }
        Request::Query(Query::ShowDownload { page, id }) => {
            Ok(json!({"ok": true, "available": reverse_download::show(&page, id)?}))
        }
        Request::Query(Query::ForgetDownload { id }) => {
            reverse_download::forget(id)?;
            Ok(json!({"ok": true}))
        }
        Request::Query(Query::RestoreHidden) => {
            reverse_download::restore_hidden()?;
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
        let [(firefox, _), (chromium, _), _] = registrations(&home, &config, &wrapper);
        let text = fs::read_to_string(&firefox).unwrap();
        assert!(text.contains(FIREFOX_ID));
        assert!(fs::read_to_string(&chromium).unwrap().contains(CHROMIUM_ID));
        assert!(data
            .join("browser-extensions/firefox/manifest.json")
            .is_file());
        assert!(data
            .join("browser-extensions/chromium/popup.html")
            .is_file());
        assert!(data
            .join("browser-extensions/firefox/_locales/en/messages.json")
            .is_file());
        assert!(data
            .join("browser-extensions/chromium/_locales/ru/messages.json")
            .is_file());
        fs::write(&firefox, "{}").unwrap();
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
        install_in(&home, &config, &old_data, &app).unwrap();
        install_in(&home, &config, &new_data, &app).unwrap();
        let wrapper = new_data.join("browser-bridge");
        let [(firefox, _), (chromium, _), (chrome, _)] = registrations(&home, &config, &wrapper);
        assert!(fs::read_to_string(&firefox)
            .unwrap()
            .contains(&wrapper.to_string_lossy().into_owned()));
        uninstall_in(&home, &config, &new_data).unwrap();
        assert!(!firefox.exists());
        assert!(!chromium.exists());
        assert!(!chrome.exists());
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
}
