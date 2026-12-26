//! The UI and task engine communicate in process. The only byte stream is
//! the opt-in external JSON-lines interface, which never runs a script host.
use image::RgbaImage;
use serde_json::Value;
use std::{
    env,
    io::{self, BufRead, Write},
    path::PathBuf,
    sync::mpsc::{channel, Sender},
    thread,
};

pub enum Event {
    User(Value),
    Data(Value, Option<RgbaImage>),
    Error(String),
    Exit,
}
#[derive(Clone)]
pub struct Link {
    queue: Sender<Event>,
    writer: Sender<Value>,
}
impl Link {
    pub fn send(&self, msg: Value) {
        let _ = self.writer.send(msg);
    }
    pub fn local(&self, msg: Value) {
        let _ = self.queue.send(Event::User(msg));
    }
}
pub fn argument(name: &str) -> Option<PathBuf> {
    let mut args = env::args_os();
    args.find(|a| a == name)?;
    args.next().map(PathBuf::from)
}
pub fn root() -> io::Result<PathBuf> {
    let exe = env::current_exe()?;
    let dir = exe
        .parent()
        .ok_or_else(|| io::Error::other("程序目录无效"))?;
    if dir.ends_with("build/windy-desktop/release") || dir.ends_with("build/windy-desktop/debug") {
        if let Some(repo) = dir
            .ancestors()
            .nth(3)
            .filter(|p| p.join("native/desktop/Cargo.toml").is_file())
        {
            return Ok(repo.into());
        }
    }
    Ok(dir.into())
}
pub fn spawn(queue: Sender<Event>) -> io::Result<Link> {
    let root = root()?;
    let (writer, requests) = channel();
    // Only the source launcher supplies this control pipe. A standalone GUI
    // never attaches to a console or reads the shell's input.
    if env::args_os().nth(1).is_some_and(|arg| arg == "--launcher") {
        let control = writer.clone();
        thread::Builder::new()
            .name("windy-launcher".into())
            .spawn(move || {
                let mut line = String::new();
                if io::stdin().read_line(&mut line).is_ok() && line.trim() == "close" {
                    let _ = control.send(serde_json::json!({"op":"close"}));
                }
            })?;
    }
    let link = Link {
        queue: queue.clone(),
        writer,
    };
    let events = queue.clone();
    let ui = windy_backend::shell::thread_id();
    thread::Builder::new()
        .name("windy-session".into())
        .spawn(move || {
            windy_backend::shell::attach_desktop(ui);
            let result = windy_backend::run(root, requests, move |msg, pixels| {
                let _ = events.send(Event::Data(msg, pixels));
            });
            match result {
                Ok(()) => {
                    let _ = queue.send(Event::Exit);
                }
                Err(e) => {
                    let _ = queue.send(Event::Error(format!("{e:#}")));
                    let _ = queue.send(Event::Exit);
                }
            }
        })?;
    Ok(link)
}
pub fn stdio() -> Result<(), Box<dyn std::error::Error>> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            let msg = serde_json::from_str(&line).unwrap_or(Value::Null);
            if tx.send(msg).is_err() {
                break;
            }
        }
    });
    windy_backend::run(root()?, rx, |mut msg, image| {
        if let Some(img) = image {
            use base64::{engine::general_purpose::STANDARD, Engine};
            let mut buf = io::Cursor::new(Vec::new());
            if img.write_to(&mut buf, image::ImageFormat::Png).is_ok() {
                msg["png"] = STANDARD.encode(buf.into_inner()).into();
            }
        }
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{msg}");
        let _ = out.flush();
    })?;
    Ok(())
}
