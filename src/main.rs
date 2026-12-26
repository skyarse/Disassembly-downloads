mod autostart;
mod bridge;
mod browser_bridge;
mod core;
mod i18n;
mod ipc;
mod window_link;

use cxx_qt_lib::{QQmlApplicationEngine, QUrl};
fn main() {
    let mut args = std::env::args_os().skip(1);
    if let Some(command) = args.next() {
        if command == "--record-download" {
            if browser_bridge::serve(std::io::stdin().lock(), std::io::stdout().lock()).is_err() {
                std::process::exit(1);
            }
            return;
        }
        if let Some(as_page) = match command.to_str() {
            Some("--open-download-page") => Some(true),
            Some("--open-download-file-url") => Some(false),
            _ => None,
        } {
            let lang = i18n::configured_language();
            let result = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("{}", i18n::text(lang, "err.select_file")))
                .and_then(|path| core::download_origin::open(std::path::Path::new(&path), as_page));
            if let Err(error) = result {
                let message = error.to_string();
                eprintln!("{message}");
                let status = core::host_command("kdialog")
                    .arg("--sorry")
                    .arg(&message)
                    .status();
                if !status.is_ok_and(|status| status.success()) {
                    let title = i18n::text(lang, "app.name");
                    let notify = core::host_command("notify-send")
                        .arg(&title)
                        .arg(&message)
                        .status();
                    if !notify.is_ok_and(|status| status.success()) {
                        let title_arg = core::gvariant_string(&title);
                        let body_arg = core::gvariant_string(&message);
                        let _ = core::host_command("gdbus")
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
                                "'dialog-error'",
                                &title_arg,
                                &body_arg,
                                "[]",
                                "{}",
                                "-1",
                            ])
                            .status();
                    }
                }
                std::process::exit(1);
            }
            return;
        }
    }
    if std::env::var_os("APPIMAGE").is_some() || std::path::Path::new("/.flatpak-info").is_file() {
        std::env::set_var("QT_QUICK_CONTROLS_STYLE", "Basic");
    }
    let version = option_env!("DOWNLOADS_TRIAGE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    let display_name = i18n::text(i18n::configured_language(), "app.name");
    let raw_args = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let queue_window = raw_args.iter().any(|arg| arg == "--queue-window");
    let headless_test = raw_args
        .iter()
        .any(|arg| arg == "--smoke-test" || arg == "--tray-lifecycle-test");
    let background_launch = raw_args.iter().any(|arg| arg == "--background");
    if !queue_window && !headless_test && !background_launch && ipc::try_show_running() {
        return;
    }
    let mut app = bridge::ffi::create_application(raw_args, version, &display_name);
    let mut engine = QQmlApplicationEngine::new();
    let Some(engine) = engine.as_mut() else {
        std::process::exit(1)
    };
    let entry = if queue_window {
        "qrc:/qt/qml/net/skyarse/DownloadsTriage/qml/Main.qml"
    } else {
        "qrc:/qt/qml/net/skyarse/DownloadsTriage/qml/TrayHost.qml"
    };
    engine.load(&QUrl::from(entry));
    if let Some(app) = app.as_mut() {
        app.exec();
    }
}
