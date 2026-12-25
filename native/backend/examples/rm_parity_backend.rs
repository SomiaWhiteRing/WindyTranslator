//! Headless regression harness: same dispatcher used by the shipped --stdio frontend.
use std::{
    io::{BufRead, Write},
    sync::mpsc,
};
// Launch-only probe: receipt is written by the actual process Windy spawned,
// not by a second Python process or by the test controller. Each generation
// has its own nonce and no receipt is overwritten.
fn launch_receipt(exe: &std::path::Path, config: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    let configuration: Value = serde_json::from_slice(&std::fs::read(config)?)?;
    let request = std::path::PathBuf::from(
        configuration["request"]
            .as_str()
            .context("missing launch request")?,
    );
    let req: Value = serde_json::from_slice(&std::fs::read(&request)?)?;
    let nonce = req["nonce"].as_str().context("missing launch nonce")?;
    ensure!(
        !nonce.is_empty() && nonce.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid launch nonce"
    );
    let cwd = std::env::current_dir()?;
    let pid = std::process::id();
    let root = request
        .parent()
        .context("missing launch receipt directory")?;
    let role = configuration["role"]
        .as_str()
        .context("missing recorder role")?;
    let mut evidence = json!({"nonce":nonce,"pid":pid,"role":role,"exe":exe,"cwd":cwd,"argv":[]});
    let publish = |phase: &str, value: &Value| -> anyhow::Result<()> {
        let final_path = root.join(format!("{nonce}.{pid}.{phase}.json"));
        let mut out = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(out.as_file_mut(), value)?;
        out.as_file_mut().sync_all()?;
        out.persist_noclobber(&final_path)?;
        Ok(())
    };
    evidence["phase"] = "started".into();
    publish("started", &evidence)?;
    // This is the current child's actual view of the replaced game's LCF;
    // the test controller's expected hash is never copied to the receipt.
    evidence["ldb_sha256"] = format!(
        "{:x}",
        Sha256::digest(std::fs::read(cwd.join("RPG_RT.ldb"))?)
    )
    .into();
    evidence["phase"] = "complete".into();
    publish("complete", &evidence)?;
    Ok(())
}
fn main() -> anyhow::Result<()> {
    // A test-only Windows executable can host the same transparent dependency
    // recorder as the POSIX shebang, forwarding stdin/stdout and exit status.
    let exe = std::env::current_exe()?;
    let launch = exe.with_extension("launch.json");
    if std::env::args_os().len() == 1 && launch.is_file() {
        return launch_receipt(&exe, &launch);
    }
    let shim = exe.with_extension("parity.py");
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
