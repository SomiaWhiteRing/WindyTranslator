//! One child per window session. stdout is reserved for UTF-8 JSON lines.
use base64::{engine::general_purpose::STANDARD, Engine};
use image::RgbaImage;
use serde_json::Value;
use std::{
    env,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{channel, Sender},
    thread,
};

pub enum Event {
    User(Value),
    Data(Value, Option<RgbaImage>),
    Exit,
    Error(String),
}

#[derive(Clone)]
pub struct Link {
    queue: Sender<Event>,
    writer: Sender<Value>,
}

impl Link {
    pub fn send(&self, message: Value) {
        let _ = self.writer.send(message);
    }

    pub fn local(&self, message: Value) {
        let _ = self.queue.send(Event::User(message));
    }
}

fn worker(root: &Path, python: Option<PathBuf>) -> Command {
    let backend = root.join("_internal/WindyBackend.exe");
    if backend.is_file() {
        return Command::new(backend);
    }
    let venv = root.join(if cfg!(windows) {
        "venv_rpg/Scripts/python.exe"
    } else {
        "venv_rpg/bin/python"
    });
    let python = python.unwrap_or_else(|| {
        if venv.is_file() {
            venv
        } else {
            PathBuf::from("python")
        }
    });
    let mut cmd = Command::new(python);
    cmd.args(["-B", "-u"]).arg(root.join("main.py"));
    cmd
}

pub fn argument(name: &str) -> Option<PathBuf> {
    let mut args = env::args_os();
    args.find(|a| a == name)?;
    args.next().map(PathBuf::from)
}

pub fn root() -> io::Result<PathBuf> {
    let binary = env::current_exe()?;
    for dir in binary.ancestors().skip(1) {
        if dir.join("_internal/WindyBackend.exe").is_file()
            || (dir.join("main.py").is_file() && dir.join("core").is_dir())
        {
            return Ok(dir.to_owned());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "找不到 WindyTranslator 后端",
    ))
}

// Preserve the external tool entry point. Everything after --run-tool
// belongs to the tool, including flags that also exist in the desktop CLI.
pub fn run_tool() -> io::Result<i32> {
    let mut cmd = worker(&root()?, None);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Ok(cmd
        .args(env::args_os().skip(1))
        .status()?
        .code()
        .unwrap_or(1))
}

pub fn spawn(queue: Sender<Event>) -> io::Result<(Link, Child)> {
    let dir = root()?;
    let mut cmd = worker(&dir, argument("--python"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW; the task host still owns dialogs.
    }
    let mut child = cmd
        .arg("--desktop-backend")
        .current_dir(dir)
        .env("PYTHONUTF8", "1")
        .env("WINDY_DESKTOP_PID", std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let (writer, requests) = channel::<Value>();
    thread::spawn(move || {
        for request in requests {
            if writeln!(stdin, "{request}").is_err() {
                break;
            }
        }
    });
    let link = Link {
        queue: queue.clone(),
        writer,
    };
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let mut data: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(e) => {
                    let _ = queue.send(Event::Error(e.to_string()));
                    continue;
                }
            };
            let pixels = data.get_mut("png").and_then(|v| {
                v.take()
                    .as_str()
                    .and_then(|s| STANDARD.decode(s).ok())
                    .and_then(|b| image::load_from_memory(&b).ok())
                    .map(|i| i.to_rgba8())
            });
            if queue.send(Event::Data(data, pixels)).is_err() {
                return;
            }
        }
    });
    Ok((link, child))
}
