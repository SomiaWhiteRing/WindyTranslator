//! Original query_glyphs protocol for the legacy renderer. The five source
//! bitmap recognition faces are unrelated to the actual target Kai font.
//! Preserve all six original glyph members, especially bearings and padded
//! dimensions: equal visible point sets do not imply equal source style phase.
use anyhow::{ensure, Context, Result};
use indexmap::IndexMap;
use std::{collections::BTreeSet, io::Write, path::Path, process::Stdio};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Glyph {
    pub advance: i32,
    pub dx: i32,
    pub dy: i32,
    pub width: usize,
    pub height: usize,
    /// Original ASCII bit rows from Kai; even an all-zero row is retained.
    pub bits: Vec<u8>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum GlyphKey {
    Default(char),
    Sized(usize, char),
}
impl GlyphKey {
    pub fn size_char(self) -> (usize, char) {
        match self {
            Self::Default(c) => (12, c),
            Self::Sized(s, c) => (s, c),
        }
    }
}

pub(crate) type GlyphTable = IndexMap<GlyphKey, Glyph>;

// core/utils/message_widths.py:109. Parse the original full tuple before
// applying its exact missing-glyph sentinel and whitespace decision.
pub(crate) fn parse_glyphs(
    response: &str,
    encoding: &str,
    size: usize,
) -> Result<IndexMap<char, Glyph>> {
    let mut lines = response.lines();
    let header = lines.next().context("Empty EasyRPG Kai glyph table")?;
    let expected = |slot| {
        if size == 12 {
            format!("KAI-GLYPHS-1 {encoding} {slot}")
        } else {
            format!("KAI-GLYPHS-2 {encoding} {slot} {size}")
        }
    };
    ensure!(
        header == expected(0) || header == expected(1),
        "Invalid EasyRPG Kai glyph table"
    );
    let mut result = IndexMap::new();
    for row in lines {
        let values: Vec<_> = row.split(' ').collect();
        ensure!(values.len() == 7, "Invalid EasyRPG Kai glyph row");
        let ch = char::from_u32(values[0].parse()?).context("Invalid EasyRPG Kai character")?;
        let width: usize = values[4].parse()?;
        let height: usize = values[5].parse()?;
        ensure!(
            width.checked_mul(height) == Some(values[6].len()),
            "Incomplete EasyRPG Kai glyph"
        );
        let bits = values[6].as_bytes().to_vec();
        ensure!(
            bits.iter().all(|&b| matches!(b, b'0' | b'1')),
            "Non-monochrome EasyRPG Kai glyph"
        );
        result.insert(
            ch,
            Glyph {
                advance: values[1].parse()?,
                dx: values[2].parse()?,
                dy: values[3].parse()?,
                width,
                height,
                bits,
            },
        );
    }
    let missing = result
        .shift_remove(&'\u{10ffff}')
        .context("Missing EasyRPG Kai sentinel")?;
    result.retain(|&ch, g| {
        *g != missing
            && (!g.bits.is_empty() || ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch))
    });
    Ok(result)
}
// Python's original pathlib.resolve() supplied a normal absolute DOS/UNC
// project argument. Windows Rust canonicalize() instead uses the Win32
// verbatim namespace (the actual Windows Kai test failed with that argv).
// Change only the subprocess presentation, not the canonical source identity.
#[cfg(any(windows, test))]
fn windows_project_units(path: &[u16]) -> Option<Vec<u16>> {
    let slash = u16::from(b'\\');
    let drive = |s: &[u16]| {
        s.len() >= 3
            && matches!(s[0], 65..=90 | 97..=122)
            && s[1] == u16::from(b':')
            && s[2] == slash
    };
    let verbatim = [slash, slash, u16::from(b'?'), slash];
    let device = [slash, slash, u16::from(b'.'), slash];
    if let Some(tail) = path.strip_prefix(&verbatim) {
        if drive(tail) {
            return Some(tail.to_vec());
        }
        if tail.len() > 4
            && matches!(tail[0], 85 | 117)
            && matches!(tail[1], 78 | 110)
            && matches!(tail[2], 67 | 99)
            && tail[3] == slash
        {
            let mut unc = vec![slash, slash];
            unc.extend_from_slice(&tail[4..]);
            return Some(unc);
        }
        return None; // A device/volume name is not an ordinary DOS/UNC path.
    }
    if drive(path) || (path.starts_with(&[slash, slash]) && !path.starts_with(&device)) {
        Some(path.to_vec())
    } else {
        None
    }
}

fn kai_project_path(game: &Path) -> Result<std::path::PathBuf> {
    let canonical = game.canonicalize().context("Resolve actual Kai project")?;
    #[cfg(windows)]
    {
        use std::{
            ffi::OsString,
            os::windows::ffi::{OsStrExt, OsStringExt},
            path::PathBuf,
        };
        let units = canonical.as_os_str().encode_wide().collect::<Vec<_>>();
        let ordinary = windows_project_units(&units)
            .context("Actual Kai project has no ordinary DOS/UNC path")?;
        let argument = PathBuf::from(OsString::from_wide(&ordinary));
        ensure!(
            argument.is_absolute() && argument.canonicalize()? == canonical,
            "Ordinary Kai project path does not resolve to the original source"
        );
        return Ok(argument);
    }
    #[cfg(not(windows))]
    Ok(canonical)
}

// This is an actionable local query failure, not a raw process-log dump.
// Retain the exit status and a bounded diagnostic, without the project or
// executable path in the returned message.
fn kai_stderr_summary(stderr: &[u8], project: &Path, player: &Path) -> String {
    let mut diagnostic = String::from_utf8_lossy(stderr).into_owned();
    for (path, label) in [(project, "<project>"), (player, "<player>")] {
        let text = path.to_string_lossy();
        if !text.is_empty() {
            diagnostic = diagnostic.replace(text.as_ref(), label);
            diagnostic = diagnostic.replace(&text.replace('\\', "/"), label);
        }
    }
    let summary = diagnostic
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(512)
        .collect::<String>();
    if summary.is_empty() {
        "no stderr".to_owned()
    } else {
        summary
    }
}

// Original query_glyphs' one-shot execution path. It is also its fallback for
// unsupported editor streams. Every request includes the actual missing glyph.
pub(crate) fn query_glyphs(
    player: &Path,
    game: &Path,
    encoding: &str,
    font_language: Option<&str>,
    size: usize,
    chars: &BTreeSet<char>,
) -> Result<IndexMap<char, Glyph>> {
    let codes = chars
        .iter()
        .map(|&c| c as u32)
        .chain([0x10ffff])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let project = kai_project_path(game)?;
    let mut cmd = crate::engine::command(player);
    cmd.args(["--measure-widths", encoding, "--project-path"])
        .arg(&project)
        .args(["--glyph-masks", "default"]);
    if size != 12 {
        cmd.arg("--glyph-size").arg(size.to_string());
    }
    if let Some(lang) = font_language.filter(|v| !v.is_empty()) {
        cmd.args(["--font-language", lang]);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Start actual EasyRPG Kai glyph protocol")?;
    {
        let mut stdin = child.stdin.take().context("Missing Kai input")?;
        stdin.write_all(codes.as_bytes())?;
    }
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "Actual EasyRPG Kai glyph query failed ({}): {}",
        output.status,
        kai_stderr_summary(&output.stderr, &project, player)
    );
    let raw = std::str::from_utf8(&output.stdout)?;
    #[cfg(test)]
    ACTUAL_KAI_RAW.with(|previous| *previous.borrow_mut() = Some(raw.to_owned()));
    parse_glyphs(raw, encoding, size)
}
#[cfg(test)]
thread_local! {
    static ACTUAL_KAI_RAW: std::cell::RefCell<Option<String>> = const {std::cell::RefCell::new(None)};
}
// render.py:105. Group by the original requested size; a 12px bare key
// remains 12 in this internal typed map, not a new glyph convention.
pub(crate) fn query_picture_glyphs(
    player: &Path,
    game: &Path,
    encoding: &str,
    font_language: Option<&str>,
    keys: impl IntoIterator<Item = GlyphKey>,
) -> Result<GlyphTable> {
    let mut sizes = IndexMap::<usize, BTreeSet<char>>::new();
    for key in keys {
        let (size, ch) = key.size_char();
        sizes.entry(size).or_default().insert(ch);
    }
    let mut glyphs = GlyphTable::new();
    for (size, chars) in sizes {
        for (c, mask) in query_glyphs(player, game, encoding, font_language, size, &chars)? {
            glyphs.insert(
                if size == 12 {
                    GlyphKey::Default(c)
                } else {
                    GlyphKey::Sized(size, c)
                },
                mask,
            );
        }
    }
    Ok(glyphs)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_kai_path_namespace_and_diagnostic() -> Result<()> {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        for (canonical, old) in [
            (
                r"\\?\D:\a\_temp\新字形 fixture",
                r"D:\a\_temp\新字形 fixture",
            ),
            (
                r"\\?\UNC\server\share\新字形 fixture",
                r"\\server\share\新字形 fixture",
            ),
            (r"\\?\unc\server\share\a", r"\\server\share\a"),
            (r"C:\literal\game", r"C:\literal\game"),
        ] {
            assert_eq!(windows_project_units(&wide(canonical)), Some(wide(old)));
        }
        for invalid in [
            r"\\?\Volume{abc}\game",
            r"\\.\PhysicalDrive0",
            r"drive\game",
        ] {
            assert_eq!(windows_project_units(&wide(invalid)), None);
        }
        // The Windows conversion retains exact OS UTF-16, not a lossy
        // replacement string. Other platforms still use their actual realpath.
        let mut unusual = wide(r"\\?\C:\");
        unusual.push(0xd800);
        assert_eq!(windows_project_units(&unusual), Some(unusual[4..].to_vec()));
        let temp = tempfile::tempdir()?;
        let game = temp.path().join("新字形 fixture");
        std::fs::create_dir(&game)?;
        let argument = kai_project_path(&game)?;
        assert!(argument.is_absolute());
        assert_eq!(argument.canonicalize()?, game.canonicalize()?);
        let player = temp.path().join("Player.exe");
        let err = format!(
            "Cannot load {} near {}",
            argument.display(),
            player.display()
        );
        assert_eq!(
            kai_stderr_summary(err.as_bytes(), &argument, &player),
            "Cannot load <project> near <player>"
        );
        assert_eq!(kai_stderr_summary(b"", &argument, &player), "no stderr");
        assert_eq!(
            kai_stderr_summary(b"a".repeat(1024).as_slice(), &argument, &player)
                .chars()
                .count(),
            512
        );
        Ok(())
    }
    #[test]
    fn original_full_tuple_and_missing_glyph_parse() {
        let table = "KAI-GLYPHS-2 936 1 8\r\n32 4 0 0 0 0 \r\n33 4 0 0 0 0 \r\n65 8 -1 2 3 3 001011100\r\n66 8 -1 2 3 3 001011100\r\n67 8 -1 2 4 3 001000110001\r\n1114111 8 -1 2 3 3 001011100\r\n";
        let got = parse_glyphs(table, "936", 8).unwrap();
        assert_eq!(got.keys().copied().collect::<Vec<_>>(), vec![' ', 'C']);
        assert_eq!(
            got[&'C'],
            Glyph {
                advance: 8,
                dx: -1,
                dy: 2,
                width: 4,
                height: 3,
                bits: b"001000110001".to_vec()
            }
        );
        assert!(parse_glyphs(table, "932", 8).is_err());
        assert!(parse_glyphs(table, "936", 12).is_err());
        assert!(parse_glyphs(&table.replace("001000110001", "001"), "936", 8).is_err());
        assert!(parse_glyphs("KAI-GLYPHS-1 932 0\n65 1 0 0 1 1 1\n", "932", 12).is_err());
    }
    // Actual Windows CI invokes the same exact pinned Player.exe through
    // original Python and this direct Rust implementation. Never use this
    // test's external receipt as an input glyph provider for production.
    #[test]
    #[ignore = "requires explicitly generated actual Windows original Kai oracle"]
    fn actual_windows_original_kai_six_tuple_parity() -> Result<()> {
        use serde_json::{json, Value};
        use sha2::{Digest, Sha256};
        let path =
            std::env::var_os("WINDY_LEGACY_KAI_ORACLE").context("actual original Kai oracle")?;
        let receipt: Value = serde_json::from_reader(std::fs::File::open(path)?)?;
        ensure!(
            receipt["revision"] == "f788f226632c3a51559a296a7ea30961b134e8eb",
            "wrong original"
        );
        ensure!(cfg!(windows), "actual Windows Kai comparison only");
        let player = Path::new(receipt["player"].as_str().context("actual Player")?);
        let game = Path::new(receipt["game"].as_str().context("actual silent fixture")?);
        let old_argument = Path::new(
            receipt["original_resolved_path"]
                .as_str()
                .context("actual original resolved project path")?,
        );
        assert_eq!(
            kai_project_path(game)?.as_os_str(),
            old_argument.as_os_str(),
            "direct external project argv must equal the actual original Python spelling"
        );
        let actual_sha =
            |p: &Path| -> Result<String> { Ok(format!("{:x}", Sha256::digest(std::fs::read(p)?))) };
        ensure!(
            actual_sha(player)?
                == receipt["player_identity"]["current"]["sha256"]
                    .as_str()
                    .context("Player SHA")?,
            "Player changed"
        );
        let verify_profile = || -> Result<()> {
            for (name, hash) in receipt["profile"].as_object().context("fixture files")? {
                ensure!(
                    actual_sha(&game.join(name))? == hash.as_str().context("fixture SHA")?,
                    "source fixture changed {name}"
                );
            }
            Ok(())
        };
        verify_profile()?;
        let tuple = |g: &Glyph| -> Value {
            json!([
                g.advance,
                g.dx,
                g.dy,
                g.width,
                g.height,
                String::from_utf8(g.bits.clone()).unwrap()
            ])
        };
        let values = |table: &IndexMap<char, Glyph>| -> Value {
            json!(table
                .iter()
                .map(|(&c, g)| json!([c as u32, tuple(g)]))
                .collect::<Vec<_>>())
        };
        let mut negative = 0;
        let mut whitespace = 0;
        let mut missing = 0;
        let mut n = 0;
        let mut total = 0;
        for case in receipt["cases"].as_array().context("actual cases")? {
            let encoding = case["encoding"].as_str().context("encoding")?;
            let language = case["language"].as_str();
            let size = case["size"].as_u64().context("size")? as usize;
            let chars = case["requested"]
                .as_array()
                .context("actual requested scalars")?
                .iter()
                .map(|x| char::from_u32(x.as_u64().unwrap() as u32).context("requested scalar"))
                .collect::<Result<BTreeSet<_>>>()?;
            let old_raw = case["raw"].as_str().context("original raw table")?;
            assert_eq!(
                values(&parse_glyphs(old_raw, encoding, size)?),
                case["glyphs"],
                "old raw parser {encoding}/{language:?}/{size}"
            );
            let new = query_glyphs(player, game, encoding, language, size, &chars).with_context(
                || {
                    format!(
                        "actual direct Kai {encoding}/{language:?}/{size}; canonical path {:?}",
                        game.canonicalize()
                    )
                },
            )?;
            assert_eq!(
                values(&new),
                case["glyphs"],
                "actual direct full glyph tuple {encoding}/{language:?}/{size}"
            );
            let new_raw = ACTUAL_KAI_RAW
                .with(|r| r.borrow_mut().take())
                .context("actual direct Kai raw response")?;
            assert_eq!(
                new_raw.lines().collect::<Vec<_>>(),
                old_raw.lines().collect::<Vec<_>>(),
                "actual sentinel, complete raw glyph tuples, width protocol header and row order {encoding}/{language:?}/{size}"
            );
            let without = chars
                .iter()
                .filter(|x| !new.contains_key(*x))
                .map(|c| *c as u32)
                .collect::<Vec<_>>();
            assert_eq!(
                json!(without),
                case["missing"],
                "actual missing glyph sentinel filtering"
            );
            negative += new.values().filter(|g| g.dx < 0 || g.dy < 0).count();
            whitespace += new
                .iter()
                .filter(|(c, g)| c.is_whitespace() && g.bits.is_empty())
                .count();
            missing += without.len();
            total += new.len();
            n += 1;
        }
        verify_profile()?;
        ensure!(n == 18 && total > 0, "incomplete actual Kai case coverage");
        eprintln!(
            "actual original/new Kai {n} cases, {total} complete ordered six tuples, {negative} negative bearings, {whitespace} empty whitespace, {missing} missing requests; source profile unchanged"
        );
        Ok(())
    }
}
