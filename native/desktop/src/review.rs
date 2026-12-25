use super::*;
pub fn bind(win: &Pictures, link: &Link) {
    let w = win.as_weak();
    let l = link.clone();
    win.on_operation(move |name|{
        let w=w.unwrap();
        match name.as_str(){
            "ignore"|"external"|"keep"|"use-source"|"revert"=>l.send(json!({"op":"picture","action":"mark","choice":if name=="revert" {""} else {name.as_str()}})),
            "restore"=>l.send(json!({"op":"picture","action":"restore","value":w.get_restore()})),
            _=>l.send(json!({"op":"picture","action":name.as_str(),"cursor":w.get_cursor()})),
        }
    });
    let l = link.clone();
    win.on_source_edited(move |s| {
        l.send(json!({"op":"picture","action":"source_text","value":s.as_str()}))
    });
    let l = link.clone();
    win.on_source_pick(move |i, add| {
        l.send(json!({"op":"picture","action":"source_select","index":i,"add":add}))
    });
    let l = link.clone();
    win.on_source_box(move |x, y, r, b| {
        l.send(json!({"op":"picture","action":"source_box","box":[x,y,r,b]}))
    });
    let l = link.clone();
    let w = win.as_weak();
    win.on_multi(move |i| {
        if let Some(row) = w.unwrap().get_files().row_data(i as usize) {
            l.send(json!({"op":"picture","action":"multi","name":row.id.as_str()}));
        }
    });
}

pub fn list(w: &Pictures, v: &Value) {
    let page = int(&v["page"]);
    w.set_readable(yes(&v["readable"]));
    if int(&v["current"]) < 0 {
        w.set_region_commands(false);
        w.set_source_enabled(false);
    }
    w.set_translatable(yes(&v["translatable"]) || page == 0);
    if page != w.get_page() {
        w.set_page(page);
        w.set_restore(false);
        w.set_query(string(&v["query"]));
        w.set_category(0);
        w.set_state_index(0);
        w.set_mode(if page == 0 { 2 } else { 0 });
    }
    if page == 0 {
        w.set_folders(model(
            ["全部图片", "图片对白框", "文字横幅", "复杂图片"]
                .map(SharedString::from)
                .into(),
        ));
        w.set_categories(model(
            [
                "全部状态",
                "待翻译",
                "已填译文",
                "未保存",
                "待确认",
                "部分写入",
                "无法导入",
            ]
            .map(SharedString::from)
            .into(),
        ));
    } else {
        w.set_folders(strings(&v["folders"]));
        w.set_categories(strings(&v["categories"]));
        w.set_category(int(&v["folder"]));
        w.set_state_index(int(&v["kind"]));
        w.set_notice(string(&v["notice"]));
    }
    w.set_sources(model(vec![]));
    w.set_actions(model(vec![]));
    w.set_source_text(SharedString::default());
}

pub fn receive(w: &Pictures, v: &Value) {
    match text(&v["event"]) {
        "photo_operation" => {
            w.set_saving(yes(&v["active"]));
            w.set_cancellable(yes(&v["cancel"]));
            w.set_notice(string(&v["notice"]));
        }
        "photo_reselect" => {
            w.set_current(int(&v["index"]));
            w.invoke_go_to(w.get_current());
        }
        "photo_multi" => {
            let names: HashSet<_> = array(&v["names"]).iter().map(text).collect();
            let files = w.get_files();
            for (i, mut row) in files.iter().enumerate() {
                let marked = names.contains(row.id.as_str());
                if marked != row.multi {
                    row.multi = marked;
                    files.set_row_data(i, row);
                }
            }
            w.set_notice(format!("已选{}张", names.len()).into());
        }
        "photo_review" => {
            w.set_region_commands(yes(&v["region_commands"]));
            w.set_active(-1);
            w.set_filename(string(&v["filename"]));
            w.set_mode(int(&v["mode"]));
            w.set_sources(model(
                array(&v["rows"])
                    .iter()
                    .map(|r| SourceRow {
                        label: string(&r[0]),
                        chosen: yes(&r[1]),
                        invalid: yes(&r[2]),
                    })
                    .collect(),
            ));
            w.set_actions(model(
                array(&v["actions"])
                    .iter()
                    .map(|a| ReviewAction {
                        id: string(&a[0]),
                        label: string(&a[1]),
                        enabled: yes(&a[2]),
                    })
                    .collect(),
            ));
            w.set_source_text(string(&v["text"]));
            w.set_source_enabled(yes(&v["editable"]));
            w.set_boxes(pictures::marks(&v["boxes"]));
            w.set_dirty(yes(&v["dirty"]));
            w.set_notice(string(&v["notice"]));
            w.set_detail(string(&v["detail"]));
            w.set_hidden(yes(&v["hidden"]));
        }
        _ => {}
    }
}
