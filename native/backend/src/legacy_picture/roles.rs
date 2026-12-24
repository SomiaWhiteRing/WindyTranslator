//! Direct, raw-byte transcription of f788 core/engines/rm_picture_roles.py.
//! This proves event-owned runtime glyph/sheet names; character decoding and
//! actual resource selection occur later (exactly as in _ProjectScan).
use anyhow::{bail, ensure, Context, Result};
use indexmap::IndexMap;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
type Number = u64;
type Names = BTreeSet<Vec<u8>>;
type Slots = BTreeSet<(Number, Number)>;
type Choices = BTreeMap<Vec<Number>, Names>;
#[derive(Clone)]
struct Stream<'a> {
    rest: &'a [u8],
}
impl<'a> Stream<'a> {
    fn new(rest: &'a [u8]) -> Self {
        Self { rest }
    }
    fn read(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(n <= self.rest.len(), "incomplete LCF data");
        let (a, b) = self.rest.split_at(n);
        self.rest = b;
        Ok(a)
    }
    /// Original _ber accepts at most five groups; Python did not truncate
    /// valid five-group integers to u32 before the caller interpreted them.
    fn ber(&mut self) -> Result<Number> {
        let mut result = 0;
        for _ in 0..5 {
            let digit = self.read(1)?[0];
            result = (result << 7) | u64::from(digit & 127);
            if digit < 128 {
                return Ok(result);
            }
        }
        bail!("invalid LCF integer")
    }
    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = usize::try_from(self.ber()?)?;
        self.read(n)
    }
    fn chunk(&mut self) -> Result<Option<(Number, &'a [u8])>> {
        let tag = self.ber()?;
        if tag == 0 {
            Ok(None)
        } else {
            Ok(Some((tag, self.bytes()?)))
        }
    }
}
type Command<'a> = (Number, &'a [u8], Vec<Number>);
fn common_scripts(data: &[u8]) -> Result<Vec<(Number, &[u8])>> {
    let mut stream = Stream::new(data);
    if stream.ber()? != 11 || stream.read(11)? != b"LcfDataBase" {
        return Ok(vec![]);
    }
    while let Some((tag, data)) = stream.chunk()? {
        if tag != 0x19 {
            continue;
        }
        let mut bank = Stream::new(data);
        let events = bank.ber()?;
        if events > 100_000 {
            return Ok(vec![]);
        }
        let mut scripts = vec![];
        for _ in 0..events {
            let event = bank.ber()?;
            while let Some((tag, value)) = bank.chunk()? {
                if tag == 0x16 && !value.is_empty() {
                    scripts.push((event, value));
                }
            }
        }
        return Ok(scripts);
    }
    Ok(vec![])
}
fn commands(data: &[u8]) -> Result<Vec<Command<'_>>> {
    let mut stream = Stream::new(data);
    let mut out = vec![];
    loop {
        let op = stream.ber()?;
        if op == 0 {
            return Ok(out);
        }
        stream.ber()?;
        let name = stream.bytes()?;
        let count = stream.ber()?;
        ensure!(count <= 4096, "invalid LCF event parameters");
        let params = (0..count)
            .map(|_| stream.ber())
            .collect::<Result<Vec<_>>>()?;
        out.push((op, name, params));
    }
}
fn programmed_picture_choices(script: &[u8]) -> Result<Choices> {
    let mut by_slot = Choices::new();
    for (op, name, params) in commands(script)? {
        if op == 11110 && params.len() == 14 && params[0] > 0 && !name.is_empty() {
            if params[1] == 1 {
                by_slot.entry(params).or_default().insert(name.to_vec());
            } else if params[1] == 0 {
                by_slot
                    .entry(params[..params.len() - 1].to_vec())
                    .or_default()
                    .insert(name.to_vec());
            }
        }
    }
    Ok(by_slot)
}
type Cohorts = BTreeMap<(Vec<Number>, Names), Slots>;
fn padded_bank_members(cohorts: Cohorts) -> Names {
    let mut groups = BTreeMap::<Vec<Number>, Vec<(Names, Slots)>>::new();
    for ((placement, names), where_) in cohorts {
        groups.entry(placement).or_default().push((names, where_));
    }
    let mut proved = Names::new();
    for alternatives in groups.values() {
        if !(1..=256).contains(&alternatives.len()) {
            continue;
        }
        for (reference, _) in alternatives {
            let witnesses = alternatives
                .iter()
                .filter(|(names, _)| {
                    5 * names.intersection(reference).count() >= 4 * names.union(reference).count()
                })
                .collect::<Vec<_>>();
            if witnesses
                .iter()
                .flat_map(|(_, where_)| where_.iter().map(|v| v.0))
                .collect::<BTreeSet<_>>()
                .len()
                < 8
                || witnesses
                    .iter()
                    .flat_map(|(_, where_)| where_.iter().map(|v| v.1))
                    .collect::<BTreeSet<_>>()
                    .len()
                    < 8
            {
                continue;
            }
            let mut slots = BTreeMap::<Vec<u8>, BTreeSet<Number>>::new();
            for (names, where_) in witnesses {
                let these_slots = where_.iter().map(|v| v.1).collect::<BTreeSet<_>>();
                for name in names {
                    slots.entry(name.clone()).or_default().extend(&these_slots);
                }
            }
            proved.extend(
                slots
                    .into_iter()
                    .filter(|(_, owned)| owned.len() >= 8)
                    .map(|(name, _)| name),
            );
        }
    }
    proved
}
fn single_cell_banks_bytes(data: &[u8], padded: bool) -> Result<Names> {
    let mut cohorts = Cohorts::new();
    let mut fixed =
        BTreeMap::<(Vec<Number>, Names), BTreeSet<(Number, Number, [Number; 2])>>::new();
    for (event, script) in common_scripts(data)? {
        for (params, names) in programmed_picture_choices(script)? {
            if names.len() < 48 {
                continue;
            }
            if params[1] == 0 {
                fixed
                    .entry((params[4..].to_vec(), names))
                    .or_default()
                    .insert((event, params[0], [params[2], params[3]]));
            } else {
                cohorts
                    .entry((params[1..].to_vec(), names))
                    .or_default()
                    .insert((event, params[0]));
            }
        }
    }
    if padded {
        return Ok(padded_bank_members(cohorts));
    }
    for ((style, names), positions) in fixed {
        if positions.iter().map(|v| v.2).collect::<BTreeSet<_>>().len() >= 4 {
            cohorts
                .entry((style, names))
                .or_default()
                .extend(positions.into_iter().map(|(ev, slot, _)| (ev, slot)));
        }
    }
    Ok(cohorts
        .into_iter()
        .filter(|(_, where_)| {
            where_.iter().map(|v| v.0).collect::<BTreeSet<_>>().len() >= 4
                && where_.iter().map(|v| v.1).collect::<BTreeSet<_>>().len() >= 4
        })
        .flat_map(|((_, names), _)| names)
        .collect())
}
pub(crate) fn programmed_single_cell_banks(path: &Path, padded: bool) -> Names {
    if fs::metadata(path).is_ok_and(|m| m.len() <= 16 * 1024 * 1024) {
        if let Ok(data) = fs::read(path) {
            return single_cell_banks_bytes(&data, padded).unwrap_or_default();
        }
    }
    Names::new()
}
/// Old _map_pages yields each page as soon as the chunks are read. If a
/// subsequent page is truncated, previously yielded pages remain evidence.
fn map_pages(data: &[u8], mut visit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    let mut stream = Stream::new(data);
    if stream.ber()? != 10 || stream.read(10)? != b"LcfMapUnit" {
        return Ok(());
    }
    while let Some((tag, payload)) = stream.chunk()? {
        if tag != 0x51 {
            continue;
        }
        let mut events = Stream::new(payload);
        for _ in 0..events.ber()? {
            events.ber()?;
            while let Some((tag, payload)) = events.chunk()? {
                if tag != 5 {
                    continue;
                }
                let mut pages = Stream::new(payload);
                for _ in 0..pages.ber()? {
                    pages.ber()?;
                    while let Some((tag, payload)) = pages.chunk()? {
                        if tag == 0x34 && !payload.is_empty() {
                            visit(payload)?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
fn wrapped_picture_rows(data: &[u8]) -> Result<Vec<(Vec<u8>, usize, usize)>> {
    let mut pictures = IndexMap::<Vec<u8>, BTreeSet<(Number, Number, Number)>>::new();
    let mut moves = BTreeMap::<Number, BTreeSet<(Number, Number)>>::new();
    let mut multipliers = BTreeSet::new();
    let mut offsets = BTreeMap::<Number, BTreeSet<Number>>::new();
    for (op, name, p) in commands(data)? {
        if op == 11110 && p.len() == 14 && p[1] == 0 && p[5] == 100 && !name.is_empty() {
            pictures
                .entry(name.to_vec())
                .or_default()
                .insert((p[0], p[2], p[3]));
        } else if op == 11120 && p.len() == 16 && p[1] == 1 && p[5] == 100 {
            moves.entry(p[0]).or_default().insert((p[2], p[3]));
        } else if op == 10220 && p.len() == 7 && p[4] == 0 {
            if p[0] == 1 && p[2] == p[1] + 1 && p[3] == 3 && p[5] == 16 {
                multipliers.insert((p[1], p[2]));
            } else if p[0] == 0 && p[1] == p[2] && p[3] == 1 {
                offsets.entry(p[1]).or_default().insert(p[5]);
            }
        }
    }
    let signed = |v: Number| {
        if v < (1 << 31) {
            v as i64
        } else {
            v as i64 - (1i64 << 32)
        }
    };
    let mut found = vec![];
    for (name, poses) in pictures {
        for &(slot, x, y) in &poses {
            for &(other, u, z) in &poses {
                let span = signed(y) - signed(z);
                if slot == other || x != u || span < 128 || span % 16 != 0 {
                    continue;
                }
                let (Some(a), Some(b)) = (moves.get(&slot), moves.get(&other)) else {
                    continue;
                };
                let shared = a.intersection(b).copied().collect::<BTreeSet<_>>();
                for &(a, b) in &multipliers {
                    let (Some(oa), Some(ob)) = (offsets.get(&a), offsets.get(&b)) else {
                        continue;
                    };
                    if !((oa.contains(&y) && ob.contains(&z))
                        || (oa.contains(&z) && ob.contains(&y)))
                    {
                        continue;
                    }
                    if shared
                        .iter()
                        .any(|&(col, var)| var == a && shared.contains(&(col, b)))
                    {
                        found.push((
                            name.clone(),
                            usize::try_from(span).context("wrapped sheet span overflow")?,
                            16,
                        ))
                    }
                }
            }
        }
    }
    Ok(found)
}
pub(crate) fn programmed_vertical_picture_banks(game: &Path) -> IndexMap<Vec<u8>, [usize; 2]> {
    let mut files = fs::read_dir(game)
        .into_iter()
        .flatten()
        .flatten()
        .map(|v| v.path())
        .filter(|p| {
            p.extension().and_then(|s| s.to_str()).is_some_and(|s| {
                if cfg!(windows) {
                    s.eq_ignore_ascii_case("lmu")
                } else {
                    s == "lmu"
                }
            })
        })
        .collect::<Vec<_>>();
    // PureWindowsPath compares normalized lower-case path names. This
    // preserves the old visited-prefix order under the 32MiB budget; Unix
    // Path sorting remains exact and case sensitive.
    if cfg!(windows) {
        files.sort_by_key(|p| p.to_string_lossy().to_lowercase());
    } else {
        files.sort();
    }
    let mut spent = 0u64;
    // Python defaultdict preserves raw-name first occurrence. A later
    // decode/casefold collision in _ProjectScan must follow that order.
    let mut found = IndexMap::<Vec<u8>, BTreeSet<[usize; 2]>>::new();
    for path in files {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let size = meta.len();
        if size > 8 * 1024 * 1024 || spent + size > 32 * 1024 * 1024 {
            continue;
        }
        spent += size;
        let Ok(data) = fs::read(&path) else { continue };
        // Preserve earlier yielded evidence in this map if a later command or
        // page cannot be read, like the original per-file try/except.
        let _ = map_pages(&data, |page| {
            for (name, height, pitch) in wrapped_picture_rows(page)? {
                found.entry(name).or_default().insert([height, pitch]);
            }
            Ok(())
        });
    }
    found
        .into_iter()
        .filter_map(|(name, matches)| {
            (matches.len() == 1).then(|| (name, *matches.iter().next().unwrap()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ber(mut n: Number) -> Vec<u8> {
        let mut out = vec![(n & 127) as u8];
        n >>= 7;
        while n != 0 {
            out.push(((n & 127) as u8) | 128);
            n >>= 7;
        }
        out.reverse();
        out
    }
    fn blob(out: &mut Vec<u8>, b: &[u8]) {
        out.extend(ber(b.len() as Number));
        out.extend(b);
    }
    fn chunk(out: &mut Vec<u8>, tag: Number, b: &[u8]) {
        out.extend(ber(tag));
        blob(out, b);
    }
    fn command(out: &mut Vec<u8>, op: Number, name: &[u8], params: &[Number]) {
        out.extend(ber(op));
        out.push(0);
        blob(out, name);
        out.extend(ber(params.len() as Number));
        for &p in params {
            out.extend(ber(p));
        }
    }
    fn bank(events: usize, slots: usize, fixed: bool) -> Vec<u8> {
        let mut bank = ber(events as Number);
        for event in 0..events {
            bank.extend(ber(event as Number + 1));
            let mut script = vec![];
            for i in 0..48 {
                let mut name = b"raw_\x83\x5c".to_vec();
                name.extend(i.to_string().as_bytes());
                let mut p = [0u64; 14];
                p[0] = (event % slots + 1) as Number;
                p[1] = u64::from(!fixed);
                if fixed {
                    p[2] = 100 + event as Number;
                    p[13] = i as Number;
                }
                command(&mut script, 11110, &name, &p);
            }
            script.push(0);
            chunk(&mut bank, 0x16, &script);
            bank.push(0);
        }
        let mut db = vec![];
        blob(&mut db, b"LcfDataBase");
        chunk(&mut db, 0x19, &bank);
        db.push(0);
        db
    }
    #[test]
    fn actual_raw_single_and_padded_cohort_thresholds_and_fixed_slot_variants() {
        let direct = single_cell_banks_bytes(&bank(4, 4, false), false).unwrap();
        assert_eq!(direct.len(), 48);
        assert!(direct.contains(b"raw_\x83\x5c0".as_slice()));
        assert!(single_cell_banks_bytes(&bank(3, 3, false), false)
            .unwrap()
            .is_empty());
        assert!(single_cell_banks_bytes(&bank(4, 3, false), false)
            .unwrap()
            .is_empty());
        assert_eq!(
            single_cell_banks_bytes(&bank(4, 4, true), false).unwrap(),
            direct
        );
        assert!(single_cell_banks_bytes(&bank(4, 4, false), true)
            .unwrap()
            .is_empty());
        assert_eq!(
            single_cell_banks_bytes(&bank(8, 8, false), true).unwrap(),
            direct
        );
        assert!(single_cell_banks_bytes(&bank(8, 7, false), true)
            .unwrap()
            .is_empty());
        assert!(single_cell_banks_bytes(&bank(8, 8, true), true)
            .unwrap()
            .is_empty());
        assert_eq!(
            Stream::new(&ber((1u64 << 35) - 1)).ber().unwrap(),
            (1u64 << 35) - 1
        );
    }
    fn sheet(name: &[u8], height: Number, complete: bool) -> Vec<u8> {
        let mut s = vec![];
        let a = 20;
        let b = 21;
        for (slot, y) in [(1, height + 32), (2, 32)] {
            let mut p = [0u64; 14];
            p[0] = slot;
            p[2] = 100;
            p[3] = y;
            p[5] = 100;
            command(&mut s, 11110, name, &p);
        }
        for slot in [1, 2] {
            for var in [a, b] {
                if !complete && slot == 2 && var == b {
                    continue;
                }
                let mut p = [0u64; 16];
                p[0] = slot;
                p[1] = 1;
                p[2] = 100;
                p[3] = var;
                p[5] = 100;
                command(&mut s, 11120, b"", &p);
            }
        }
        command(&mut s, 10220, b"", &[1, a, b, 3, 0, 16, 0]);
        command(&mut s, 10220, b"", &[0, a, a, 1, 0, height + 32, 0]);
        command(&mut s, 10220, b"", &[0, b, b, 1, 0, 32, 0]);
        s.push(0);
        s
    }
    fn map(scripts: &[Vec<u8>]) -> Vec<u8> {
        let mut pages = ber(scripts.len() as Number);
        for (i, s) in scripts.iter().enumerate() {
            pages.extend(ber(i as Number + 1));
            chunk(&mut pages, 0x34, s);
            pages.push(0);
        }
        let mut events = vec![1, 1];
        chunk(&mut events, 5, &pages);
        events.push(0);
        let mut map = vec![];
        blob(&mut map, b"LcfMapUnit");
        chunk(&mut map, 0x51, &events);
        map.push(0);
        map
    }
    #[test]
    fn actual_wrapped_bank_exact_raw_name_conflict_and_partial_map() {
        let dir = tempfile::tempdir().unwrap();
        let name = b"sheet_\x83\x5c";
        fs::write(
            dir.path().join("Map0001.lmu"),
            map(&[sheet(name, 128, true), vec![0x81]]),
        )
        .unwrap();
        assert_eq!(
            programmed_vertical_picture_banks(dir.path()).get(name.as_slice()),
            Some(&[128, 16])
        );
        fs::write(
            dir.path().join("Map0002.lmu"),
            map(&[sheet(name, 256, false)]),
        )
        .unwrap();
        assert_eq!(
            programmed_vertical_picture_banks(dir.path()).get(name.as_slice()),
            Some(&[128, 16])
        );
        fs::write(
            dir.path().join("Map0003.lmu"),
            map(&[sheet(name, 256, true)]),
        )
        .unwrap();
        assert!(!programmed_vertical_picture_banks(dir.path()).contains_key(name.as_slice()));
    }
    #[test]
    fn vertical_decoded_collision_uses_python_raw_first_seen_order() {
        let dir = tempfile::tempdir().unwrap();
        // Old raw dictionary observes lower-case first, upper-case second.
        // BTree byte ordering would produce the opposite last-wins result
        // when _ProjectScan decodes and casefolds both to the same key.
        fs::write(
            dir.path().join("Map0001.lmu"),
            map(&[sheet(b"za", 128, true), sheet(b"zA", 256, true)]),
        )
        .unwrap();
        let raw = programmed_vertical_picture_banks(dir.path());
        assert_eq!(
            raw.keys().cloned().collect::<Vec<_>>(),
            vec![b"za".to_vec(), b"zA".to_vec()]
        );
        assert_eq!(
            super::super::project::vertical_picture_banks(dir.path(), "932")["za"],
            [256, 16]
        );
    }
    #[test]
    #[ignore = "private same-source raw LCF role oracle"]
    fn actual_legacy_raw_role_private_oracle() {
        let root = std::path::PathBuf::from(std::env::var("WINDY_LEGACY_SOURCE_ROOT").unwrap());
        let oracle: serde_json::Value = serde_json::from_slice(
            &fs::read(std::env::var("WINDY_LEGACY_ROLE_ORACLE").unwrap()).unwrap(),
        )
        .unwrap();
        let hex = |b: &[u8]| b.iter().map(|v| format!("{v:02x}")).collect::<String>();
        let mut counts = 0;
        for r in oracle["rows"].as_array().unwrap() {
            let k = r["root"].as_str().unwrap();
            assert!(k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
            let p = root.join(k);
            let a = programmed_single_cell_banks(&p.join("RPG_RT.ldb"), false)
                .iter()
                .map(|v| hex(v))
                .collect::<Vec<_>>();
            let b = programmed_single_cell_banks(&p.join("RPG_RT.ldb"), true)
                .iter()
                .map(|v| hex(v))
                .collect::<Vec<_>>();
            let c = programmed_vertical_picture_banks(&p)
                .iter()
                .map(|(v, s)| (hex(v), *s))
                .collect::<BTreeMap<_, _>>();
            assert_eq!(
                serde_json::to_value(a).unwrap(),
                r["single_raw"],
                "{k} single"
            );
            assert_eq!(
                serde_json::to_value(b).unwrap(),
                r["padded_raw"],
                "{k} padded"
            );
            assert_eq!(
                serde_json::to_value(c).unwrap(),
                r["vertical_raw"],
                "{k} vertical"
            );
            counts += r["lcf_count"].as_u64().unwrap();
        }
        assert_eq!(counts, 839);
        println!("legacy raw role oracle 29 roots; 839 actual original LCF inputs");
    }
}
