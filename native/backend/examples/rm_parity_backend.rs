//! Headless regression harness: same dispatcher used by the shipped --stdio frontend.
use std::{
    io::{BufRead, Write},
    sync::mpsc,
};
fn main() -> anyhow::Result<()> {
    // A test-only Windows executable can host the same transparent dependency
    // recorder as the POSIX shebang, forwarding stdin/stdout and exit status.
    let shim = std::env::current_exe()?.with_extension("parity.py");
    if shim.is_file() {
        let source = std::fs::read_to_string(&shim)?;
        let python = source
            .lines()
            .next()
            .and_then(|x| x.strip_prefix("#!"))
            .ok_or_else(|| anyhow::anyhow!("missing regression Python path"))?;
        let status = std::process::Command::new(python)
            .arg(&shim)
            .args(std::env::args_os().skip(1))
            .status()?;
        std::process::exit(status.code().unwrap_or(1));
    }
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--review-width") {
        let mut book = windy_backend::builtin::review::Book::load(
            &std::env::current_dir()?,
            std::path::PathBuf::from(&args[2]),
            Some(std::path::PathBuf::from(&args[3])),
            None,
            "zh-CN",
        )?;
        println!("{}", serde_json::to_string(&book.measure(0, &args[4])?)?);
        return Ok(());
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let Ok(value) = serde_json::from_str(&line) else {
                break;
            };
            if tx.send(value).is_err() {
                break;
            }
        }
    });
    windy_backend::run(std::env::current_dir()?, rx, |event, _| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{event}");
        let _ = out.flush();
    })
}
