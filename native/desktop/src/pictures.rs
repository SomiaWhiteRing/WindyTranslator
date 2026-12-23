use super::*;
use std::{cell::Cell, collections::HashMap};

fn command(action: &str) -> Value {
    json!({"op":"picture","action":action})
}

pub fn marks(v: &Value) -> ModelRc<Mark> {
    model(
        array(v)
            .iter()
            .map(|m| Mark {
                selected: yes(&m[5]),
                kind: int(&m[6]),
                left: number(&m[0]),
                top: number(&m[1]),
                right: number(&m[2]),
                bottom: number(&m[3]),
                invalid: yes(&m[4]),
            })
            .collect(),
    )
}

// Keep the centre draggable even when a zoomed-out box is less than
// eight screen pixels tall. Only the active box has resize handles.
fn drag_target(w: &Pictures, x: f32, y: f32) -> Option<(i32, Vec<usize>)> {
    let boxes = w.get_boxes();
    let active = w.get_active();
    if let Some(b) = boxes.row_data(active as usize) {
        let tol = 4.0 / w.get_zoom();
        if x >= b.left - tol && x <= b.right + tol && y >= b.top - tol && y <= b.bottom + tol {
            let mut edges = Vec::new();
            for (axis, (v, lo, hi)) in [(x, b.left, b.right), (y, b.top, b.bottom)]
                .into_iter()
                .enumerate()
            {
                let inset = tol.min((hi - lo) * 0.25);
                if v <= lo + inset {
                    edges.push(axis);
                } else if v >= hi - inset {
                    edges.push(axis + 2);
                }
            }
            return Some((active, edges));
        }
    }
    boxes
        .iter()
        .position(|b| b.left <= x && x < b.right && b.top <= y && y < b.bottom)
        .map(|i| (i as i32, Vec::new()))
}

pub struct Editor {
    win: Pictures,
    link: Link,
    files: Rc<VecModel<FileRow>>,
    positions: HashMap<String, usize>,
    visible: Option<(usize, usize)>,
    filter: Rc<Cell<Option<Instant>>>,
    selected: SharedString,
}

impl Editor {
    pub fn new(link: Link) -> Result<Self, slint::PlatformError> {
        let win = Pictures::new()?;
        win.set_app_icon(icon());
        review::bind(&win, &link);
        win.set_current(-1);
        win.set_active(-1);
        let files = Rc::new(VecModel::default());
        win.set_files(files.clone().into());
        let l = link.clone();
        win.window().on_close_requested(move || {
            l.send(command("close"));
            CloseRequestResponse::KeepWindowShown
        });
        let l = link.clone();
        win.on_dismiss(move || l.send(command("close")));
        let l = link.clone();
        let w = win.as_weak();
        win.on_select_file(move |i| {
            let w = w.unwrap();
            if let Some(row) = w.get_files().row_data(i as usize) {
                if i != w.get_current() {
                    w.set_current(i);
                    w.invoke_go_to(i);
                    l.send(json!({"op":"picture","action":"choose","name":row.id.as_str()}));
                }
            }
        });
        let w = win.as_weak();
        let l = link.clone();
        win.on_select_row(move |i| {
            let w = w.unwrap();
            if let Some(row) = w.get_rows().row_data(i as usize) {
                w.set_active(i);
                w.set_align(row.align);
                w.set_banner(row.banner);
                w.set_can_apply(false);
                w.set_detail(row.detail);
                let offset: i32 = w
                    .get_rows()
                    .iter()
                    .take(i as usize)
                    .map(|r| 14 + r.lines * 15)
                    .sum();
                w.invoke_field_see(offset, 14 + row.lines * 15);
                l.send(json!({"op":"picture","action":"select","key":row.id.as_str()}));
            }
        });
        let w = win.as_weak();
        win.on_point(move |x, y| {
            let w = w.unwrap();
            if w.get_hidden() {
                return;
            }
            for (i, b) in w.get_boxes().iter().enumerate() {
                if b.left <= x && x < b.right && b.top <= y && y < b.bottom {
                    if w.get_page() == 0 {
                        w.invoke_select_row(i as i32);
                    } else {
                        w.invoke_source_pick(i as i32, false);
                    }
                    break;
                }
            }
        });
        let w = win.as_weak();
        let l = link.clone();
        win.on_edit(move |i,value|{
            let w=w.unwrap();
            if let Some(row)=w.get_rows().row_data(i as usize) {
                w.set_dirty(true);w.set_mode(2);
                l.send(json!({"op":"picture","action":"edit","key":row.id.as_str(),"value":value.as_str()}));
            }
        });
        let l = link.clone();
        let w = win.as_weak();
        win.on_save(move |advance| {
            let w = w.unwrap();
            if !w.get_saving() && w.get_complete() {
                if w.get_page() == 0 {
                    w.set_saving(true);
                }
                l.send(json!({"op":"picture","action":"save","advance":advance}));
            }
        });
        let filter = Rc::new(Cell::new(None));
        let f = filter.clone();
        win.on_refresh(move || f.set(Some(Instant::now() + Duration::from_millis(100))));
        let l = link.clone();
        win.on_review(move |page| l.send(json!({"op":"picture","action":"review","page":page})));
        let w = win.as_weak();
        let l = link.clone();
        win.on_preview(move || {
            let w = w.unwrap();
            l.send(json!({"op":"picture","action":"view","mode":w.get_mode()}));
        });
        let w = win.as_weak();
        let l = link.clone();
        win.on_drag_target(move |x, y, start| {
            let w = w.unwrap();
            let Some((i, edges)) = drag_target(&w, x, y) else {
                return 0;
            };
            if start {
                if i != w.get_active() {
                    w.invoke_select_row(i);
                }
                l.send(json!({"op":"picture","action":"drag","edges":edges}));
            }
            match edges.as_slice() {
                [] => 1,
                [0] | [2] => 2,
                [1] | [3] => 3,
                [0, 1] | [2, 3] => 4,
                _ => 5,
            }
        });
        let l = link.clone();
        let last = Cell::new(None::<Instant>);
        win.on_resize_box(move |dx, dy, released| {
            // Bound preview work during a drag. Always deliver the release point.
            if !released
                && last
                    .get()
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(24))
            {
                return;
            }
            last.set((!released).then(Instant::now));
            l.send(json!({"op":"picture","action":"resize","delta":[dx,dy]}))
        });
        let l = link.clone();
        let w = win.as_weak();
        win.on_alignment(move |i| {
            w.unwrap().set_mode(2);
            l.send(json!({"op":"picture","action":"align","index":i}));
        });
        let l = link.clone();
        win.on_fit_text(move || l.send(command("fit")));
        let w = win.as_weak();
        let l = link.clone();
        win.on_hide_boxes(move || {
            l.send(json!({"op":"picture","action":"hide","value":w.unwrap().get_hidden()}))
        });
        let l = link.clone();
        win.on_apply_frames(move || l.send(command("apply")));
        Ok(Self {
            win,
            link,
            files,
            positions: HashMap::new(),
            visible: None,
            filter,
            selected: SharedString::default(),
        })
    }

    pub fn tick(&mut self) {
        let w = &self.win;
        if self.filter.get().is_some_and(|t| t <= Instant::now()) {
            self.filter.set(None);
            self.link.send(json!({"op":"picture","action":"filter","query":w.get_query().as_str(),
                          "category":w.get_category(),"kind":w.get_state_index(),"pin":w.get_pinned()}));
        }
        let first = (-w.get_scroll_pos() / 43.).max(0.) as usize;
        let count = (w.get_list_height() / 43.).ceil() as usize + 1;
        let end = (first + count).min(self.files.row_count());
        if self.visible != Some((first, end)) {
            if let Some((a, b)) = self.visible {
                for i in a..b {
                    if i < first || i >= end {
                        if let Some(mut item) = self.files.row_data(i) {
                            item.thumb = Image::default();
                            self.files.set_row_data(i, item);
                        }
                    }
                }
            }
            self.visible = Some((first, end));
            let names: Vec<_> = (first..end)
                .filter_map(|i| self.files.row_data(i))
                .filter(|r| r.thumb.size().width == 0)
                .map(|r| r.id.to_string())
                .collect();
            if !names.is_empty() {
                self.link
                    .send(json!({"op":"picture","action":"thumbs","names":names}));
            }
        }
    }
    pub fn request_close(&self) {
        self.link.send(command("close"));
    }
    pub fn error(&self, value: SharedString) {
        self.win.set_notice(value);
        self.win.set_saving(false);
    }

    pub fn receive(
        &mut self,
        v: &Value,
        img: Option<image::RgbaImage>,
    ) -> Result<(), slint::PlatformError> {
        let w = &self.win;
        match text(&v["event"]) {
            "photo_list" => {
                if w.get_page() != int(&v["page"]) {
                    self.filter.set(None);
                }
                review::list(w, v);
                let rows: Vec<_> = array(&v["items"])
                    .iter()
                    .map(|r| FileRow {
                        multi: false,
                        id: string(&r[0]),
                        name: string(&r[1]),
                        state: string(&r[2]),
                        warning: yes(&r[3]),
                        thumb: Image::default(),
                    })
                    .collect();
                self.positions = rows
                    .iter()
                    .enumerate()
                    .map(|(i, r)| (r.id.to_string(), i))
                    .collect();
                self.visible = None;
                self.files.set_vec(rows);
                w.set_complete(yes(&v["complete"]));
                w.set_all_count(int(&v["all"]));
                w.set_pending(int(&v["pending"]));
                let index = int(&v["current"]);
                w.set_current(index);
                w.invoke_top();
                if index >= 0 {
                    w.invoke_go_to(index);
                } else {
                    w.set_filename(SharedString::default());
                    w.set_rows(model(vec![]));
                    w.set_boxes(model(vec![]));
                    w.set_picture(Image::default());
                    w.set_active(-1);
                    w.set_detail(SharedString::default());
                }
                if !w.window().is_visible() {
                    w.show()?;
                    w.invoke_top();
                    if index > 0 {
                        w.invoke_go_to(index);
                    }
                }
            }
            "photo_review" => {
                let name = string(&v["name"]);
                if name != self.selected {
                    w.set_picture(Image::default());
                }
                self.selected = name;
                if let Some(i) = self.positions.get(self.selected.as_str()) {
                    w.set_current(*i as i32);
                    w.invoke_go_to(*i as i32);
                }
                review::receive(w, v);
            }
            "photo_operation" | "photo_multi" | "photo_reselect" => review::receive(w, v),
            "photo_thumb" => {
                if let (Some(&i), Some(pic), Some((a, b))) =
                    (self.positions.get(text(&v["name"])), img, self.visible)
                {
                    if (a..b).contains(&i) {
                        if let Some(mut r) = self.files.row_data(i) {
                            r.thumb = pixels(pic);
                            self.files.set_row_data(i, r);
                        }
                    }
                }
            }
            "photo_rows" => {
                self.selected = string(&v["name"]);
                if let Some(&i) = self.positions.get(self.selected.as_str()) {
                    w.set_current(i as i32);
                    w.invoke_go_to(i as i32);
                }
                let rows = array(&v["rows"])
                    .iter()
                    .map(|r| Field {
                        id: string(&r["id"]),
                        original: string(&r["original"]),
                        value: string(&r["value"]),
                        lines: int(&r["lines"]),
                        invalid: yes(&r["invalid"]),
                        detail: string(&r["detail"]),
                        align: int(&r["align"]),
                        banner: yes(&r["banner"]),
                    })
                    .collect();
                w.set_filename(string(&v["filename"]));
                w.set_rows(model(rows));
                w.set_fit(yes(&v["fit"]));
                w.set_hidden(yes(&v["hidden"]));
                w.set_picture(Image::default());
                w.set_boxes(model(vec![]));
                w.set_notice(SharedString::default());
                w.set_dirty(yes(&v["dirty"]));
                w.invoke_field_top();
                w.invoke_select_row(int(&v["active"]));
            }
            "photo_preview" | "photo_info" => {
                if text(&v["name"]) != self.selected.as_str() {
                    return Ok(());
                }
                if let Some(pic) = img {
                    w.set_picture(pixels(pic));
                    if yes(&v["reset"]) {
                        w.invoke_reset_zoom();
                    }
                }
                if let Some(b) = v.get("boxes") {
                    let boxes = marks(b);
                    let fields = w.get_rows();
                    for (i, mark) in boxes.iter().enumerate() {
                        if let Some(mut field) = fields.row_data(i) {
                            if field.invalid != mark.invalid {
                                field.invalid = mark.invalid;
                                fields.set_row_data(i, field);
                            }
                        }
                    }
                    w.set_boxes(boxes);
                }
                if let Some(detail) = v.get("detail") {
                    w.set_detail(string(detail));
                }
                if let Some(apply) = v.get("apply") {
                    w.set_can_apply(yes(apply));
                }
                if let Some(align) = v.get("align") {
                    w.set_align(int(align));
                }
                if let Some(note) = v.get("notice") {
                    w.set_notice(string(note));
                }
                if let Some(fit) = v.get("fit") {
                    w.set_fit(yes(fit));
                }
                if let Some(dirty) = v.get("dirty") {
                    w.set_dirty(yes(dirty));
                }
                if let Some(state) = v.get("label") {
                    if let Some(&i) = self.positions.get(self.selected.as_str()) {
                        if let Some(mut row) = self.files.row_data(i) {
                            row.state = string(state);
                            row.warning = yes(&v["warning"]);
                            self.files.set_row_data(i, row);
                        }
                    }
                }
                if let Some(n) = v.get("pending") {
                    w.set_pending(int(n));
                }
            }
            "photo_saved" => {
                w.set_saving(false);
                w.set_dirty(false);
            }
            _ => {}
        }
        Ok(())
    }
}
impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.win.hide();
    }
}
