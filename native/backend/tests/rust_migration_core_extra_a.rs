//! Extra end-to-end tests of migration audit 02, 03, 05 and 06. No remote API.
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
use windy_backend::{
    api,
    project::Project,
    storage::{self, Paths},
};

struct Fixture {
    _root: tempfile::TempDir,
    paths: Paths,
    modules: PathBuf,
    cfg: Value,
}
impl Fixture {
    fn new(mv: bool) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let game = root.path().join("game");
        fs::create_dir_all(&game)?;
        if mv {
            fs::create_dir_all(game.join("data"))?;
            fs::write(game.join("data/MapInfos.json"), "[]")?;
            fs::create_dir_all(game.join("js"))?;
            fs::write(game.join("js/plugins.js"),"var $plugins=[{\"name\":\"LL_StandingPicture\",\"status\":true,\"parameters\":{}},{\"name\":\"LL_StandingPictureBattle\",\"status\":false,\"parameters\":{}}];")?;
        } else {
            fs::write(game.join("RPG_RT.lmt"), "synthetic engine marker")?;
        }
        let paths = Paths::new(root.path(), &game)?;
        let modules = root.path().join("modules");
        fs::create_dir_all(modules.join("dict"))?;
        let mut cfg = storage::defaults();
        let c = &mut cfg["translate_config"];
        c["api_key"] = "synthetic-loopback".into();
        c["model"] = "mock".into();
        c["concurrency"] = 1.into();
        c["batch_size"] = 32.into();
        c["request_timeout"] = 3.into();
        c["max_retries"] = 0.into();
        c["retry_failed_items_only"] = true.into();
        c["user_prompt_template"] = "{context_section}\n待翻译条目：\n{batch_text}".into();
        c["stream_mode"] = "disabled".into();
        Ok(Self {
            _root: root,
            paths,
            modules,
            cfg,
        })
    }
    fn source(&self, v: &Value) -> Result<()> {
        storage::save(&self.paths.source, v)
    }
    fn output(&self) -> Result<Value> {
        storage::object(&self.paths.output)
    }
    fn run(&mut self, mock: &Server, keys: &[(&str, &str)], full: bool) -> Result<usize> {
        self.cfg["translate_config"]["api_url"] = mock.url.clone().into();
        let p = Project::open(&self.paths)?;
        api::translate(
            &p,
            &self.cfg,
            &self.modules,
            keys.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            full,
            &AtomicBool::new(false),
            |_, _| {},
            &mut String::new(),
        )
    }
}
fn row(t: &str, marker: &str, speaker: &str, positions: &[usize]) -> Value {
    json!({"text_to_translate":t,"original_marker":marker,"speaker_id":speaker,"source_positions":positions})
}
fn prompt(r: &Value) -> &str {
    r["messages"][1]["content"].as_str().unwrap()
}
fn items(r: &Value) -> Vec<Value> {
    let tail = prompt(r).split("待翻译条目：\n").nth(1).unwrap();
    serde_json::Deserializer::from_str(tail)
        .into_iter::<Vec<Value>>()
        .next()
        .unwrap()
        .unwrap()
}
fn context(r: &Value) -> Value {
    let s = prompt(r).split_once("待翻译条目：\n").unwrap().0;
    let j = s.find('[').unwrap();
    serde_json::from_str(s[j..].trim()).unwrap()
}
fn respond(req: &Value, f: impl Fn(&Value) -> String) -> Value {
    json!({"translations":items(req).iter().map(|r|json!({"id":r["id"],"text":f(r)})).collect::<Vec<_>>()})
}

struct Server {
    url: String,
    stop: Arc<AtomicBool>,
    join: thread::JoinHandle<(Vec<Value>, usize)>,
}
impl Server {
    fn new(f: impl Fn(&Value) -> Value + Send + Sync + 'static, delay: u64) -> Result<Self> {
        let l = TcpListener::bind("127.0.0.1:0")?;
        l.set_nonblocking(true)?;
        let url = format!("http://{}", l.local_addr()?);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let f = Arc::new(f);
        let join = thread::spawn(move || {
            let reqs = Arc::new(Mutex::new(vec![]));
            let active = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let mut children = vec![];
            while !flag.load(Ordering::Acquire) {
                match l.accept() {
                    Ok((s, _)) => {
                        let (r, f, a, p) = (reqs.clone(), f.clone(), active.clone(), peak.clone());
                        children.push(thread::spawn(move||{
 let req=read_request(&s);r.lock().unwrap().push(req.clone());let n=a.fetch_add(1,Ordering::SeqCst)+1;p.fetch_max(n,Ordering::SeqCst);
 if delay>0{thread::sleep(Duration::from_millis(delay))}
 let body=json!({"id":"mock","model":"mock","choices":[{"message":{"content":f(&req).to_string()},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}});
 write_response(s,&body);a.fetch_sub(1,Ordering::SeqCst); }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            for t in children {
                t.join().unwrap();
            }
            let r = reqs.lock().unwrap().clone();
            (r, peak.load(Ordering::SeqCst))
        });
        Ok(Self { url, stop, join })
    }
    fn finish(self) -> (Vec<Value>, usize) {
        self.stop.store(true, Ordering::Release);
        self.join.join().unwrap()
    }
}
fn read_request(s: &TcpStream) -> Value {
    // Accept may inherit nonblocking mode on Windows; only the listener polls.
    s.set_nonblocking(false).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    let mut r = BufReader::new(s);
    let mut len = None;
    loop {
        let mut line = String::new();
        assert!(r.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                len = Some(v.trim().parse().unwrap())
            }
        }
    }
    let mut body = vec![0; len.unwrap()];
    r.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}
fn write_response(mut s: TcpStream, v: &Value) {
    let body = v.to_string();
    write!(&mut s,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
    s.flush().unwrap()
}

#[test]
fn audit02_exact_monster_faces_and_source_aliases() -> Result<()> {
    for lang in ["日本語", "日语", "ja-JP", "JAPANESE", "English"] {
        let mut f = Fixture::new(false)?;
        f.cfg["translate_config"]["source_language"] = lang.into();
        let monsters = "Database/Monsters.txt";
        let other = "Map001.txt";
        let face = "ヾ(ツ)ノ";
        let tick = "ノ(ω\u{60})ノ";
        let half = "ﾉ(ﾂ)ﾉ";
        let ascii = "ASCII";
        let number = "123";
        let dialogue = "これは台詞";
        f.source(&json!({monsters:{face:row(face,"Name","SYS",&[0]),tick:row(tick,"Name","SYS",&[1]),ascii:row(ascii,"Name","SYS",&[2]),number:row(number,"Name","SYS",&[3]),half:row("ノ(ツ)ノ","Name","SYS",&[4])},
     other:{face:row(face,"Name","P",&[0]),dialogue:row(dialogue,"Message","P",&[1])}}))?;
        let mock = Server::new(|r| respond(r, |_| "本地译文".into()), 0)?;
        let res = f.run(
            &mock,
            &[
                (monsters, face),
                (monsters, tick),
                (monsters, ascii),
                (monsters, number),
                (monsters, half),
                (other, face),
                (other, dialogue),
            ],
            true,
        );
        let (req, _) = mock.finish();
        assert_eq!(res?, 7);
        let actual = req
            .iter()
            .flat_map(items)
            .map(|r| r["text"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        if lang == "English" {
            assert_eq!(actual.len(), 7)
        } else {
            assert_eq!(actual, vec![face, dialogue], "source={lang}");
            let out = f.output()?;
            assert_eq!(out[monsters][face]["text"], face);
            assert_eq!(out[monsters][tick]["text"], tick);
            assert_eq!(out[monsters][ascii]["text"], ascii);
            assert_eq!(out[monsters][number]["text"], number);
            assert_eq!(out[monsters][half]["text"], half);
        }
    }
    Ok(())
}
#[test]
fn audit03_file_context_is_ordered_with_concurrency_and_single_resume() -> Result<()> {
    for conc in [1, 4] {
        let mut f = Fixture::new(false)?;
        f.cfg["translate_config"]["concurrency"] = conc.into();
        f.cfg["translate_config"]["batch_size"] = 1.into();
        f.cfg["translate_config"]["context_lines"] = 2.into();
        let mut source = json!({});
        let mut files = vec![];
        let mut data = vec![];
        for i in 1..=4 {
            let file = format!("Map{i:03}.txt");
            let face = format!("Face{i}");
            let k0 = format!("ことば{i}前");
            let gap = format!("ことば{i}間");
            let k1 = format!("ことば{i}後");
            let last = format!("ことば{i}末");
            // In insertion order deliberately unlike physical source_positions; k0
            // also occurs a second time after the requested entry.
            source[&file] = json!({k1.clone():row(&k1,"Message",&face,&[2]),k0.clone():row(&k0,"Name",&face,&[0,3]),last.clone():row(&last,"Message",&face,&[4]),gap.clone():row(&gap,"Choice",&face,&[1])});
            files.push(file);
            data.push((k0, gap, k1, last, face));
        }
        f.source(&source)?;
        let mock = Server::new(|r| respond(r, |_| "中文".into()), 100)?;
        let keys = files
            .iter()
            .zip(&data)
            .map(|(n, x)| (n.as_str(), x.2.as_str()))
            .collect::<Vec<_>>();
        let result = f.run(&mock, &keys, true);
        let (req, peak) = mock.finish();
        assert_eq!(result?, 4);
        assert_eq!(req.len(), 4);
        assert_eq!(peak, conc);
        for (k0, gap, k1, _last, face) in &data {
            let r = req.iter().find(|r| items(r)[0]["text"] == *k1).unwrap();
            assert_eq!(
                context(r),
                json!([{"before_id":1,"source":k0,"type":"Name","speaker":face},{"before_id":1,"source":gap,"type":"Choice","speaker":face}])
            );
        }
        let (k0, gap, k1, _, face) = &data[2];
        let mock = Server::new(|r| respond(r, |_| "重译".into()), 0)?;
        let result = f.run(&mock, &[(files[2].as_str(), k1.as_str())], false);
        let (req, _) = mock.finish();
        assert_eq!(result?, 1);
        assert_eq!(req.len(), 1);
        assert_eq!(
            context(&req[0]),
            json!([{"before_id":1,"source":k0,"type":"Name","speaker":face},{"before_id":1,"source":gap,"type":"Choice","speaker":face}])
        );
    }
    Ok(())
}
#[test]
fn audit05_auto_rejects_residue_and_accepts_japanese_target_and_clean_prefix() -> Result<()> {
    for (target, responses, expected) in [
        (
            "简体中文",
            vec![
                "未訳です",
                "中文\u{e100}",
                "中文[FACE:角色]后续",
                "[MARKER:Message] 中文",
                "7. 中文",
                "中文・—",
            ],
            vec![false, false, false, true, true, true],
        ),
        (
            "ja-JP",
            vec![
                "訳したです",
                "中文\u{e100}",
                "中文[FACE:角色]后续",
                "[MARKER:Message] 訳した",
                "7. 中文",
                "訳したです",
            ],
            vec![true, false, false, true, true, true],
        ),
    ] {
        let mut f = Fixture::new(false)?;
        f.cfg["translate_config"]["target_language"] = target.into();
        let keys_vec = (0..6)
            .map(|i| format!("元の文章{i}です"))
            .collect::<Vec<_>>();
        let mut source = json!({});
        for (i, k) in keys_vec.iter().enumerate() {
            source["Map001.txt"][k] = row(k, "Message", "A", &[i])
        }
        f.source(&source)?;
        let replies = responses.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mock = Server::new(
            move |r| {
                respond(r, |i| {
                    let t = i["text"].as_str().unwrap();
                    let index = t
                        .chars()
                        .find(|c| c.is_ascii_digit())
                        .unwrap()
                        .to_digit(10)
                        .unwrap() as usize;
                    replies[index].clone()
                })
            },
            0,
        )?;
        let ks = keys_vec
            .iter()
            .map(|k| ("Map001.txt", k.as_str()))
            .collect::<Vec<_>>();
        let _ = f.run(&mock, &ks, true);
        let (req, _) = mock.finish();
        assert!(!req.is_empty());
        let out = f.output()?;
        for (i, key) in keys_vec.iter().enumerate() {
            assert_eq!(
                out["Map001.txt"][key]["status"] == "success",
                expected[i],
                "target {target}, response {}",
                responses[i]
            );
        }
        assert_eq!(
            out["Map001.txt"][&keys_vec[3]]["text"],
            responses[3].split_once("] ").unwrap().1
        );
        assert_eq!(out["Map001.txt"][&keys_vec[4]]["text"], "中文");
    }
    Ok(())
}
#[test]
fn audit06_real_control_edges_adjacent_custom_plugins_and_padding() -> Result<()> {
    for bad in [false, true] {
        let mut f = Fixture::new(true)?;
        let src =
            "\\F[顔][2]\\M[右]「原文」\\C[3][表示]\\!　\n\\CustomPlugin[入れ子[1]][次]続き\\^　\n";
        f.source(&json!({"Map001.txt":{src:row(src,"Message","Face",&[0])}}))?;
        let mock = Server::new(
            move |r| {
                respond(r, |v| {
                    let t = v["text"]
                        .as_str()
                        .or_else(|| v["lines"].as_array()?.first()?.as_str())
                        .unwrap();
                    if bad {
                        t.replace("[[C0]]", "中文[[C0]]")
                            .replace("原文", "译文")
                            .replace("表示", "显示")
                            .replace("続き", "续文")
                    } else {
                        t.trim_end_matches(['\n', '　'])
                            .replace("原文", "译文")
                            .replace("表示", "显示")
                            .replace("続き", "续文")
                            .replace("]]　\n", "]]\n")
                    }
                })
            },
            0,
        )?;
        let res = f.run(&mock, &[("Map001.txt", src)], true);
        let (req, _) = mock.finish();
        let r = items(&req[0]);
        let first = &r[0];
        assert_eq!(
            first["text"],
            "[[C0]]「原文」[[C1]][表示][[C2]]　\n[[C3]]続き[[C4]]　\n"
        );
        assert_eq!(
            first["control_edges"],
            json!([{"line":1,"start":"[[C0]]","end":"[[C2]]"},{"line":2,"end":"[[C4]]"}])
        );
        assert_eq!(first["line_count"], 3);
        let out = f.output()?;
        if bad {
            assert_ne!(out["Map001.txt"][src]["status"], "success");
        } else {
            assert_eq!(res?, 1);
            assert_eq!(out["Map001.txt"][src]["text"],"\\F[顔][2]\\M[右]「译文」\\C[3][显示]\\!　\n\\CustomPlugin[入れ子[1]][次]续文\\^　\n");
        }
    }
    Ok(())
}
