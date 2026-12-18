use super::*;
use anyhow::Result;
use std::{cell::RefCell, path::Path};
use windy_backend::builtin::{self as tools, refresh, Args};

mod review;

pub fn run() -> i32 {
    let mut input = std::env::args().skip(2);
    let Some(id) = input.next() else {
        eprintln!("用法：WindyTranslator.exe --run-tool <工具 ID> [参数]");
        return 2;
    };
    let mut input = input.peekable();
    if input
        .peek()
        .is_some_and(|s| matches!(s.as_str(), "--help" | "-h"))
    {
        let usage=match id.as_str() {
            "database_name_repair"=>"--project DIR --rpgrewriter EXE --easyrpg EXE",
            "install_mojibake_rtp"=>"--project DIR --rtp-collection ZIP",
            "rm2k3_save_refresh"=>"--project DIR [--save FILE] [--dry-run | --apply --acknowledge-reset [--no-backup] | --restore-backup FILE]",
            "text_word_counter"=>"--mode original --original-json FILE | --mode translated --translated-json FILE",
            "translation_issue_review"=>"[JSON | --initial-input JSON | --translated-dir DIR] [--game-path DIR] [--initial-fallback-csv CSV] [--font-language LANG]",
            _=>return 2,
        };
        println!("WindyTranslator.exe --run-tool {id} {usage}");
        return 0;
    }
    let args = match Args::parse(&id, input) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let result = match id.as_str() {
        "translation_issue_review" => review::run(&args).map(|_| 0),
        "rm2k3_save_refresh" => refresh::run(&args, pick_saves),
        "text_word_counter" => return tools::count(&args),
        _ => tools::run(&id, &args).map(|_| 0),
    };
    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("未完成：{err:#}");
            1
        }
    }
}

fn pick_saves(
    game: &Path,
    entries: &[refresh::Entry],
    backup: bool,
) -> Result<Option<(Vec<usize>, bool)>> {
    let win = SavePicker::new()?;
    win.set_app_icon(icon());
    win.set_game(
        game.display()
            .to_string()
            .trim_start_matches(r"\\?\")
            .into(),
    );
    win.set_warning(refresh::WARNING.into());
    win.set_rows(model(
        entries
            .iter()
            .enumerate()
            .map(|(i, v)| SaveRow {
                name: v.name.as_str().into(),
                map: v.map.as_str().into(),
                modified: v.modified.as_str().into(),
                status: v.status.as_str().into(),
                enabled: v.enabled,
                selected: v.enabled && i == 0,
            })
            .collect(),
    ));
    win.set_count(i32::from(entries.first().is_some_and(|r| r.enabled)));
    win.set_backup(backup);
    let w = win.as_weak();
    win.on_toggle(move |i| {
        let win = w.unwrap();
        let rows = win.get_rows();
        if let Some(mut row) = rows.row_data(i as usize) {
            if !row.enabled {
                return;
            }
            row.selected = !row.selected;
            win.set_count(win.get_count() + if row.selected { 1 } else { -1 });
            rows.set_row_data(i as usize, row);
        }
    });
    let result = Rc::new(RefCell::new(None));
    let selected = result.clone();
    let w = win.as_weak();
    win.on_finish(move |accept| {
        let win = w.unwrap();
        if accept {
            let ids = win
                .get_rows()
                .iter()
                .enumerate()
                .filter_map(|(i, r)| r.selected.then_some(i))
                .collect();
            *selected.borrow_mut() = Some((ids, win.get_backup()));
        }
        let _ = win.hide();
    });
    win.run()?;
    let value = result.take();
    Ok(value)
}
