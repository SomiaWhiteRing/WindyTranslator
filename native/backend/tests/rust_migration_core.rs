//! Regression tests against the actual backend, with synthetic local HTTP only.
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use windy_backend::{
    api,
    project::Project,
    storage::{self, Paths},
};
struct Fixture {
    _root: tempfile::TempDir,
    paths: Paths,
    modules: std::path::PathBuf,
    config: Value,
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let game = root.path().join("game");
        fs::create_dir_all(&game)?;
        fs::write(game.join("RPG_RT.lmt"), b"engine marker only")?;
        let paths = Paths::new(root.path(), &game)?;
        let modules = root.path().join("modules");
        fs::create_dir_all(modules.join("dict"))?;
        let mut config = storage::defaults();
        config["translate_config"]["api_key"] = "local-fixture-only".into();
        config["translate_config"]["model"] = "mock".into();
        config["translate_config"]["concurrency"] = 1.into();
        config["translate_config"]["request_timeout"] = 3.into();
        config["translate_config"]["batch_size"] = 32.into();
        config["translate_config"]["max_retries"] = 1.into();
        config["translate_config"]["retry_failed_items_only"] = true.into();
        config["translate_config"]["user_prompt_template"] =
            "{context_section}\n{character_glossary_section}\n{entity_glossary_section}\n待翻译条目：\n{batch_text}".into();
        Ok(Self {
            _root: root,
            paths,
            modules,
            config,
        })
    }
    fn set_source(&self, rows: &Value) -> Result<()> {
        storage::save(&self.paths.source, rows)
    }
    fn run(
        &mut self,
        server: &str,
        keys: Vec<(&str, &str)>,
        full: bool,
    ) -> Result<(Result<usize>, String)> {
        self.config["translate_config"]["api_url"] = server.into();
        let project = Project::open(&self.paths)?;
        let mut failure = String::new();
        let result = api::translate(
            &project,
            &self.config,
            &self.modules,
            keys.into_iter()
                .map(|(a, b)| (a.into(), b.into()))
                .collect(),
            full,
            &AtomicBool::new(false),
            |_, _| {},
            &mut failure,
        );
        Ok((result, failure))
    }
    fn output(&self) -> Result<Value> {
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
}
fn row(text: &str, position: usize, speaker: &str) -> Value {
    json!({"text_to_translate":text, "original_marker":"Message",
           "speaker_id":speaker, "source_positions":[position]})
}
struct Mock {
    url: String,
    join: thread::JoinHandle<Vec<Value>>,
}
impl Mock {
    fn start(replies: Vec<(u16, String)>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}", listener.local_addr()?);
        let join = thread::spawn(move || {
            let mut requests = vec![];
            for (status, body) in replies {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((s, _)) => break s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                Instant::now() < deadline,
                                "expected request did not arrive: {requests:?}"
                            );
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) => panic!("{e}"),
                    }
                };
                // Winsock accepts inherit the listening socket's nonblocking mode.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut r = BufReader::new(&mut stream);
                let mut size = None;
                loop {
                    let mut line = String::new();
                    assert!(r.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("Content-Length") {
                            size = Some(v.trim().parse::<usize>().unwrap());
                        }
                    }
                }
                let mut raw = vec![0; size.expect("content-length")];
                r.read_exact(&mut raw).unwrap();
                requests.push(serde_json::from_slice(&raw).unwrap());
                drop(r);
                write!(stream,"HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
                stream.flush().unwrap();
            }
            requests
        });
        Ok(Self { url, join })
    }
    fn requests(self) -> Vec<Value> {
        self.join.join().unwrap()
    }
}
fn completion(content: &str, finish: &str) -> (u16, String) {
    (200,json!({"id":"mock-test","model":"mock","choices":[{"message":{"content":content},"finish_reason":finish}],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16}}).to_string())
}
fn request_items(req: &Value) -> Vec<Value> {
    let prompt = req["messages"][1]["content"].as_str().unwrap();
    let tail = prompt.split("待翻译条目：\n").nth(1).unwrap();
    let mut iter = serde_json::Deserializer::from_str(tail).into_iter::<Vec<Value>>();
    iter.next().unwrap().unwrap()
}
#[test]
fn truncated_then_402_keeps_complete_rows_and_no_unreturned_review() -> Result<()> {
    // Old audit's mandatory case. Both retry modes must preserve complete records.
    for retry_only in [true, false] {
        let mut f = Fixture::new()?;
        f.config["translate_config"]["retry_failed_items_only"] = retry_only.into();
        f.set_source(&json!({"Map001.txt":{"第一です":row("第一です",0,"A"),"第二です":row("第二です",1,"A")}}))?;
        let mock = Mock::start(vec![
            completion(
                r#"{"translations":[{"id":1,"text":"第一句"},{"id":2,"text":"#,
                "length",
            ),
            (402, r#"{"error":"quota"}"#.into()),
        ])?;
        let (res, fault) = f.run(
            &mock.url,
            vec![("Map001.txt", "第一です"), ("Map001.txt", "第二です")],
            true,
        )?;
        assert!(res.is_err());
        assert_eq!(fault, "quota");
        assert_eq!(f.output()?["Map001.txt"]["第一です"]["text"], "第一句");
        assert!(f.output()?["Map001.txt"].get("第二です").is_none());
        let summary = f.summary()?;
        assert_eq!(summary["pending_review"], json!({}));
        assert_eq!(summary["saved_success"], 1);
        let requests = mock.requests();
        assert_eq!(
            request_items(&requests[1]).len(),
            1,
            "do not rebill a valid completed row"
        );
        let retry = Mock::start(vec![completion(
            r#"{"translations":[{"id":1,"text":"第二句"}]}"#,
            "stop",
        )])?;
        let (ok, _) = f.run(&retry.url, vec![("Map001.txt", "第二です")], false)?;
        assert_eq!(ok?, 1);
        assert_eq!(request_items(&retry.requests()[0])[0]["text"], "第二です");
        assert_eq!(f.output()?["Map001.txt"]["第一です"]["text"], "第一句");
        assert_eq!(f.output()?["Map001.txt"]["第二です"]["text"], "第二句");
    }
    Ok(())
}
#[test]
fn explicit_bad_content_draft_survives_later_quota_but_missing_does_not() -> Result<()> {
    let mut f = Fixture::new()?;
    f.set_source(
        &json!({"Map001.txt":{"原文です":row("原文です",0,"A"),"次です":row("次です",1,"A")}}),
    )?;
    let mock = Mock::start(vec![
        completion(r#"{"translations":[{"id":1,"text":"あ"}]}"#, "length"),
        (402, r#"{"error":"quota"}"#.into()),
    ])?;
    let (res, fault) = f.run(
        &mock.url,
        vec![("Map001.txt", "原文です"), ("Map001.txt", "次です")],
        true,
    )?;
    assert!(res.is_err());
    assert_eq!(fault, "quota");
    mock.requests();
    let summary = f.summary()?;
    assert_eq!(
        summary["pending_review"]["Map001.txt"]["原文です"]["draft"],
        "あ"
    );
    assert!(summary["pending_review"]["Map001.txt"]
        .get("次です")
        .is_none());
    assert_eq!(
        Project::open(&f.paths)?.issues[&("Map001.txt".into(), "原文です".into())].0,
        "あ"
    );
    Ok(())
}
#[test]
fn long_text_preserves_fragment_checkpoint_after_quota() -> Result<()> {
    let mut f = Fixture::new()?;
    let source = "あ".repeat(25);
    f.config["translate_config"]["max_single_item_chars"] = 10.into();
    f.config["translate_config"]["max_segment_chars"] = 10.into();
    f.config["translate_config"]["max_requests_per_batch"] = 1.into();
    f.set_source(&json!({"Map001.txt":{source.clone():row(&source,0,"")}}))?;
    let mock = Mock::start(vec![
        completion(r#"{"translations":[{"id":1,"text":"甲"}]}"#, "stop"),
        (402, r#"{"error":"quota"}"#.into()),
    ])?;
    let (res, fault) = f.run(&mock.url, vec![("Map001.txt", &source)], true)?;
    assert!(res.is_err());
    assert_eq!(fault, "quota");
    assert_eq!(mock.requests().len(), 2);
    assert_eq!(f.summary()?["requests"], 2);
    assert_eq!(f.summary()?["pending_review"], json!({}));
    f.config["translate_config"]["max_requests_per_batch"] = 3.into();
    let mock = Mock::start(vec![
        completion(r#"{"translations":[{"id":1,"text":"乙"}]}"#, "stop"),
        completion(r#"{"translations":[{"id":1,"text":"丙"}]}"#, "stop"),
    ])?;
    let (res, _) = f.run(&mock.url, vec![("Map001.txt", &source)], true)?;
    assert_eq!(res?, 1);
    assert_eq!(mock.requests().len(), 2);
    assert_eq!(f.output()?["Map001.txt"][&source]["text"], "甲乙丙");
    Ok(())
}

#[test]
fn complete_full_zero_request_prunes_stale_groups_and_pending() -> Result<()> {
    let mut f = Fixture::new()?;
    let source = json!({"Map001.txt":{"第一です":row("第一です",0,"A")}});
    f.set_source(&source)?;
    storage::save(
        &f.paths.output,
        &json!({"Map001.txt":{"第一です":{"status":"success","text":"甲"}},"Missing.txt":{"昔":{"status":"success","text":"旧"}}}),
    )?;
    storage::save(
        &f.paths
            .output
            .with_file_name("translation_run_summary.jsonl"),
        &json!({"pending_review":{"Missing.txt":{"昔":{"reason":"过时","draft":"旧"}}}}),
    )?;
    let (res, _) = f.run("http://127.0.0.1:1", vec![], false)?;
    assert_eq!(res?, 0);
    assert!(f.output()?.get("Missing.txt").is_some());
    assert!(f.summary()?["pending_review"].get("Missing.txt").is_some());
    let (res, _) = f.run("http://127.0.0.1:1", vec![], true)?;
    assert_eq!(res?, 0);
    assert!(f.output()?.get("Missing.txt").is_none());
    assert_eq!(f.summary()?["pending_review"], json!({}));
    Ok(())
}
#[test]
fn default_prefill_and_unchanged_text_file_local_context_and_glossaries() -> Result<()> {
    let mut f = Fixture::new()?;
    fs::write(
        f.modules.join("dict/default_database_dictionary.csv"),
        "原文,译文\n定型語,预填\nそのまま,\n",
    )?;
    let source = json!({
        "Map001.txt":{"先頭です":row("先頭です",0,"A"),"ニックです":row("ニックです",1,"A"),"定型語":row("定型語",2,"A"),"そのまま":row("そのまま",3,"A"),"ASCII":row("ASCII",4,"A"),"12":row("12",5,"A")},
        "Map002.txt":{"他人です":row("他人です",0,"B"),"後です":row("後です",1,"B")}
    });
    f.set_source(&source)?;
    let paths = windy_backend::dictionary::paths(&f.config, &f.paths.work, false)?;
    fs::create_dir_all(paths[0].parent().unwrap())?;
    fs::write(&paths[0],"原文,译文,对应原名,性别,年龄,性格,口吻,描述\nニック,昵称,本名,,,,,\n本名,正名,,,,,,\n無関係,无关,,,,,,\n")?;
    fs::write(
        &paths[1],
        "原文,译文,类别,描述\n先頭,开始,地点,这里\n無用,无用,地点,别处\n",
    )?;
    let mocked = Mock::start(vec![
        completion(r#"{"translations":[{"id":1,"text":"昵称来了"}]}"#, "stop"),
        completion(r#"{"translations":[{"id":1,"text":"在后面"}]}"#, "stop"),
    ])?;
    let (res, _) = f.run(
        &mocked.url,
        vec![
            ("Map001.txt", "ニックです"),
            ("Map001.txt", "定型語"),
            ("Map001.txt", "そのまま"),
            ("Map001.txt", "ASCII"),
            ("Map001.txt", "12"),
            ("Map002.txt", "後です"),
        ],
        true,
    )?;
    assert_eq!(res?, 6);
    let reqs = mocked.requests();
    let one = reqs[0]["messages"][1]["content"].as_str().unwrap();
    let two = reqs[1]["messages"][1]["content"].as_str().unwrap();
    assert!(
        one.contains("先頭です")
            && one.contains("本名")
            && one.contains("ニック")
            && !one.contains("無関係")
            && !one.contains("無用")
            && !one.contains("他人です")
    );
    assert!(two.contains("他人です") && !two.contains("先頭です"));
    let out = f.output()?;
    assert_eq!(out["Map001.txt"]["定型語"]["text"], "预填");
    assert_eq!(out["Map001.txt"]["そのまま"]["text"], "そのまま");
    assert_eq!(out["Map001.txt"]["ASCII"]["text"], "ASCII");
    assert_eq!(out["Map001.txt"]["12"]["text"], "12");
    Ok(())
}
#[test]
fn regular_batch_and_global_budget_are_enforced() -> Result<()> {
    for global in [false, true] {
        let mut f = Fixture::new()?;
        f.config["translate_config"][if global {
            "max_task_requests"
        } else {
            "max_requests_per_batch"
        }] = 1.into();
        f.set_source(&json!({"Map001.txt":{"第一です":row("第一です",0,"A"),"第二です":row("第二です",1,"A")}}))?;
        let mock = Mock::start(vec![completion(
            r#"{"translations":[{"id":1,"text":"第一句"}]}"#,
            "length",
        )])?;
        let (res, fault) = f.run(
            &mock.url,
            vec![("Map001.txt", "第一です"), ("Map001.txt", "第二です")],
            true,
        )?;
        assert!(res.is_err());
        assert_eq!(fault, "budget");
        assert_eq!(mock.requests().len(), 1);
        assert_eq!(f.summary()?["requests"], 1);
        assert_eq!(f.output()?["Map001.txt"]["第一です"]["text"], "第一句");
        assert_eq!(f.summary()?["pending_review"], json!({}));
    }
    Ok(())
}
#[test]
fn dictionary_unrelated_http400_is_not_recursive_context_splitting() -> Result<()> {
    let mut f = Fixture::new()?;
    let content = "ことば".repeat(400);
    f.set_source(&json!({"Map001.txt":{"原文":row(&content,0,"A")}}))?;
    let mock = Mock::start(vec![(
        400,
        r#"{"error":{"message":"unsupported parameter"}}"#.into(),
    )])?;
    let cfg = &mut f.config["world_dict_config"];
    cfg["provider"] = "openai".into();
    cfg["api_key"] = "local-fixture-only".into();
    cfg["api_url"] = mock.url.clone().into();
    cfg["model"] = "mock".into();
    cfg["dict_pipeline"] =
        json!({"max_prompt_chars":10000,"max_retries_per_chunk":0,"failed_chunk_retry_rounds":0});
    let project = Project::open(&f.paths)?;
    let err =
        windy_backend::dictionary::generate(&project, &f.config, None, &f.modules).unwrap_err();
    assert!(err.to_string().contains("HTTP 400"), "{err}");
    assert_eq!(mock.requests().len(), 1);
    Ok(())
}

#[test]
fn transport_auto_fallback_respects_stream_and_thinking_and_usage() -> Result<()> {
    let mut f = Fixture::new()?;
    f.config["translate_config"]["thinking_mode"] = "disabled".into();
    f.set_source(&json!({"Map001.txt":{"原文です":row("原文です",0,"A")}}))?;
    let sse = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n",
        json!({"id":"stream","model":"mock","choices":[{"delta":{"content":r#"{"translations":[{"id":1,"text":"译文"}]}"#},"finish_reason":null}]}),
        json!({"id":"stream","choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":8,"completion_tokens":5,"total_tokens":13}})
    );
    let mock = Mock::start(vec![
        (
            400,
            r#"{"error":{"message":"unsupported response_format parameter"}}"#.into(),
        ),
        (400, r#"{"error":{"message":"stream required"}}"#.into()),
        (200, sse),
    ])?;
    let (res, _) = f.run(&mock.url, vec![("Map001.txt", "原文です")], true)?;
    assert_eq!(res?, 1);
    let requests = mock.requests();
    assert_eq!(requests[0]["response_format"]["type"], "json_object");
    assert!(requests[1].get("response_format").is_none());
    assert_eq!(requests[1]["stream"], false);
    assert_eq!(requests[2]["stream"], true);
    assert_eq!(requests[2]["stream_options"]["include_usage"], true);
    assert_eq!(requests[2]["thinking"]["type"], "disabled");
    assert_eq!(f.summary()?["total_tokens"], 13);
    assert_eq!(f.summary()?["requests"], 3);
    Ok(())
}

#[test]
fn dictionary_excludes_defaults_and_merges_strict_csv_with_failed_chunk_retry() -> Result<()> {
    let mut f = Fixture::new()?;
    let a = "名詞".repeat(75);
    let b = "名詞".repeat(70) + "別";
    fs::write(
        f.modules.join("dict/default_database_dictionary.csv"),
        "原文,译文\n定型語,预填\n",
    )?;
    f.set_source(&json!({"Map001.txt":{
        "第1":row(&a,0,"A"),"第2":row(&b,1,"A"),"定型語":row("定型語",2,"A")}}))?;
    let mock = Mock::start(vec![
        (429, r#"{"error":{"message":"rate limit"}}"#.into()),
        completion("名詞,简名,,,,,,\n短行,坏\n超列,坏,,,,,,,多", "stop"),
        completion("名詞,完整名,,女,,勇敢,,描述", "stop"),
        completion("名詞,事物,地点,地点描述", "stop"),
        completion("名詞,事物,地点,地点描述", "stop"),
    ])?;
    let cfg = &mut f.config["world_dict_config"];
    cfg["provider"] = "openai".into();
    cfg["api_key"] = "local-fixture-only".into();
    cfg["api_url"] = mock.url.clone().into();
    cfg["model"] = "mock".into();
    cfg["character_prompt_template"] = "字符：{game_text}".into();
    cfg["entity_prompt_template"] = "实体：{game_text}".into();
    cfg["dict_pipeline"] = json!({"max_prompt_chars":256,"chunk_overlap_lines":0,"chunk_concurrency":1,
        "max_retries_per_chunk":0,"failed_chunk_retry_rounds":1});
    let project = Project::open(&f.paths)?;
    windy_backend::dictionary::generate(&project, &f.config, None, &f.modules)?;
    let req = mock.requests();
    assert_eq!(req.len(), 5);
    for r in &req {
        assert!(!r["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("定型語"))
    }
    let charfiles = windy_backend::dictionary::paths(&f.config, &f.paths.work, false)?;
    let rows = windy_backend::dictionary::load(&charfiles)?;
    assert_eq!(rows[0].len(), 1);
    assert_eq!(rows[0][0][0], "名詞");
    assert_eq!(rows[0][0][1], "完整名");
    assert_eq!(rows[1].len(), 1);
    Ok(())
}
