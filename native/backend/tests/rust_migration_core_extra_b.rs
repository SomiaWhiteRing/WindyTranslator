//! Independent audit #09–13. All requests are synthetic TCP loopback only.
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windy_backend::{
    api, dictionary,
    project::Project,
    scripts,
    storage::{self, Paths},
};

struct Fixture {
    root: tempfile::TempDir,
    paths: Paths,
    modules: PathBuf,
    config: Value,
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let game = root.path().join("game");
        fs::create_dir_all(game.join("data"))?;
        fs::write(game.join("data/MapInfos.json"), b"[]")?;
        let paths = Paths::new(root.path(), &game)?;
        let modules = root.path().join("modules");
        fs::create_dir_all(modules.join("dict"))?;
        let mut config = storage::defaults();
        config["updates"]["check_on_startup"] = false.into();
        let c = &mut config["translate_config"];
        c["provider"] = "openai".into();
        c["api_key"] = "fixture-only".into();
        c["model"] = "loopback".into();
        c["concurrency"] = 1.into();
        c["request_timeout"] = 3.into();
        c["batch_size"] = 32.into();
        c["max_retries"] = 1.into();
        c["retry_failed_items_only"] = true.into();
        c["max_task_requests"] = 128.into();
        c["max_requests_per_batch"] = 16.into();
        c["stream_mode"] = "disabled".into();
        c["user_prompt_template"]="{context_section}\n{character_glossary_section}\n{entity_glossary_section}\n待翻译条目：\n{batch_text}".into();
        Ok(Self {
            root,
            paths,
            modules,
            config,
        })
    }
    fn source(&self, rows: &Value) -> Result<()> {
        storage::save(&self.paths.source, rows)
    }
    fn translate(
        &mut self,
        url: &str,
        keys: &[(&str, &str)],
        full: bool,
    ) -> Result<(Result<usize>, String)> {
        self.config["translate_config"]["api_url"] = url.into();
        let project = Project::open(&self.paths)?;
        let mut fault = String::new();
        let res = api::translate(
            &project,
            &self.config,
            &self.modules,
            keys.iter()
                .map(|(f, k)| (f.to_string(), k.to_string()))
                .collect(),
            full,
            &AtomicBool::new(false),
            |_, _| {},
            &mut fault,
        );
        Ok((res, fault))
    }
    fn result(&self) -> Result<Value> {
        storage::object(&self.paths.output)
    }
    fn summary(&self) -> Result<Value> {
        storage::object(
            &self
                .paths
                .output
                .with_file_name("translation_run_summary.jsonl"),
        )
    }
    fn logs(&self) -> Result<Vec<Value>> {
        fs::read_to_string(
            self.paths
                .output
                .with_file_name("translation_requests.jsonl"),
        )?
        .lines()
        .map(|s| Ok(serde_json::from_str(s)?))
        .collect()
    }
}
fn row(s: &str) -> Value {
    json!({"text_to_translate":s,"original_marker":"Message","speaker_id":"A"})
}
struct Server {
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Vec<Value>>>,
}
impl Server {
    fn spawn(
        mut reply: impl FnMut(&Value, usize) -> (u16, String) + Send + 'static,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}", listener.local_addr()?);
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let worker = thread::spawn(move || {
            let mut requests = vec![];
            while !cancelled.load(Ordering::Relaxed) {
                let mut stream = match listener.accept() {
                    Ok((s, _)) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(3));
                        continue;
                    }
                    Err(e) => panic!("{e}"),
                };
                // Keep accept cancellable, but read the complete HTTP request.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut size = None;
                loop {
                    let mut ln = String::new();
                    assert!(reader.read_line(&mut ln).unwrap() > 0);
                    if ln == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = ln.split_once(':') {
                        if k.eq_ignore_ascii_case("Content-Length") {
                            size = Some(v.trim().parse::<usize>().unwrap())
                        }
                    }
                }
                let mut raw = vec![0; size.unwrap()];
                reader.read_exact(&mut raw).unwrap();
                let req = serde_json::from_slice(&raw).unwrap();
                let (status, payload) = reply(&req, requests.len());
                requests.push(req);
                drop(reader);
                write!(stream,"HTTP/1.1 {status} Synthetic\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",payload.len()).unwrap();
                stream.flush().unwrap();
            }
            requests
        });
        Ok(Self {
            url,
            stop,
            thread: Some(worker),
        })
    }
    fn stop(mut self) -> Vec<Value> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap()
    }
    fn sequence(replies: Vec<(u16, String)>) -> Result<Self> {
        Self::spawn(move |_, i| {
            replies.get(i).cloned().unwrap_or_else(|| {
                (
                    400,
                    json!({"error":{"message":"unexpected extra request"}}).to_string(),
                )
            })
        })
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}
fn completion(text: &str) -> (u16, String) {
    (200,json!({"id":"fixture-id","model":"loopback","choices":[{"message":{"content":text},"finish_reason":"stop"}],"usage":{"prompt_tokens":9,"completion_tokens":5,"total_tokens":14}}).to_string())
}
fn records(texts: &[&str]) -> (u16, String) {
    completion(&json!({"translations":texts.iter().enumerate().map(|(i,t)|json!({"id":i+1,"text":t})).collect::<Vec<_>>()}).to_string())
}
fn items(request: &Value) -> Vec<Value> {
    let prompt = request["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    let text = prompt.split("待翻译条目：\n").nth(1).unwrap();
    serde_json::Deserializer::from_str(text)
        .into_iter::<Vec<Value>>()
        .next()
        .unwrap()
        .unwrap()
}
#[test]
fn extra_b09_fragment_quote_and_learned_name_retries_only_bad_fragment() -> Result<()> {
    let mut f = Fixture::new()?;
    let source = "「アリス」と言う。\n「長い話だ\nアリスが来た。」";
    f.config["translate_config"]["max_single_item_chars"] = 12.into();
    f.config["translate_config"]["max_segment_chars"] = 12.into();
    f.source(&json!({"Map001.txt":{source:row(source)}}))?;
    let responses = Server::sequence(vec![
        records(&["「爱丽丝」说。"]),
        records(&["「长话"]),
        records(&["艾丽丝来了。"]),
        records(&["爱丽丝来了。"]),
    ])?;
    let (res, fault) = f.translate(&responses.url, &[("Map001.txt", source)], true)?;
    let req = responses.stop();
    assert!(res.is_ok(), "fault {fault}: {res:?}; requests {req:?}");
    assert_eq!(res?, 1);
    assert_eq!(req.len(), 4);
    assert_eq!(items(&req[0])[0]["text"], "「アリス」と言う。");
    assert_eq!(items(&req[1])[0]["text"], "「長い話だ");
    assert_eq!(items(&req[2]), items(&req[3]));
    assert_eq!(
        f.result()?["Map001.txt"][source]["text"],
        "「爱丽丝」说。\n「长话\n爱丽丝来了。」"
    );
    assert!(f
        .logs()?
        .iter()
        .any(|l| l["issues"].to_string().contains("一致")));
    Ok(())
}
#[test]
fn extra_b10_distinguishes_auth_configuration_refusal_transient_and_reasoning_budget() -> Result<()>
{
    for (status, want) in [(401, "auth"), (400, "configuration"), (503, "transient")] {
        let mut f = Fixture::new()?;
        let src = "原文です";
        f.source(&json!({"Map001.txt":{src:row(src)}}))?;
        let response = (
            status,
            json!({"error":{"message":"synthetic API failure"}}).to_string(),
        );
        let mut replies = vec![response.clone()];
        if status == 503 {
            replies.push(response)
        }
        let server = Server::sequence(replies)?;
        let (result, kind) = f.translate(&server.url, &[("Map001.txt", src)], true)?;
        let req = server.stop();
        assert!(result.is_err());
        assert_eq!(kind, want);
        assert_eq!(req.len(), if status == 503 { 2 } else { 1 });
        assert_eq!(f.summary()?["pending_review"], json!({}));
        let project = Project::open(&f.paths)?;
        assert_eq!(
            project.progress.new_pairs(vec!["Map001.txt".into()]).len(),
            1
        );
        assert!(f.logs()?.iter().all(|l| l["error_kind"] == want));
    }
    let mut f = Fixture::new()?;
    let src = "原文です";
    f.source(&json!({"Map001.txt":{src:row(src)}}))?;
    f.config["translate_config"]["api_key"] = "".into();
    let server = Server::sequence(vec![])?;
    let (invalid, kind) = f.translate(&server.url, &[("Map001.txt", src)], true)?;
    assert!(invalid.is_err());
    assert_eq!(kind, "configuration");
    assert!(server.stop().is_empty());
    let mut f = Fixture::new()?;
    let src = "原文です";
    f.source(&json!({"Map001.txt":{src:row(src)}}))?;
    let server = Server::sequence(vec![(
        200,
        json!({"choices":[{"message":{"refusal":"unavailable"},"finish_reason":"content_filter"}]})
            .to_string(),
    )])?;
    let (result, kind) = f.translate(&server.url, &[("Map001.txt", src)], true)?;
    assert!(result.is_err());
    assert_eq!(kind, "refusal");
    assert_eq!(server.stop().len(), 1);
    assert!(f.summary()?["pending_review"]["Map001.txt"][src]["reason"]
        .as_str()
        .unwrap()
        .contains("拒绝"));
    let mut f = Fixture::new()?;
    f.source(&json!({"Map001.txt":{src:row(src)}}))?;
    let reason=(200,json!({"choices":[{"message":{"content":"","reasoning_content":"private fixture"},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":20,"completion_tokens_details":{"reasoning_tokens":20}}}).to_string());
    let server = Server::sequence(vec![reason.clone(), reason])?;
    let (result, kind) = f.translate(&server.url, &[("Map001.txt", src)], true)?;
    assert!(result.is_err());
    assert_eq!(kind, "length");
    assert_eq!(server.stop().len(), 2);
    let sum = f.summary()?;
    assert_eq!(sum["reasoning_tokens"], 40);
    assert!(sum["reason"].as_str().unwrap().contains("思考"));
    assert!(sum["pending_review"]["Map001.txt"][src]["draft"].is_null());
    assert!(!f
        .logs()?
        .iter()
        .any(|l| l.to_string().contains("private fixture")));
    Ok(())
}
struct Session {
    send: mpsc::Sender<Value>,
    events: mpsc::Receiver<Value>,
    join: Option<thread::JoinHandle<Result<()>>>,
}
impl Session {
    fn open(root: &Path) -> Self {
        let (send, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let root = root.to_owned();
        let join = thread::spawn(move || {
            windy_backend::run(root, rx, move |v, _| {
                let _ = tx.send(v);
            })
        });
        Self {
            send,
            events,
            join: Some(join),
        }
    }
    fn expect(&self, kind: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let event = self
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect(kind);
            if event["event"] == kind {
                return event;
            }
        }
    }
    fn command(&self, v: Value) {
        self.send.send(v).unwrap()
    }
    fn close(mut self) {
        let _ = self.send.send(json!({"op":"close"}));
        self.join.take().unwrap().join().unwrap().unwrap()
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.send.send(json!({"op":"close"}));
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}
#[test]
fn extra_b11_backend_restart_details_button_reads_real_request_log_and_recovers_draft() -> Result<()>
{
    let mut f = Fixture::new()?;
    let a = "原文です";
    let b = "次です";
    f.source(&json!({"Map001.txt":{a:row(a),b:row(b)}}))?;
    let server = Server::sequence(vec![
        records(&["あ", "中文[FACE:Injected]"]),
        (402, json!({"error":"quota"}).to_string()),
    ])?;
    let (res, _) = f.translate(&server.url, &[("Map001.txt", a), ("Map001.txt", b)], true)?;
    assert!(res.is_err());
    server.stop();
    let logs = f.logs()?;
    assert!(logs
        .iter()
        .any(|l| l["issues"].as_object().is_some_and(|m| m.len() == 2)));
    let sum = f.summary()?;
    assert_eq!(sum["total_tokens"], 14);
    if let Some(rows) = sum["pending_review"]["Map001.txt"].as_object() {
        assert_eq!(rows.len(), 2)
    } else {
        panic!("no review")
    }
    for _ in 0..2 {
        storage::save(&f.root.path().join("app_config.json"), &f.config)?;
        let session = Session::open(f.root.path());
        session.expect("ready");
        session.command(json!({"op":"path","path":f.paths.game,"epoch":1}));
        session.command(json!({"op":"pairs","name":"Map001.txt","epoch":1}));
        let rows = session.expect("pairs");
        let data = rows["rows"].as_array().unwrap();
        for (orig, draft, reason) in [(a, "あ", "假名"), (b, "中文[FACE:Injected]", "元数据")] {
            let pos = data.iter().position(|r| r["original"] == orig).unwrap();
            assert_eq!(data[pos]["value"], draft);
            assert_eq!(data[pos]["issue"], true);
            assert_eq!(data[pos]["retry"], true);
            session.command(json!({"op":"pair","action":"details","indices":[pos],"epoch":1}));
            let detail = session.expect("details");
            assert!(
                detail["text"].as_str().unwrap().contains(reason),
                "{detail:?}"
            );
        }
        session.close();
    }
    Ok(())
}
fn stage(p: &Paths, name: &str, text: &str) -> Result<()> {
    for base in [&p.scripts, &p.game.join("StringScripts_Origin")] {
        fs::create_dir_all(base)?;
        fs::write(base.join(name), format!("#Message#\n{text}\n##\n"))?;
    }
    Ok(())
}
#[test]
fn extra_b12_real_release_after_delete_and_add_with_selective_preservation() -> Result<()> {
    let mut f = Fixture::new()?;
    stage(&f.paths, "A.txt", "あいう")?;
    stage(&f.paths, "B.txt", "かきく")?;
    scripts::create(&f.paths)?;
    let server = Server::spawn(|r, _| {
        let t = items(r);
        let v = t
            .iter()
            .map(|row| match row["text"].as_str().unwrap() {
                "あいう" => "甲",
                "かきく" => "乙",
                "さしす" => "丙",
                _ => "未知",
            })
            .collect::<Vec<_>>();
        records(&v)
    })?;
    let (r, _) = f.translate(
        &server.url,
        &[("A.txt", "あいう"), ("B.txt", "かきく")],
        true,
    )?;
    assert_eq!(r?, 2);
    scripts::release(&f.paths, &f.paths.output)?;
    assert!(fs::read_to_string(f.paths.scripts.join("B.txt"))?.contains("乙"));
    let (r, _) = f.translate(&server.url, &[("A.txt", "あいう")], false)?;
    r?;
    assert_eq!(f.result()?["B.txt"]["かきく"]["text"], "乙");
    for base in [&f.paths.scripts, &f.paths.game.join("StringScripts_Origin")] {
        fs::remove_file(base.join("B.txt"))?
    }
    stage(&f.paths, "A.txt", "あいう")?;
    stage(&f.paths, "C.txt", "さしす")?;
    scripts::create(&f.paths)?;
    let (r, _) = f.translate(
        &server.url,
        &[("A.txt", "あいう"), ("C.txt", "さしす")],
        true,
    )?;
    r?;
    server.stop();
    let result = f.result()?;
    assert!(result.get("B.txt").is_none());
    assert_eq!(result["C.txt"]["さしす"]["text"], "丙");
    scripts::release(&f.paths, &f.paths.output)?;
    assert!(fs::read_to_string(f.paths.scripts.join("A.txt"))?.contains("甲"));
    assert!(fs::read_to_string(f.paths.scripts.join("C.txt"))?.contains("丙"));
    assert!(!f.paths.scripts.join("B.txt").exists());
    Ok(())
}
#[test]
fn extra_b13_true_context_limit_splits_and_retries_only_the_failed_leaf() -> Result<()> {
    let mut f = Fixture::new()?;
    let left = "左語".repeat(50);
    let right = "右語".repeat(50);
    f.source(&json!({"Map001.txt":{"左":row(&left),"右":row(&right)}}))?;
    let mut counts = [0usize; 3];
    let server = Server::spawn(move |r, _| {
        let prompt = r["messages"][0]["content"].as_str().unwrap();
        if prompt.starts_with("ENTITY:") {
            return completion("左語,左词,事物,说明\n右語,右词,事物,说明");
        }
        let l = prompt.contains("左語");
        let rr = prompt.contains("右語");
        match (l, rr) {
            (true, true) => {
                counts[0] += 1;
                (400,json!({"error":{"code":"context_length_exceeded","message":"maximum context length"}}).to_string())
            }
            (true, false) => {
                counts[1] += 1;
                completion("左語,左词,,,,,,说明")
            }
            (false, true) => {
                counts[2] += 1;
                if counts[2] == 1 {
                    (429, json!({"error":{"message":"rate limit"}}).to_string())
                } else {
                    completion("右語,右词,,,,,,说明")
                }
            }
            _ => completion(""),
        }
    })?;
    let cfg = &mut f.config["world_dict_config"];
    cfg["provider"] = "openai".into();
    cfg["api_key"] = "fixture-only".into();
    cfg["api_url"] = server.url.clone().into();
    cfg["model"] = "loopback".into();
    cfg["character_prompt_template"] = "CHARACTER:{game_text}".into();
    cfg["entity_prompt_template"] = "ENTITY:{game_text}".into();
    cfg["dict_pipeline"] = json!({"max_prompt_chars":10000,"chunk_overlap_lines":0,"chunk_concurrency":1,"max_retries_per_chunk":0,"failed_chunk_retry_rounds":1,"allow_partial_results":true});
    let p = Project::open(&f.paths)?;
    dictionary::generate(&p, &f.config, None, &f.modules)?;
    let req = server.stop();
    let mut n = [0usize; 3];
    for r in &req {
        let p = r["messages"][0]["content"].as_str().unwrap();
        if !p.starts_with("CHARACTER:") {
            continue;
        }
        match (p.contains("左語"), p.contains("右語")) {
            (true, true) => n[0] += 1,
            (true, false) => n[1] += 1,
            (false, true) => n[2] += 1,
            _ => {}
        }
    }
    let tables = dictionary::load(&dictionary::paths(&f.config, &f.paths.work, false)?)?;
    assert_eq!(
        n,
        [1, 1, 2],
        "failed recursive leaf must be retried without paying for successful sibling"
    );
    assert!(tables[0].iter().any(|r| r[0] == "右語"));
    assert!(tables[0].iter().any(|r| r[0] == "左語"));
    Ok(())
}

#[test]
fn extra_b13_persistent_context_limit_is_bounded_and_nonpartial_failure_is_not_success(
) -> Result<()> {
    let mut f = Fixture::new()?;
    let body = "銅語".repeat(16);
    let mut rows = serde_json::Map::new();
    for i in 0..64 {
        rows.insert(format!("原文{i}"), row(&body));
    }
    f.source(&json!({"Map001.txt":Value::Object(rows)}))?;
    let server = Server::spawn(|_, _| {
        (
            400,
            json!({"error":{"code":"context_length_exceeded","message":"maximum context length"}})
                .to_string(),
        )
    })?;
    let cfg = &mut f.config["world_dict_config"];
    cfg["provider"] = "openai".into();
    cfg["api_key"] = "fixture-only".into();
    cfg["api_url"] = server.url.clone().into();
    cfg["model"] = "loopback".into();
    cfg["character_prompt_template"] = "CHARACTER:{game_text}".into();
    cfg["entity_prompt_template"] = "ENTITY:{game_text}".into();
    cfg["dict_pipeline"] = json!({"max_prompt_chars":10000,"chunk_overlap_lines":0,"chunk_concurrency":1,"max_retries_per_chunk":0,"failed_chunk_retry_rounds":0,"allow_partial_results":false});
    let p = Project::open(&f.paths)?;
    assert!(dictionary::generate(&p, &f.config, None, &f.modules).is_err());
    let req = server.stop();
    assert!((2..=63).contains(&req.len()), "{} requests", req.len());
    assert!(req.iter().all(|r| r["messages"][0]["content"]
        .as_str()
        .unwrap()
        .starts_with("CHARACTER:")));
    Ok(())
}
