use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

const MARKER: &str = "X-Downloads-Triage-Managed=true";

pub fn enabled(directory: &Path) -> bool {
    fs::read_to_string(directory.join("net.skyarse.DownloadsTriage.desktop"))
        .is_ok_and(|text| text.lines().any(|line| line == MARKER))
}

pub(crate) fn executable_argument(path: &Path) -> Result<String> {
    let value = path
        .to_str()
        .context("Путь приложения должен быть в UTF-8")?;
    ensure!(
        !value.contains(['\n', '\r']),
        "Недопустимый путь приложения"
    );
    let mut quoted = String::from("\"");
    for character in value.chars() {
        match character {
            '%' => quoted.push_str("%%"),
            '\\' => quoted.push_str("\\\\\\\\"),
            '"' | '$' | '`' => {
                quoted.push_str("\\\\");
                quoted.push(character);
            }
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

pub fn set(directory: &Path, executable: &Path, enable: bool) -> Result<()> {
    let exec_line = if enable {
        ensure!(
            executable.is_absolute() && executable.is_file(),
            "Не найден исполняемый файл приложения"
        );
        Some(format!(
            "/usr/bin/env -- {} --background",
            executable_argument(executable)?
        ))
    } else {
        None
    };
    write_entry(directory, exec_line.as_deref())
}

pub fn set_flatpak(directory: &Path, app_id: &str, enable: bool) -> Result<()> {
    let exec_line = if enable {
        ensure!(
            crate::browser_bridge::is_valid_flatpak_id(app_id),
            "Недопустимый ID Flatpak"
        );
        Some(format!("flatpak run {app_id} --background"))
    } else {
        None
    };
    write_entry(directory, exec_line.as_deref())
}

fn write_entry(directory: &Path, exec_line: Option<&str>) -> Result<()> {
    let target = directory.join("net.skyarse.DownloadsTriage.desktop");
    if let Ok(metadata) = fs::symlink_metadata(&target) {
        ensure!(
            !metadata.file_type().is_symlink() && metadata.is_file(),
            "Запись автозапуска содержит ссылку или не является файлом"
        );
        ensure!(
            enabled(directory),
            "Существующая запись автозапуска не создана этим приложением"
        );
    }
    let Some(exec_line) = exec_line else {
        if target.exists() {
            fs::remove_file(target)?;
            fs::File::open(directory)?.sync_all()?;
        }
        return Ok(());
    };
    fs::create_dir_all(directory)?;
    let name = crate::i18n::text("en", "app.name");
    let ru_name = crate::i18n::text("ru", "app.name");
    let text = format!("[Desktop Entry]\nType=Application\nName={name}\nName[ru]={ru_name}\nExec={exec_line}\nIcon=net.skyarse.DownloadsTriage\nTerminal=false\n{MARKER}\n");
    if fs::read(&target).is_ok_and(|existing| existing == text.as_bytes()) {
        return Ok(());
    }
    let temporary = directory.join(".downloads-triage.desktop.new");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    let write_result = (|| -> Result<()> {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, &target)?;
        fs::File::open(directory)?.sync_all()?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn writes_owned_entry_and_preserves_unrelated_entries() {
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("Downloads Triage%.AppImage");
        fs::write(&executable, b"fixture").unwrap();
        let directory = temp.path().join("autostart");
        set(&directory, &executable, true).unwrap();
        assert!(enabled(&directory));
        let entry =
            fs::read_to_string(directory.join("net.skyarse.DownloadsTriage.desktop")).unwrap();
        assert!(entry.contains("Downloads Triage%%.AppImage\" --background"));
        set(&directory, &executable, false).unwrap();
        assert!(!enabled(&directory));
        fs::write(
            directory.join("net.skyarse.DownloadsTriage.desktop"),
            b"user entry",
        )
        .unwrap();
        assert!(set(&directory, &executable, true).is_err());
        assert!(set(&directory, &executable, false).is_err());
    }
    #[test]
    fn writes_flatpak_autostart_entry() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("autostart");
        fs::create_dir(&directory).unwrap();
        fs::write(
            directory.join("net.skyarse.DownloadsTriage.desktop"),
            "[Desktop Entry]\nType=Application\nName=Downloads Triage\nExec=flatpak run net.skyarse.DownloadsTriage --background\nX-Downloads-Triage-Managed=true\n",
        )
        .unwrap();
        assert!(enabled(&directory));
        set_flatpak(&directory, "net.skyarse.DownloadsTriage", true).unwrap();
        let entry =
            fs::read_to_string(directory.join("net.skyarse.DownloadsTriage.desktop")).unwrap();
        assert!(entry.contains("Name=SortBox\nName[ru]=SortBox\n"));
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        assert!(entry.contains("Exec=flatpak run net.skyarse.DownloadsTriage --background\n"));
        assert!(set_flatpak(&directory, "bad id", true).is_err());
        set_flatpak(&directory, "net.skyarse.DownloadsTriage", false).unwrap();
        assert!(!enabled(&directory));
    }
    #[test]
    fn escapes_desktop_exec_field_and_rejects_newlines() {
        let escaped = executable_argument(Path::new("/home/u/a \\\"$`%.AppImage")).unwrap();
        assert!(escaped.contains("%%"));
        assert!(escaped.starts_with('"') && escaped.ends_with('"'));
        assert!(executable_argument(Path::new("/tmp/bad\nfile")).is_err());
    }
}
