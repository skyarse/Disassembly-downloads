use anyhow::{ensure, Result};
use serde_json::json;
use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::JoinHandle,
    time::Duration,
};

const MAX_FRAME_SIZE: usize = 256 * 1024;
const MAX_RESPONSE_SIZE: usize = 900 * 1024;
const MAX_CONCURRENT_IPC: usize = 16;

struct ActiveGuard(Arc<AtomicUsize>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn handle_connection(
    mut stream: UnixStream,
    ui_results: &mpsc::Sender<String>,
    engine_commands: &Arc<Mutex<Option<mpsc::SyncSender<String>>>>,
) {
    if !verify_peer_uid(&stream) {
        return;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
    let Ok(payload) = read_frame(&mut stream) else {
        return;
    };
    let (reply, recorded, open_app) = crate::browser_bridge::handle_frame(&payload);
    if open_app {
        let _ = ui_results.send(r#"{"ipc_action":"show"}"#.to_string());
    }
    if recorded {
        if let Ok(guard) = engine_commands.lock() {
            if let Some(sender) = guard.as_ref() {
                let _ = sender.try_send(r#"{"op":"scan"}"#.to_string());
            }
        }
    }
    if let Ok(encoded) = serde_json::to_vec(&reply) {
        let _ = write_frame(&mut stream, &encoded);
    }
}

fn reject_busy(mut stream: UnixStream) {
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
    let reply = json!({
        "ok": false,
        "message": "Sortbox is busy, please try again",
    });
    if let Ok(encoded) = serde_json::to_vec(&reply) {
        let _ = write_frame(&mut stream, &encoded);
    }
}

pub(crate) fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut current = path;
    loop {
        if let Ok(canonical) = current.canonicalize() {
            return tail
                .into_iter()
                .rev()
                .fold(canonical, |acc, part| acc.join(part));
        }
        let Some(name) = current.file_name() else {
            return path.to_path_buf();
        };
        tail.push(name.to_os_string());
        let Some(parent) = current.parent() else {
            return path.to_path_buf();
        };
        current = parent;
    }
}

pub fn default_socket_path() -> Option<PathBuf> {
    let data = dirs::data_local_dir()?.join("downloads-triage");
    Some(socket_path_in(&data))
}

pub fn socket_path_in(state_dir: &Path) -> PathBuf {
    let base_dir = if crate::browser_bridge::is_flatpak_sandbox_path(state_dir) {
        crate::browser_bridge::host_data_local_dir()
            .map(|dir| dir.join("downloads-triage"))
            .unwrap_or_else(|| state_dir.to_path_buf())
    } else {
        state_dir.to_path_buf()
    };
    let primary = canonicalize_existing_prefix(&base_dir).join("daemon.sock");
    if primary.as_os_str().len() < 100 {
        return primary;
    }
    if let Some(runtime) = dirs::runtime_dir() {
        if let Some(app_id) = crate::browser_bridge::flatpak_app_id() {
            let candidate = runtime.join("app").join(app_id).join("daemon.sock");
            if candidate.as_os_str().len() < 100 {
                return candidate;
            }
        }
        let candidate = runtime.join("downloads-triage.sock");
        if candidate.as_os_str().len() < 100 {
            return candidate;
        }
    }
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/downloads-triage-{uid}.sock"))
}

fn verify_peer_uid(stream: &UnixStream) -> bool {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let res = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    res == 0 && cred.uid == unsafe { libc::geteuid() }
}

fn read_frame(stream: &mut UnixStream) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_ne_bytes(len_buf) as usize;
    ensure!(len > 0 && len <= MAX_FRAME_SIZE, "Invalid IPC frame length");
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload)?;
    Ok(payload)
}

fn write_frame(stream: &mut UnixStream, payload: &[u8]) -> Result<()> {
    let mut bytes = payload.to_vec();
    if bytes.len() > MAX_RESPONSE_SIZE {
        bytes = serde_json::to_vec(&json!({
            "ok": false,
            "message": "Response exceeded native messaging size limit",
        }))?;
    }
    stream.write_all(&(bytes.len() as u32).to_ne_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}

pub fn try_show_running() -> bool {
    let Some(path) = default_socket_path() else {
        return false;
    };
    try_show_at(&path)
}

fn try_show_at(path: &Path) -> bool {
    let Ok(mut stream) = UnixStream::connect(path) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let payload = br#"{"action":"open_app"}"#;
    if write_frame(&mut stream, payload).is_err() {
        return false;
    }
    let Ok(reply) = read_frame(&mut stream) else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(&reply)
        .is_ok_and(|value| value.get("ok") == Some(&json!(true)))
}

pub struct DaemonIpc {
    path: PathBuf,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for DaemonIpc {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = UnixStream::connect(&self.path);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}

impl DaemonIpc {
    pub fn start(
        state_dir: &Path,
        ui_results: mpsc::Sender<String>,
        engine_commands: Arc<Mutex<Option<mpsc::SyncSender<String>>>>,
    ) -> Result<Self> {
        let path = socket_path_in(state_dir);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let active = Arc::new(AtomicUsize::new(0));
        let thread = std::thread::spawn(move || {
            for incoming in listener.incoming() {
                if flag.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = incoming else {
                    continue;
                };
                if active.fetch_add(1, Ordering::AcqRel) < MAX_CONCURRENT_IPC {
                    let active_guard = ActiveGuard(active.clone());
                    let ui = ui_results.clone();
                    let cmds = engine_commands.clone();
                    let _ = std::thread::Builder::new()
                        .name("ipc-conn".into())
                        .spawn(move || {
                            let _guard = active_guard;
                            handle_connection(stream, &ui, &cmds);
                        });
                } else {
                    active.fetch_sub(1, Ordering::AcqRel);
                    reject_busy(stream);
                }
            }
        });
        Ok(Self {
            path,
            shutdown,
            thread: Some(thread),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_ipc_handles_open_app_and_cleans_up_socket() {
        let temp = tempfile::tempdir().unwrap();
        let (ui_tx, ui_rx) = mpsc::channel();
        let (cmd_tx, _cmd_rx) = mpsc::sync_channel(4);
        let shared_tx = Arc::new(Mutex::new(Some(cmd_tx)));
        let sock_path = socket_path_in(temp.path());
        {
            let _ipc = DaemonIpc::start(temp.path(), ui_tx, shared_tx).unwrap();
            assert!(sock_path.exists());
            assert!(try_show_at(&sock_path));
            let msg = ui_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(msg, r#"{"ipc_action":"show"}"#);
        }
        assert!(!sock_path.exists());
    }
}
