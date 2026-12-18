//! Measure Message text with the same EasyRPG font slots as the importer.
use super::*;
use crate::project::s;
use crate::storage::child;
use regex::Regex;
use std::{collections::BTreeSet, io::Write, process::Stdio, sync::LazyLock};
#[derive(Default)]
pub struct Widths {
    game: PathBuf,
    player: PathBuf,
    code: String,
    language: String,
    default: u8,
    advances: HashMap<char, [u32; 2]>,
    slots: HashMap<(String, String), u8>,
}
impl Widths {
    pub fn new(root: &Path, file: &Path, game: Option<&Path>, lang: &str) -> Result<Self> {
        let Some(game) = game.filter(|p| p.join("RPG_RT.lmt").is_file()) else {
            return Ok(Self::default());
        };
        let project = crate::storage::object(
            &file
                .parent()
                .and_then(Path::parent)
                .unwrap_or(game)
                .join("project.json"),
        )?;
        let settings = &project["output_settings"];
        let code = if settings["mode"] == "utf8" {
            "65001"
        } else {
            settings["legacy_encoding"].as_str().unwrap_or("936")
        };
        let modules = if root.join("_internal/modules").is_dir() {
            root.join("_internal/modules")
        } else {
            root.join("modules")
        };
        let mut me = Self {
            game: game.into(),
            player: modules.join("EasyRPG/Player.exe"),
            code: code.into(),
            language: lang.into(),
            ..Self::default()
        };
        let text = me.query(true, "")?;
        let mut lines = text.lines();
        me.default = lines
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|t| t.bytes().next())
            .context("无效的 EasyRPG 字体槽位表")?;
        let mut scripts: HashMap<String, HashMap<(u32, u32), &str>> = HashMap::new();
        for line in lines {
            let cols: Vec<_> = line.split_whitespace().collect();
            ensure!(cols.len() == 4, "无效的 EasyRPG 字体槽位记录");
            let ev = cols[1].parse()?;
            let name = match cols[0] {
                "Common" => format!("Database/Commons/Common{ev:04}.txt"),
                "Troop" => "Database/Troops.txt".into(),
                stem => format!("{stem}.txt"),
            };
            scripts
                .entry(name)
                .or_default()
                .insert((ev, cols[2].parse()?), cols[3]);
        }
        let header = Regex::new(r"^\*+(?:Event|Troop)(\d+)\*+")?;
        let page_header = Regex::new(r"^-+Page(\d+)-+")?;
        for (name, pages) in scripts {
            let path = child(&game.join("StringScripts_Origin"), &name)?;
            if !path.is_file() {
                continue;
            }
            let mut event = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix("Common"))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let mut page = 0;
            let mut msgs = HashMap::<_, Vec<String>>::new();
            let src = read(&path)?;
            let mut lines = src.lines();
            while let Some(l) = lines.next() {
                if let Some(c) = header.captures(l) {
                    event = c[1].parse()?;
                    page = 0;
                } else if let Some(c) = page_header.captures(l) {
                    page = c[1].parse()?;
                } else if l.starts_with("#Message#") {
                    let body = lines
                        .by_ref()
                        .take_while(|v| v.trim() != "##")
                        .collect::<Vec<_>>()
                        .join("\n");
                    msgs.entry((event, page))
                        .or_default()
                        .push(body.trim_end_matches('\n').into());
                }
            }
            for (loc, texts) in msgs {
                let slots = pages.get(&loc).map(|s| s.as_bytes()).unwrap_or_default();
                for (i, text) in texts.iter().enumerate() {
                    let slot = if slots.len() == texts.len() {
                        slots[i]
                    } else {
                        me.default
                    };
                    me.slots
                        .entry((name.to_lowercase(), text.clone()))
                        .and_modify(|v| {
                            if *v != slot {
                                *v = b'?'
                            }
                        })
                        .or_insert(slot);
                }
            }
        }
        me.prepare(" \\¥₩")?;
        Ok(me)
    }
    fn query(&self, slots: bool, input: &str) -> Result<String> {
        let mut cmd = engine::command(&self.player);
        cmd.args(["--measure-widths", &self.code, "--project-path"])
            .arg(&self.game);
        if slots {
            cmd.arg("--message-font-slots");
        } else if !self.language.is_empty() {
            cmd.args(["--font-language", &self.language]);
        }
        let mut child = cmd
            .stdout(Stdio::piped())
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(input.as_bytes())?;
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success(),
            "EasyRPG 字宽测量失败：{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }
    fn compatible(&self, c: char) -> char {
        if self.code == "65001" {
            return c;
        }
        match c {
            '・' => '·',
            'ー' | '—' => '―',
            '♪' | '~' => '～',
            '⋯' => '…',
            '≫' => '》',
            '≪' => '《',
            '⇒' => '→',
            _ => c,
        }
    }
    pub fn prepare(&mut self, text: &str) -> Result<()> {
        if self.code.is_empty() {
            return Ok(());
        }
        let codes: BTreeSet<_> = text
            .chars()
            .map(|c| self.compatible(c))
            .filter(|c| !self.advances.contains_key(c))
            .collect();
        if codes.is_empty() {
            return Ok(());
        }
        let data = self.query(
            false,
            &codes
                .iter()
                .map(|c| (*c as u32).to_string())
                .collect::<Vec<_>>()
                .join(" "),
        )?;
        let mut lines = data.lines();
        ensure!(
            lines.next() == Some(format!("KAI-WIDTHS-1 {}", self.code).as_str()),
            "无效的字宽表"
        );
        for line in lines {
            let row = line
                .split_whitespace()
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()?;
            ensure!(row.len() == 3, "字宽表缺少字段");
            self.advances.insert(
                char::from_u32(row[0]).context("无效的字符")?,
                [row[1], row[2]],
            );
        }
        Ok(())
    }
    pub fn slot(&self, name: &str, key: &str) -> u8 {
        *self
            .slots
            .get(&(name.replace('\\', "/").to_lowercase(), key.into()))
            .unwrap_or(&self.default)
    }
    pub fn limit(&self, speaker: &Value) -> u32 {
        match (self.code.is_empty(), s(speaker) == "NARRATION") {
            (true, true) => 50,
            (true, false) => 38,
            (false, true) => 304,
            _ => 232,
        }
    }
    pub fn measure(&self, text: &str, slot: u8) -> u32 {
        if self.code.is_empty() {
            static CONTROL: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"\\[A-Za-z]\[\d+\]|\\[.!<>|^]").unwrap());
            return CONTROL
                .replace_all(text, "")
                .chars()
                .map(|c| match c as u32 {
                    0x2e80..=0x9fff
                    | 0xf900..=0xfaff
                    | 0xfe30..=0xfe4f
                    | 0xff01..=0xff60
                    | 0xffe0..=0xffe6
                    | 0x2010..=0x203b => 2,
                    _ => 1,
                })
                .sum();
        }
        let escape = match self.code.as_str() {
            "932" => '¥',
            "949" => '₩',
            _ => '\\',
        };
        let chars: Vec<_> = text.chars().map(|c| self.compatible(c)).collect();
        let (mut i, mut g, mut m) = (0, 0, 0);
        while i < chars.len() {
            let mut c = chars[i];
            i += 1;
            if c == '$' && chars.get(i).is_some_and(char::is_ascii_alphabetic) {
                g += 12;
                m += 12;
                i += 1;
                continue;
            }
            let mut divisor = 1;
            if (c == '\\' || c == escape) && i < chars.len() {
                c = chars[i].to_ascii_lowercase();
                i += 1;
                if chars.get(i) == Some(&'[') && "csvnwetf".contains(c) {
                    let mut depth = 0;
                    for (j, b) in chars[i..].iter().enumerate() {
                        if *b == '[' {
                            depth += 1
                        } else if *b == ']' {
                            depth -= 1;
                            if depth == 0 {
                                i += j + 1;
                                break;
                            }
                        }
                    }
                }
                if c == '_' {
                    c = ' ';
                    divisor = 2;
                } else if c != '\\' && c != escape {
                    continue;
                }
            }
            let [a, b] = self.advances.get(&c).copied().unwrap_or([0, 0]);
            g += a / divisor;
            m += b / divisor;
        }
        match slot {
            b'0' => g,
            b'1' => m,
            _ => g.max(m),
        }
    }
}
