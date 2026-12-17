use super::*;
use std::{cell::RefCell, collections::HashMap};

struct State {
    all: Vec<Entry>,
    shown: Vec<usize>,
    pending: HashMap<i32, String>,
    rows: Rc<VecModel<Entry>>,
}

fn row(v: &Value) -> Entry {
    let lines = text(&v["original"])
        .lines()
        .count()
        .max(text(&v["value"]).lines().count())
        .max(1);
    Entry {
        id: int(&v["index"]),
        original: string(&v["original"]),
        value: string(&v["value"]),
        title: string(&v["title"]),
        reason: string(&v["reason"]),
        status: string(&v["status"]),
        done: yes(&v["done"]),
        save: yes(&v["save"]),
        retry: yes(&v["retry"]),
        dirty: yes(&v["dirty"]),
        issue: yes(&v["issue"]),
        lines: lines as i32,
        ..Default::default()
    }
}

impl State {
    fn counts(&self, w: &Pairs) {
        let issues: Vec<_> = self
            .shown
            .iter()
            .map(|i| &self.all[*i])
            .filter(|r| r.issue)
            .collect();
        let n = issues.iter().filter(|r| r.checked).count();
        w.set_marked(n as i32);
        w.set_batch(!issues.is_empty());
        w.set_all_marked(n > 0 && n == issues.len());
        w.set_retryable(issues.iter().any(|r| r.checked && r.retry));
    }
    fn visible_row(&self, w: &Pairs, i: usize) -> Entry {
        let mut item = self.all[i].clone();
        if w.get_spaces() {
            item.original = item.original.replace(' ', "·").replace('　', "□").into();
        }
        item
    }
    fn filter(&mut self, w: &Pairs) {
        let q = w.get_query().trim().to_lowercase();
        self.shown = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                (!w.get_only() || !r.done || r.dirty)
                    && (q.is_empty()
                        || [&r.title, &r.original, &r.value, &r.reason]
                            .iter()
                            .any(|v| v.to_lowercase().contains(&q)))
            })
            .map(|(i, _)| i)
            .collect();
        self.rows.set_vec(
            self.shown
                .iter()
                .map(|i| self.visible_row(w, *i))
                .collect::<Vec<_>>(),
        );
        self.counts(w);
    }
    fn update(&self, w: &Pairs, i: usize) {
        if let Ok(n) = self.shown.binary_search(&i) {
            self.rows.set_row_data(n, self.visible_row(w, i));
        }
    }
}

pub struct Editor {
    win: Pairs,
    link: Link,
    state: Rc<RefCell<State>>,
}

impl Editor {
    pub fn new(link: Link) -> Result<Self, slint::PlatformError> {
        let win = Pairs::new()?;
        win.set_app_icon(icon());
        let rows = Rc::new(VecModel::default());
        win.set_entries(rows.clone().into());
        let state = Rc::new(RefCell::new(State {
            rows,
            shown: vec![],
            all: vec![],
            pending: HashMap::new(),
        }));
        let w = win.as_weak();
        let s = state.clone();
        win.on_filter(move || {
            let w = w.unwrap();
            s.borrow_mut().filter(&w);
            w.invoke_reset_scroll();
        });
        let s = state.clone();
        let l = link.clone();
        win.on_edit(move |i, value| {
            let mut state = s.borrow_mut();
            if let Some(r) = state.all.get_mut(i as usize) {
                r.value = value.clone();
                state.pending.insert(i, value.to_string());
                l.send(json!({"op":"pair","action":"edit","indices":[i],"value":value.as_str()}));
            }
        });
        let w = win.as_weak();
        let s = state.clone();
        let l = link.clone();
        win.on_action(move |id, action| {
            let w = w.unwrap();
            if w.get_busy() {
                return;
            }
            let mut state = s.borrow_mut();
            let indices: Vec<usize> = if id >= 0 {
                vec![id as usize]
            } else {
                state
                    .shown
                    .iter()
                    .copied()
                    .filter(|i| {
                        let r = &state.all[*i];
                        r.issue && (action == "mark" || r.checked)
                    })
                    .collect()
            };
            if action == "mark" {
                for i in indices {
                    let r = &mut state.all[i];
                    r.checked = if id < 0 {
                        !w.get_all_marked()
                    } else {
                        !r.checked
                    };
                    state.update(&w, i);
                }
                state.counts(&w);
            } else if action == "details" && !state.all[id as usize].details.is_empty() {
                state.all[id as usize].details = SharedString::default();
                state.update(&w, id as usize);
            } else {
                if (action == "save" || action == "keep") && !indices.is_empty() {
                    w.set_busy(true);
                }
                l.send(json!({"op":"pair","action":action.as_str(),"indices":indices}));
            }
        });
        let l = link.clone();
        win.window().on_close_requested(move || {
            l.send(json!({"op":"pair","action":"close"}));
            CloseRequestResponse::KeepWindowShown
        });
        Ok(Self { win, link, state })
    }
    pub fn request_close(&self) {
        self.link.send(json!({"op":"pair","action":"close"}));
    }
    pub fn busy(&self, b: bool) {
        self.win.set_busy(b);
    }
    pub fn error(&self, message: SharedString) {
        self.win.set_error(message);
        self.busy(false);
    }
    pub fn receive(&mut self, v: &Value) -> Result<(), slint::PlatformError> {
        let w = &self.win;
        let mut state = self.state.borrow_mut();
        match text(&v["event"]) {
            "pairs" => {
                state.all = array(&v["rows"]).iter().map(row).collect();
                state.pending.clear();
                w.set_group(string(&v["group"]));
                w.set_locked(yes(&v["locked"]));
                w.set_busy(false);
                state.filter(w);
                w.show()?;
            }
            "details" => {
                let i = int(&v["index"]) as usize;
                if let Some(r) = state.all.get_mut(i) {
                    r.details = string(&v["text"]);
                    state.update(w, i);
                }
            }
            "pair_rows" => {
                w.set_error(SharedString::default());
                if yes(&v["finished"]) {
                    w.set_busy(false);
                }
                for data in array(&v["rows"]) {
                    let mut r = row(data);
                    let i = r.id as usize;
                    if i >= state.all.len() {
                        continue;
                    }
                    if let Some(edit) = state.pending.get(&r.id) {
                        if edit != r.value.as_str() {
                            continue;
                        }
                        state.pending.remove(&r.id);
                    }
                    r.checked = state.all[i].checked && r.issue;
                    r.details = state.all[i].details.clone();
                    state.all[i] = r;
                    state.update(w, i);
                }
                if yes(&v["finished"]) && w.get_only() {
                    state.filter(w);
                }
                state.counts(w);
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
