//! The current native picture-text entry points. Old single-band scanning and
//! old-layout reconstruction are intentionally not callable by production.
use super::*;
pub fn blocks(layout: &Value) -> Value {
    crate::picture_migration::pipeline::blocks(layout)
}
pub fn prepare(
    p: &Paths,
    modules: &Path,
    folder: &Path,
    frames: &Path,
    code: &str,
    out: &Events,
) -> Result<Value> {
    crate::picture_migration::pipeline::prepare(p, modules, folder, frames, code, out)
}

/// Built solely as an explicitly launched test executable for an authorized
/// comparison of immutable source images. Never registered as a product RPC
/// or a release-package executable. The CI job only compiles it, without
/// reading any private source or publishing any scan results.
#[cfg(test)]
#[test]
#[ignore = "explicit scan-only isolated source comparison"]
fn actual_isolated_picture_scan() -> Result<()> {
    let path = |k: &str| -> Result<PathBuf> {
        Ok(PathBuf::from(
            std::env::var_os(k).context(format!("missing {k}"))?,
        ))
    };
    let game = path("WINDY_SCAN_GAME")?.canonicalize()?;
    let modules = path("WINDY_SCAN_MODULES")?.canonicalize()?;
    let frames = path("WINDY_SCAN_FRAMES")?.canonicalize()?;
    let wanted = path("WINDY_SCAN_OUTPUT")?;
    ensure!(!wanted.exists(), "fresh isolated output required");
    let parent = wanted
        .parent()
        .context("output has no parent")?
        .canonicalize()?;
    let dest = parent.join(wanted.file_name().context("output has no name")?);
    ensure!(
        !dest.starts_with(&game) && !dest.starts_with(&modules) && !frames.starts_with(&dest),
        "output overlaps inputs"
    );
    ensure!(
        !game.join("StringScripts").exists() && !game.join("StringScripts_Origin").exists(),
        "fresh source required"
    );
    let code = std::env::var("WINDY_SCAN_CODE")?;
    ensure!(
        matches!(code.as_str(), "932" | "936" | "65001"),
        "explicit source encoding required"
    );
    let workers: usize = std::env::var("WINDY_SCAN_WORKERS")?.parse()?;
    ensure!((1..=4).contains(&workers), "isolated worker budget");
    rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build_global()?;
    std::fs::create_dir(&dest)?;
    if let Some(manifest) = std::env::var_os("WINDY_SCAN_TRACE_NAMES") {
        let manifest = PathBuf::from(manifest).canonicalize()?;
        ensure!(
            !manifest.starts_with(&game) && !manifest.starts_with(&modules),
            "trace manifest is not an isolated test input"
        );
        crate::picture_migration::pipeline::start_isolated_trace(&manifest, &dest.join("trace"))?;
    }

    let mut p = Paths::new(&dest, &game)?;
    p.pictures = dest.join("c");
    let (queue, _rx) = std::sync::mpsc::channel();
    let out = Events {
        queue,
        send: Box::new(|v, _| println!("{v}")),
        epoch: 0,
        stop: Arc::new(AtomicBool::new(false)),
        logfile: None,
    };
    let now = std::time::Instant::now();
    let records = prepare(&p, &modules, &dest.join("p"), &frames, &code, &out)?;
    let elapsed = now.elapsed().as_secs_f64();
    save(&dest.join("inventory.json"), &records)?;
    save(
        &dest.join("receipt.json"),
        &json!({
            "revision":option_env!("GITHUB_SHA"),"workers":rayon::current_num_threads(),
            "source_encoding":code,"prepare_seconds":elapsed,
            "inventory_files":records.as_object().map(|v|v.len()).unwrap_or(0)
        }),
    )?;
    Ok(())
}
