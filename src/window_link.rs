use cxx_qt::CxxQtType;
use cxx_qt_lib::QString;
use std::{
    io::{BufRead, Write},
    pin::Pin,
    sync::mpsc,
};

#[cxx_qt::bridge]
pub mod ffi {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }
    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(QString, response)]
        type WindowLink = super::WindowLinkRust;
        #[qinvokable]
        fn request(self: &Self, command: &QString);
        #[qinvokable]
        fn poll(self: Pin<&mut Self>);
        #[qsignal]
        fn received(self: Pin<&mut Self>);
    }
}

pub struct WindowLinkRust {
    response: QString,
    messages: mpsc::Receiver<String>,
}

impl Default for WindowLinkRust {
    fn default() -> Self {
        let (sender, messages) = mpsc::sync_channel(8);
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buffer = Vec::new();
            loop {
                buffer.clear();
                match stdin.read_until(b'\n', &mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        while matches!(buffer.last(), Some(b'\n' | b'\r')) {
                            buffer.pop();
                        }
                        let Ok(line) = String::from_utf8(buffer.clone()) else {
                            continue;
                        };
                        if sender.send(line).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = sender.send(r#"{"window_action":"quit"}"#.into());
        });
        Self {
            response: QString::default(),
            messages,
        }
    }
}

impl ffi::WindowLink {
    pub fn request(&self, command: &QString) {
        let _ = writeln!(std::io::stdout().lock(), "{command}");
    }

    pub fn poll(mut self: Pin<&mut Self>) {
        while let Ok(value) = self.rust().messages.try_recv() {
            self.as_mut().set_response(QString::from(value.as_str()));
            self.as_mut().received();
        }
    }
}
