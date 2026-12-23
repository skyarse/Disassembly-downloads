use cxx_qt::CxxQtType;
use cxx_qt_lib::QString;
use std::{
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[cxx_qt::bridge]
pub mod ffi {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
        include!("application.h");
        include!("window_process.h");
        fn show_window_process(tray: bool);
        fn window_running() -> bool;
        fn next_window_command() -> QString;
        fn send_window_message(message: &QString);
        type QGuiApplication = cxx_qt_lib::QGuiApplication;
        fn create_application(
            arguments: Vec<String>,
            version: &str,
            display_name: &str,
        ) -> UniquePtr<QGuiApplication>;
    }
    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(QString, response)]
        type Backend = super::BackendRust;
        #[qinvokable]
        fn request(self: Pin<&mut Self>, command: &QString);
        #[qinvokable]
        fn poll(self: Pin<&mut Self>);
        #[qinvokable]
        fn watching(self: Pin<&mut Self>, open: bool);
        #[qinvokable]
        #[cxx_name = "showWindow"]
        fn show_window(self: Pin<&mut Self>, tray: bool);
        #[qinvokable]
        #[cxx_name = "windowRunning"]
        fn has_window(self: &Self) -> bool;
        #[qinvokable]
        #[cxx_name = "sendWindow"]
        fn send_window(self: &Self, message: &QString);
        #[qinvokable]
        #[cxx_name = "readWindow"]
        fn read_window(self: &Self) -> QString;
        #[qsignal]
        fn finished(self: Pin<&mut Self>);
    }
}

pub struct BackendRust {
    response: QString,
    sender: Arc<Mutex<Option<mpsc::SyncSender<String>>>>,
    receiver: mpsc::Receiver<String>,
    pause_guard: Arc<AtomicBool>,
    window_open: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Drop for BackendRust {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.sender.lock() {
            guard.take();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Default for BackendRust {
    fn default() -> Self {
        let (sender, commands) = mpsc::sync_channel::<String>(8);
        let shared_sender = Arc::new(Mutex::new(Some(sender)));
        let (results, receiver) = mpsc::channel();
        let pause_guard = Arc::new(AtomicBool::new(false));
        let window_open = Arc::new(AtomicBool::new(false));
        let worker_window = window_open.clone();
        let worker_guard = pause_guard.clone();
        let ipc_commands = shared_sender.clone();
        let ipc_results = results.clone();
        let worker = std::thread::spawn(move || {
            let mut engine = crate::core::Engine::open_default();
            let _ipc = match &mut engine {
                Ok(engine) => {
                    engine.set_pause_guard(worker_guard);
                    crate::ipc::DaemonIpc::start(
                        engine.state_directory(),
                        ipc_results,
                        ipc_commands,
                    )
                    .ok()
                }
                Err(_) => None,
            };
            let interval = Duration::from_secs(15);
            let mut next_tick = Instant::now() + interval;
            loop {
                let command = match commands
                    .recv_timeout(next_tick.saturating_duration_since(Instant::now()))
                {
                    Ok(command) => command,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        next_tick = Instant::now() + interval;
                        if engine.is_err() {
                            continue;
                        }
                        if worker_window.load(Ordering::Acquire) {
                            r#"{"op":"tick"}"#.to_string()
                        } else {
                            r#"{"op":"tray_tick"}"#.to_string()
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let operation =
                    serde_json::from_str::<serde_json::Value>(&command).unwrap_or_default();
                let response = match &mut engine {
                    Ok(engine) => engine.command(&command),
                    Err(error) => {
                        let lang = crate::i18n::configured_language();
                        serde_json::json!({
                            "language": lang,
                            "strings": crate::i18n::catalog(lang),
                            "error": format!("{error:#}"),
                            "request_id": operation["request_id"],
                            "operation": operation["op"],
                        })
                        .to_string()
                    }
                };
                if results.send(response).is_err() {
                    break;
                }
                if matches!(
                    operation["op"].as_str(),
                    Some(
                        "tick"
                            | "tray_tick"
                            | "scan"
                            | "init"
                            | "apply_move"
                            | "undo"
                            | "undo_batch"
                            | "trash"
                            | "save"
                            | "import"
                            | "set_autostart"
                    )
                ) {
                    next_tick = Instant::now() + interval;
                }
            }
        });
        Self {
            response: QString::default(),
            sender: shared_sender,
            receiver,
            pause_guard,
            window_open,
            worker: Some(worker),
        }
    }
}
impl ffi::Backend {
    pub fn show_window(self: Pin<&mut Self>, tray: bool) {
        ffi::show_window_process(tray);
    }

    pub fn has_window(&self) -> bool {
        ffi::window_running()
    }

    pub fn send_window(&self, message: &QString) {
        ffi::send_window_message(message);
    }

    pub fn read_window(&self) -> QString {
        ffi::next_window_command()
    }

    pub fn watching(self: Pin<&mut Self>, open: bool) {
        self.rust().window_open.store(open, Ordering::Release);
    }

    pub fn request(mut self: Pin<&mut Self>, command: &QString) {
        let request =
            serde_json::from_str::<serde_json::Value>(&command.to_string()).unwrap_or_default();
        let pause_requested = request["op"] == "set_mode" && request["mode"] != "automatic";
        let previous_guard = if pause_requested {
            Some(self.rust().pause_guard.swap(true, Ordering::AcqRel))
        } else {
            None
        };
        let sent = self
            .rust()
            .sender
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .map(|sender| sender.try_send(command.to_string()).is_ok())
            })
            .unwrap_or(false);
        if !sent {
            if let Some(previous) = previous_guard {
                self.rust().pause_guard.store(previous, Ordering::Release);
            }
            let busy = crate::i18n::text(crate::i18n::configured_language(), "err.busy");
            let reply = serde_json::json!({"error": busy, "request_id":request["request_id"], "operation":request["op"]}).to_string();
            self.as_mut().set_response(QString::from(reply.as_str()));
            self.as_mut().finished();
        }
    }
    pub fn poll(mut self: Pin<&mut Self>) {
        loop {
            let Ok(value) = self.rust().receiver.try_recv() else {
                break;
            };
            self.as_mut().set_response(QString::from(value.as_str()));
            self.as_mut().finished();
            self.as_mut().set_response(QString::default());
        }
    }
}
