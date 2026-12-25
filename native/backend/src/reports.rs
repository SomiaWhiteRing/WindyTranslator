//! Bounded, opt-out diagnostics. Only code-defined classifications may leave
//! this module. Network I/O is confined to one background worker and never
//! consumes game text, exceptions, paths, transport logs, or API credentials.
use super::*;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    hash::{BuildHasher, Hasher, RandomState},
    sync::{Condvar, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const LIMIT: usize = 32;
const WINDOW: u64 = 600;
const MAX_COUNT: u64 = 1_000_000;
const MAX_QUEUE_BYTES: u64 = 128 * 1024;
const QUEUE_SCHEMA: u32 = 2;
const ROUTE: &str = "/api/tools/windy-translator/error-reports";
const SITE: &str = "https://viprpg.org";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone)]
enum Clock {
    Wall,
    #[cfg(test)]
    Manual(Arc<std::sync::atomic::AtomicU64>),
}
impl Clock {
    fn now(&self) -> u64 {
        match self {
            Self::Wall => now(),
            #[cfg(test)]
            Self::Manual(t) => t.load(Ordering::Relaxed),
        }
    }
}

// Build IDs and versions are public package identities, never arbitrary
// metadata, install paths, host IDs, user-provided model or endpoint names.
fn public_version(s: &str) -> bool {
    let fields = s.split('.').collect::<Vec<_>>();
    fields.len() == 3
        && fields[0].len() == 4
        && (1..=2).contains(&fields[1].len())
        && (1..=8).contains(&fields[2].len())
        && fields.iter().all(|s| s.bytes().all(|b| b.is_ascii_digit()))
        && fields[1].parse::<u8>().is_ok_and(|m| (1..=12).contains(&m))
        && !fields[2].starts_with('0')
}
fn public_build(s: &str) -> bool {
    let mut fields = s.split(':');
    if fields.next() != Some("windy") {
        return false;
    }
    let Some(commit) = fields.next() else {
        return false;
    };
    let Some(run) = fields.next() else {
        return false;
    };
    let Some((a, b)) = run.split_once('.') else {
        return false;
    };
    commit.len() == 40
        && commit.bytes().all(|b| b.is_ascii_hexdigit())
        && [a, b]
            .iter()
            .all(|s| (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
        && fields.next().is_none()
}
fn public_id(version: &str, build: &str) -> (String, String) {
    if public_version(version) && public_build(build) {
        (version.to_owned(), build.to_owned())
    } else {
        (String::new(), String::new())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    id: String,
    kind: String,
    version: String,
    build: String,
    task: String,
    rule: String,
    captured_at: u64,
    count: u64,
    acknowledged: u64,
    window_end: u64,
    failures: u32,
    next_sample: u64,
}
impl Sample {
    fn envelope(&self) -> Value {
        json!({"schema":1,"id":self.id,"kind":self.kind,"version":self.version,"build":self.build,
          "evidence":{"task":self.task,"reason":self.rule,"platform":std::env::consts::OS,"capturedAt":self.captured_at},
          "occurrences":self.count})
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Queue {
    schema: u32,
    due: u64,
    rows: Vec<Sample>,
}
impl Default for Queue {
    fn default() -> Self {
        Self {
            schema: QUEUE_SCHEMA,
            due: 0,
            rows: Vec::new(),
        }
    }
}
struct State {
    enabled: bool,
    closed: bool,
    generation: u64,
    queue: Queue,
    storage_ok: bool,
}
#[derive(Clone, Copy)]
enum Endpoint {
    #[cfg(not(test))]
    Production,
    #[cfg(test)]
    Loopback(std::net::SocketAddr),
}
impl Endpoint {
    fn url(self) -> Result<String> {
        match self {
            #[cfg(not(test))]
            Self::Production => Ok(format!("{SITE}{ROUTE}")),
            #[cfg(test)]
            Self::Loopback(addr) => {
                ensure!(addr.ip().is_loopback(), "test receiver must be loopback");
                Ok(format!("http://{addr}{ROUTE}"))
            }
        }
    }
}
fn app_endpoint(version: &str, build: &str) -> Option<Endpoint> {
    // Tests and stdio/headless use do not make real network requests. A
    // source checkout without its public release identity is local-only.
    if !public_version(version)
        || !public_build(build)
        || std::env::args_os().any(|s| s == "--stdio" || s == "--no-real-network")
        || std::env::var_os("WINDY_NO_REAL_NETWORK").is_some()
        || std::env::var_os("WINDY_SKIP_UPDATE_CHECK").is_some()
    {
        return None;
    }
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        Some(Endpoint::Production)
    }
}
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    path: PathBuf,
    version: String,
    build: String,
    endpoint: Option<Endpoint>,
    clock: Clock,
    preference: Option<PathBuf>,
}
// Linux flock ownership survives a dup/fork until every inherited fd is
// closed. Explicitly release our lease after Reporter invalidates its state;
// unrelated inherited descriptors must not cause a false "already running".
struct ReportLease(File);
impl Drop for ReportLease {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            let _ = self.0.unlock();
        }
    }
}
pub(crate) struct Reporter {
    shared: Arc<Shared>,
    // Prevent two application instances from overwriting the queue or
    // sending concurrently. The worker never owns this filesystem lease.
    _lease: Option<ReportLease>,
}

fn classify(error: &str) -> &'static str {
    // Classification does not persist, hash, or serialize the error itself.
    let mut end = error.len().min(16 * 1024);
    while !error.is_char_boundary(end) {
        end -= 1;
    }
    let error = &error[..end];
    let lower = error.to_ascii_lowercase();
    if lower.contains("quota") || error.contains("额度") {
        "quota"
    } else if error.contains("假名") {
        "residual-kana"
    } else if [
        "行首",
        "行尾",
        "开头",
        "结尾",
        "位置改变",
        "移动到了其他行",
        "结构控制码位置",
    ]
    .iter()
    .any(|r| error.contains(r))
    {
        "control-position"
    } else if error.contains("控制") || error.contains("标记") {
        "control-token"
    } else if error.contains("行数") {
        "line-count"
    } else if error.contains("JSON") || error.contains("缺少完整译文") || error.contains("缺少该条")
    {
        "invalid-response"
    } else if error.contains("拒绝回答") || lower.contains("refusal") {
        "refusal"
    } else if error.contains("思考耗尽") || error.contains("思考连续耗尽") {
        "reasoning-budget"
    } else if error.contains("编码") {
        "encoding"
    } else if error.contains("权限") || lower.contains("permission") {
        "permission"
    } else if lower.contains("http") || error.contains("接口") {
        "interface"
    } else if error.contains("原文") || error.contains("工程") || error.contains("数据") {
        "data"
    } else if error.contains("文件") || lower.contains("file") {
        "file"
    } else {
        "failure"
    }
}
fn task(name: &str) -> &'static str {
    match name {
        "initialize" => "initialize",
        "export" => "export",
        "create_json" => "create_json",
        "translate" | "resume" => "translate",
        "generate_dictionary" => "generate_dictionary",
        "release_json" => "release_json",
        "rename" => "rename",
        "import" => "import",
        "supplement" => "supplement",
        "easy_flow" => "easy_flow",
        "tool" => "tool",
        "submit" => "submit",
        _ => "task",
    }
}
const RULES: &[&str] = &[
    "quota",
    "interface",
    "residual-kana",
    "control-token",
    "control-position",
    "line-count",
    "invalid-response",
    "reasoning-budget",
    "refusal",
    "encoding",
    "permission",
    "data",
    "file",
    "failure",
];
fn sanitize_loaded(queue: &mut Queue, time: u64) {
    if queue.schema != QUEUE_SCHEMA {
        *queue = Queue::default();
        return;
    }
    queue.due = queue.due.min(time.saturating_add(86400));
    let mut ids = std::collections::HashSet::new();
    queue.rows.retain_mut(|r| {
        let valid = r.kind
            == (if r.task == "tool" {
                "tool-failure"
            } else {
                "task-failure"
            })
            && task(&r.task) == r.task
            && RULES.contains(&r.rule.as_str())
            && r.id.len() == 32
            && r.id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            && public_version(&r.version)
            && public_build(&r.build)
            && r.captured_at % WINDOW == 0
            && r.window_end == r.captured_at.saturating_add(WINDOW)
            && r.captured_at <= time.saturating_add(WINDOW)
            && r.count > 0
            && r.count <= MAX_COUNT
            && r.acknowledged <= r.count
            && (r.window_end > time || r.count > r.acknowledged)
            && ids.insert(r.id.clone());
        r.next_sample = r.next_sample.min(time.saturating_add(86400));
        r.failures = r.failures.min(32);
        valid
    });
    queue.rows.truncate(LIMIT);
}
fn new_id() -> String {
    // Each aggregation bucket has an independent random ID, unlike a hash of
    // its class/window which would collide between installations. No machine
    // identity, path, or user data participates.
    let words = (0..2)
        .map(|i| {
            let mut h = RandomState::new().build_hasher();
            h.write_usize(i);
            h.finish()
        })
        .collect::<Vec<_>>();
    format!("{:016x}{:016x}", words[0], words[1])
}
fn take_lease(path: &Path) -> Option<ReportLease> {
    fs::create_dir_all(path.parent()?).ok()?;
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .ok()?;
    f.try_lock().ok()?;
    Some(ReportLease(f))
}
fn load_queue(path: &Path, time: u64) -> Queue {
    let mut queue: Queue = fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file() && m.len() <= MAX_QUEUE_BYTES)
        .and_then(|_| fs::read(path).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    sanitize_loaded(&mut queue, time);
    queue
}
#[derive(Deserialize)]
struct ReportPreference {
    report_error_logs: Option<bool>,
}
fn externally_disabled(path: &Path) -> bool {
    match File::open(path) {
        Ok(file) => {
            // Parse just the boolean preference. Never retain or serialize any
            // other configuration field, especially credentials.
            if file.metadata().map_or(true, |m| m.len() > 8 * 1024 * 1024) {
                return true;
            }
            use std::io::BufRead;
            let mut reader = std::io::BufReader::new(file);
            match reader.fill_buf() {
                Ok(buf) if buf.starts_with(b"\xef\xbb\xbf") => reader.consume(3),
                Ok(_) => {}
                Err(_) => return true,
            }
            serde_json::from_reader::<_, ReportPreference>(reader)
                .map_or(true, |p| p.report_error_logs == Some(false))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}
impl Shared {
    // Called while holding the state mutex, preventing stale on-disk snapshots
    // racing a disable or close. At most 32 small classified records are saved.
    fn persist(&self, s: &mut State) -> bool {
        let ok = save(&self.path, &s.queue).is_ok();
        s.storage_ok = ok;
        ok
    }
    fn sync_opt_out(&self, s: &mut State) {
        // Another application instance can persist the common preference even
        // when it cannot obtain this queue's exclusive lease. Observe opt-out
        // before any new capture or upload; an unreadable preference is safe-off.
        if s.enabled && self.preference.as_deref().is_some_and(externally_disabled) {
            s.enabled = false;
            s.generation = s.generation.wrapping_add(1);
            s.queue = Queue::default();
            self.persist(s);
            self.wake.notify_all();
        }
    }
}
impl Reporter {
    pub(crate) fn for_app(root: &Path, cfg: &Value, valid: bool) -> Self {
        let metadata = object(&root.join("_internal/build-info.json")).unwrap_or_default();
        let (version, build) =
            public_id(s(&metadata["version"]), s(&metadata["applicationBuildId"]));
        let endpoint = app_endpoint(&version, &build);
        Self::new(
            root.join("logs/windy-errors-v2.json"),
            version,
            build,
            valid && cfg["report_error_logs"] != false,
            endpoint,
            Clock::Wall,
            Some(root.join("app_config.json")),
        )
    }
    fn new(
        path: PathBuf,
        version: String,
        build: String,
        enabled: bool,
        endpoint: Option<Endpoint>,
        clock: Clock,
        preference: Option<PathBuf>,
    ) -> Self {
        let lease = take_lease(&path);
        let mut queue = if lease.is_some() && enabled {
            load_queue(&path, clock.now())
        } else {
            Queue::default()
        };
        // Do not send locally-created development samples after upgrade.
        if endpoint.is_some() && (!public_version(&version) || !public_build(&build)) {
            queue = Queue::default()
        }
        let has_lease = lease.is_some();
        let effective = enabled && has_lease;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                enabled: effective,
                closed: false,
                generation: 0,
                queue,
                storage_ok: false,
            }),
            wake: Condvar::new(),
            path,
            version,
            build,
            endpoint,
            clock,
            preference,
        });
        if has_lease {
            let mut state = shared.state.lock().unwrap();
            shared.persist(&mut state);
        }
        if has_lease && shared.endpoint.is_some() {
            let worker = shared.clone();
            let _ = std::thread::Builder::new()
                .name("windy-error-reports".into())
                .spawn(move || send_loop(worker));
        }
        Self {
            shared,
            _lease: lease,
        }
    }
    pub(crate) fn set_enabled(&mut self, enabled: bool) -> Result<()> {
        let mut state = self.shared.state.lock().unwrap();
        if !enabled {
            state.enabled = false;
            state.generation = state.generation.wrapping_add(1);
            state.queue = Queue::default();
            self.shared.wake.notify_all();
            // If the queue lock belongs to another instance, this instance
            // cannot touch its data. It was already unable to send.
            if self._lease.is_none() {
                bail!("错误报告队列由其他程序实例占用")
            }
            ensure!(self.shared.persist(&mut state), "无法清空本地错误报告队列");
        } else {
            ensure!(self._lease.is_some(), "错误报告队列由其他程序实例占用");
            // Failed opt-out persistence must not silently resurrect reports.
            if !self.shared.persist(&mut state) {
                state.enabled = false;
                state.generation = state.generation.wrapping_add(1);
                bail!("无法保存错误报告队列，上报保持禁用")
            }
            if !state.enabled {
                state.generation = state.generation.wrapping_add(1);
            }
            state.enabled = true;
            self.shared.wake.notify_all();
        }
        Ok(())
    }
    pub(crate) fn capture(&mut self, name: &str, error: &str) {
        let mut state = self.shared.state.lock().unwrap();
        self.shared.sync_opt_out(&mut state);
        if !state.enabled || state.closed {
            return;
        }
        let t = self.shared.clock.now();
        let window = (t / WINDOW) * WINDOW;
        state
            .queue
            .rows
            .retain(|r| r.window_end > t || r.count > r.acknowledged);
        let task = task(name);
        let kind = if task == "tool" {
            "tool-failure"
        } else {
            "task-failure"
        };
        let rule = classify(error);
        if let Some(r) = state.queue.rows.iter_mut().find(|r| {
            r.kind == kind
                && r.task == task
                && r.rule == rule
                && r.version == self.shared.version
                && r.build == self.shared.build
                && r.captured_at == window
        }) {
            r.count = (r.count + 1).min(MAX_COUNT)
        } else if state.queue.rows.len() < LIMIT {
            state.queue.rows.push(Sample {
                id: new_id(),
                kind: kind.into(),
                version: self.shared.version.clone(),
                build: self.shared.build.clone(),
                task: task.into(),
                rule: rule.into(),
                captured_at: window,
                count: 1,
                acknowledged: 0,
                window_end: window.saturating_add(WINDOW),
                failures: 0,
                next_sample: 0,
            })
        }
        self.shared.persist(&mut state);
        self.shared.wake.notify_all();
    }
}
impl Drop for Reporter {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap();
        state.closed = true;
        state.generation = state.generation.wrapping_add(1);
        self.shared.wake.notify_all();
        // Pending work has already been persisted. Never wait on an in-flight
        // socket when closing a UI. Late responses cannot alter this queue.
    }
}
struct Ticket {
    generation: u64,
    sample: Sample,
    delay: u64,
}
fn prepare(s: &mut State, t: u64) -> Option<Ticket> {
    if !s.enabled || s.closed || !s.storage_ok || s.queue.due > t {
        return None;
    }
    s.queue
        .rows
        .retain(|r| r.window_end > t || r.count > r.acknowledged);
    let row = s
        .queue
        .rows
        .iter_mut()
        .filter(|r| r.count > r.acknowledged && r.next_sample <= t)
        .min_by_key(|r| (r.failures, r.captured_at))?;
    let delay = (30u64 << row.failures.min(7)).min(3600);
    row.failures = row.failures.saturating_add(1).min(32);
    row.next_sample = t.saturating_add(delay);
    s.queue.due = t.saturating_add(delay);
    Some(Ticket {
        generation: s.generation,
        sample: row.clone(),
        delay,
    })
}
fn can_send(shared: &Shared, generation: u64) -> bool {
    let mut state = shared.state.lock().unwrap();
    shared.sync_opt_out(&mut state);
    // The last lock-held consent check reserves this request as in-flight.
    // Bytes from an already-reserved socket operation cannot be recalled.
    state.enabled && !state.closed && state.storage_ok && state.generation == generation
}
struct Response {
    status: u16,
    retry_after: u64,
}
fn retry_after(value: &str, time: u64) -> u64 {
    value
        .trim()
        .parse::<u64>()
        .ok()
        .or_else(|| {
            chrono::DateTime::parse_from_rfc2822(value)
                .ok()
                .map(|date| {
                    u64::try_from(date.timestamp())
                        .unwrap_or(0)
                        .saturating_sub(time)
                })
        })
        .unwrap_or(0)
        .min(86400)
}
fn send(endpoint: Endpoint, ticket: &Ticket, time: u64) -> Result<Response> {
    // The URL comes exclusively from the private endpoint enum, never from
    // configuration or a diagnostic. Do not follow redirects, even same-site.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_global(Some(Duration::from_secs(12)))
        .max_redirects(0)
        .proxy(None)
        .build()
        .into();
    let res = agent
        .post(endpoint.url()?)
        .config()
        .http_status_as_error(false)
        .build()
        .header("User-Agent", "WindyTranslator-Reports/1")
        .send_json(&ticket.sample.envelope())?;
    let status = res.status().as_u16();
    let retry_after = if matches!(status, 429 | 503) {
        res.headers()
            .get("Retry-After")
            .and_then(|h| h.to_str().ok())
            .map(|s| retry_after(s, time))
            .unwrap_or(0)
    } else {
        0
    };
    Ok(Response {
        status,
        retry_after,
    })
}
fn settle(s: &mut State, ticket: &Ticket, response: Result<Response>, t: u64) {
    if !s.enabled || s.closed || s.generation != ticket.generation {
        return;
    }
    let Some(row) = s.queue.rows.iter_mut().find(|r| r.id == ticket.sample.id) else {
        return;
    };
    match response {
        Ok(Response { status: 204, .. }) => {
            // Do not acknowledge occurrences recorded while this request was
            // in flight. The server expects a cumulative occurrence count.
            row.acknowledged = row.acknowledged.max(ticket.sample.count).min(row.count);
            row.failures = 0;
            row.next_sample = row.window_end;
            s.queue.due = t.saturating_add(15);
        }
        Ok(Response {
            status: 400 | 413 | 415 | 422,
            ..
        }) => {
            // Legacy receiver explicitly rejects permanently invalid samples.
            // Drop only that rejected row, never count it as acknowledged.
            let id = row.id.clone();
            s.queue.rows.retain(|r| r.id != id);
            s.queue.due = t.saturating_add(ticket.delay);
        }
        other => {
            let server_delay = other.ok().map(|r| r.retry_after).unwrap_or(0);
            let delay = ticket.delay.max(server_delay);
            row.next_sample = t.saturating_add(delay);
            s.queue.due = t.saturating_add(delay);
        }
    }
}
fn send_loop(shared: Arc<Shared>) {
    let Some(endpoint) = shared.endpoint else {
        return;
    };
    loop {
        let ticket = {
            let mut state = shared.state.lock().unwrap();
            if state.closed {
                return;
            }
            shared.sync_opt_out(&mut state);
            let t = shared.clock.now();
            if !state.storage_ok && state.enabled {
                shared.persist(&mut state);
            }
            if let Some(ticket) = prepare(&mut state, t) {
                if shared.persist(&mut state) {
                    Some(ticket)
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(ticket) = ticket {
            // No new request is initiated under an obsolete consent epoch.
            // A request that was already initiated cannot be unsent.
            if can_send(&shared, ticket.generation) {
                let response = send(endpoint, &ticket, shared.clock.now());
                let mut state = shared.state.lock().unwrap();
                if !state.closed {
                    shared.sync_opt_out(&mut state);
                }
                if state.enabled && !state.closed && state.generation == ticket.generation {
                    settle(&mut state, &ticket, response, shared.clock.now());
                    shared.persist(&mut state);
                }
            }
            continue;
        }
        let state = shared.state.lock().unwrap();
        if state.closed {
            return;
        }
        // Re-check after acquiring the wait lock so a capture between the
        // previous search and this wait cannot lose its wake.
        let t = shared.clock.now();
        let ready = state.enabled
            && state.storage_ok
            && state.queue.due <= t
            && state
                .queue
                .rows
                .iter()
                .any(|r| r.count > r.acknowledged && r.next_sample <= t);
        if ready {
            continue;
        }
        let due = state
            .queue
            .rows
            .iter()
            .filter(|r| r.count > r.acknowledged)
            .map(|r| r.next_sample.max(state.queue.due))
            .min();
        let delay = if state.enabled {
            due.map(|d| d.saturating_sub(t).clamp(1, 60)).unwrap_or(60)
        } else {
            3600
        };
        let _ = shared
            .wake
            .wait_timeout(state, Duration::from_secs(delay))
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{SocketAddr, TcpListener},
        sync::{atomic::AtomicU64, mpsc},
        thread,
        time::{Duration, Instant},
    };
    const VERSION: &str = "2026.12.5";
    const BUILD: &str = "windy:0123456789abcdef0123456789abcdef01234567:12345.1";
    fn clock() -> (Arc<AtomicU64>, Clock) {
        let t = Arc::new(AtomicU64::new(6000));
        (t.clone(), Clock::Manual(t))
    }
    fn open(p: &Path, enabled: bool, endpoint: Option<Endpoint>, clock: Clock) -> Reporter {
        Reporter::new(
            p.into(),
            VERSION.into(),
            BUILD.into(),
            enabled,
            endpoint,
            clock,
            None,
        )
    }
    fn advance(r: &Reporter, t: &AtomicU64, now: u64) {
        t.store(now, Ordering::Relaxed);
        r.shared.wake.notify_all()
    }
    #[track_caller]
    fn until(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(4);
        while !predicate() {
            assert!(Instant::now() < deadline, "condition not reached");
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn stats(r: &Reporter) -> Vec<(String, u64, u64, u64)> {
        r.shared
            .state
            .lock()
            .unwrap()
            .queue
            .rows
            .iter()
            .map(|s| (s.id.clone(), s.count, s.acknowledged, s.next_sample))
            .collect()
    }
    fn disk(p: &Path) -> Queue {
        serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
    }
    struct Reply {
        status: u16,
        header: String,
        gate: Option<mpsc::Receiver<()>>,
    }
    impl Reply {
        fn status(status: u16) -> Self {
            Self {
                status,
                header: String::new(),
                gate: None,
            }
        }
    }
    struct Receiver {
        addr: SocketAddr,
        requests: mpsc::Receiver<(String, Value)>,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }
    impl Receiver {
        fn start(replies: Vec<Reply>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, requests) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let cancelled = stop.clone();
            let thread = thread::spawn(move || {
                for reply in replies {
                    let mut stream = loop {
                        if cancelled.load(Ordering::Relaxed) {
                            return;
                        }
                        match listener.accept() {
                            Ok((s, _)) => break s,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(4))
                            }
                            Err(e) => panic!("{e}"),
                        }
                    };
                    // Winsock accepted sockets can inherit nonblocking mode.
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let mut reader = BufReader::new(&mut stream);
                    let mut request = String::new();
                    reader.read_line(&mut request).unwrap();
                    let mut size = None;
                    loop {
                        let mut line = String::new();
                        assert!(reader.read_line(&mut line).unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("Content-Length") {
                                size = Some(v.trim().parse::<usize>().unwrap())
                            }
                        }
                    }
                    let mut bytes = vec![0; size.unwrap()];
                    reader.read_exact(&mut bytes).unwrap();
                    let payload = serde_json::from_slice(&bytes).unwrap();
                    drop(reader);
                    tx.send((request, payload)).unwrap();
                    if let Some(gate) = reply.gate {
                        while gate.recv_timeout(Duration::from_millis(10)).is_err() {
                            if cancelled.load(Ordering::Relaxed) {
                                return;
                            }
                        }
                    }
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {} Synthetic\r\n{}Content-Length: 0\r\nConnection: close\r\n\r\n",
                        reply.status, reply.header
                    );
                    let _ = stream.flush();
                }
                while !cancelled.load(Ordering::Relaxed) {
                    // Assert no additional requests beyond the planned set.
                    match listener.accept() {
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(4))
                        }
                        Ok(_) => panic!("unexpected request"),
                        Err(e) => panic!("{e}"),
                    }
                }
            });
            Self {
                addr,
                requests,
                stop,
                thread: Some(thread),
            }
        }
        fn endpoint(&self) -> Endpoint {
            Endpoint::Loopback(self.addr)
        }
        fn next(&self) -> Value {
            let (request, body) = self.requests.recv_timeout(Duration::from_secs(4)).unwrap();
            assert_eq!(request.trim_end(), format!("POST {ROUTE} HTTP/1.1"));
            body
        }
        fn quiet(&self) {
            assert!(self
                .requests
                .recv_timeout(Duration::from_millis(60))
                .is_err())
        }
    }
    impl Drop for Receiver {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                t.join().unwrap()
            }
        }
    }

    #[test]
    fn reports_loopback_204_dedupe_count_redaction_and_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (time, c) = clock();
        {
            let mut r = open(&p, true, None, c.clone());
            let suspicious = r#"接口 HTTP C:\Users\Private\game\secret.txt /home/private api_key=sk-secret-password Bearer super-secret https://user:pass@example.com/?token=hidden 游戏正文 prompt model-response"#;
            r.capture("import", suspicious);
            r.capture("import", suspicious);
            assert_eq!(stats(&r)[0].1, 2);
        }
        let mock = Receiver::start(vec![Reply::status(204), Reply::status(204)]);
        let mut r = open(&p, true, Some(mock.endpoint()), c.clone());
        let first = mock.next();
        let raw = first.to_string();
        for forbidden in [
            "Private",
            "sk-secret",
            "Bearer",
            "super-secret",
            "example.com",
            "hidden",
            "password",
            "游戏正文",
            "prompt",
            "model-response",
        ] {
            assert!(!raw.contains(forbidden), "{raw}")
        }
        assert_eq!(first["occurrences"], 2);
        assert_eq!(first["evidence"]["task"], "import");
        assert_eq!(first["evidence"]["reason"], "interface");
        assert_eq!(first["version"], VERSION);
        assert_eq!(first["build"], BUILD);
        assert_eq!(first.as_object().unwrap().len(), 7);
        assert_eq!(first["evidence"].as_object().unwrap().len(), 4);
        until(|| stats(&r)[0].2 == 2);
        r.capture("import", "HTTP");
        mock.quiet();
        advance(&r, &time, 6600);
        let second = mock.next();
        assert_eq!(first["id"], second["id"]);
        assert_eq!(second["occurrences"], 3);
        until(|| stats(&r)[0].2 == 3 || disk(&p).rows.is_empty());
    }
    #[test]
    fn reports_500_and_429_retry_after_preserve_pending_through_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (time, c) = clock();
        let mock = Receiver::start(vec![
            Reply::status(500),
            Reply {
                status: 429,
                header: "Retry-After: 120\r\n".into(),
                gate: None,
            },
            Reply::status(204),
        ]);
        let mut r = open(&p, true, Some(mock.endpoint()), c.clone());
        r.capture("export", "file missing");
        let first = mock.next();
        until(|| disk(&p).due == 6030);
        assert_eq!(disk(&p).rows[0].acknowledged, 0);
        drop(r);
        let r = open(&p, true, Some(mock.endpoint()), c.clone());
        mock.quiet();
        advance(&r, &time, 6029);
        mock.quiet();
        advance(&r, &time, 6030);
        let second = mock.next();
        assert_eq!(first["id"], second["id"]);
        until(|| disk(&p).due == 6150);
        assert_eq!(disk(&p).rows[0].acknowledged, 0);
        advance(&r, &time, 6149);
        mock.quiet();
        advance(&r, &time, 6150);
        let third = mock.next();
        assert_eq!(first["id"], third["id"]);
        until(|| stats(&r)[0].2 == 1);
    }
    #[test]
    fn reports_refuse_redirect_and_drop_only_permanently_rejected_sample() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (time, c) = clock();
        let destination = TcpListener::bind("127.0.0.1:0").unwrap();
        destination.set_nonblocking(true).unwrap();
        let redirect = Reply {
            status: 302,
            header: format!(
                "Location: http://{}/wrong\r\n",
                destination.local_addr().unwrap()
            ),
            gate: None,
        };
        let mock = Receiver::start(vec![redirect, Reply::status(422), Reply::status(204)]);
        {
            let mut r = open(&p, true, None, c.clone());
            r.capture("import", "HTTP");
            r.capture("export", "file missing");
        }
        let r = open(&p, true, Some(mock.endpoint()), c.clone());
        let first = mock.next();
        until(|| disk(&p).due == 6030);
        thread::sleep(Duration::from_millis(30));
        assert!(destination.accept().is_err());
        assert_eq!(disk(&p).rows.iter().map(|r| r.acknowledged).sum::<u64>(), 0);
        advance(&r, &time, 6030);
        // Fair scheduling may choose the other pending row, so a permanent
        // reject is bound to the exact ticket, not a row index.
        let rejected = mock.next();
        until(|| disk(&p).rows.len() == 1);
        assert!(disk(&p)
            .rows
            .iter()
            .all(|r| r.id != rejected["id"].as_str().unwrap()));
        let due = disk(&p).due;
        advance(&r, &time, due);
        let survivor = mock.next();
        assert_ne!(rejected["id"], survivor["id"]);
        assert_eq!(first["id"], survivor["id"]);
        until(|| stats(&r)[0].2 == 1);
    }
    #[test]
    fn reports_disable_inflight_clear_and_reopen_ignore_old_ack() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (_time, c) = clock();
        let (release, gate) = mpsc::channel();
        let mock = Receiver::start(vec![
            Reply {
                status: 204,
                header: String::new(),
                gate: Some(gate),
            },
            Reply::status(204),
        ]);
        let mut r = open(&p, true, Some(mock.endpoint()), c);
        r.capture("import", "HTTP");
        let old = mock.next();
        let started = Instant::now();
        r.set_enabled(false).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "opt-out must not await network"
        );
        assert!(disk(&p).rows.is_empty());
        r.capture("export", "file");
        assert!(disk(&p).rows.is_empty());
        r.set_enabled(true).unwrap();
        r.capture("export", "file");
        assert_eq!(disk(&p).rows.len(), 1);
        assert_ne!(old["id"].as_str().unwrap(), disk(&p).rows[0].id);
        release.send(()).unwrap();
        let next = mock.next();
        assert_ne!(old["id"], next["id"]);
        assert_eq!(next["evidence"]["task"], "export");
        until(|| stats(&r)[0].2 == 1);
    }
    #[test]
    fn reports_close_inflight_does_not_block_or_ack_restarted_queue() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (time, c) = clock();
        let (release, gate) = mpsc::channel();
        let mock = Receiver::start(vec![
            Reply {
                status: 204,
                header: String::new(),
                gate: Some(gate),
            },
            Reply::status(204),
        ]);
        let mut r = open(&p, true, Some(mock.endpoint()), c.clone());
        r.capture("export", "file");
        let first = mock.next();
        let started = Instant::now();
        drop(r);
        assert!(started.elapsed() < Duration::from_secs(1));
        let r = open(&p, true, Some(mock.endpoint()), c);
        assert!(r._lease.is_some());
        release.send(()).unwrap();
        mock.quiet();
        assert_eq!(disk(&p).rows[0].acknowledged, 0);
        advance(&r, &time, 6030);
        let again = mock.next();
        assert_eq!(first["id"], again["id"]);
        until(|| stats(&r)[0].2 == 1);
    }
    #[test]
    fn reports_cap_independent_ids_and_cross_instance_optout() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (time, c) = clock();
        {
            let mut r = open(&p, true, None, c.clone());
            for i in 0..40 {
                advance(&r, &time, 6000 + i * 600);
                r.capture("import", "file")
            }
            assert_eq!(disk(&p).rows.len(), LIMIT);
        }
        let other = tmp.path().join("second.json");
        let mut b = open(&other, true, None, c.clone());
        b.capture("import", "file");
        assert!(disk(&p)
            .rows
            .iter()
            .all(|r| r.id != disk(&other).rows[0].id));
        let cfg = tmp.path().join("app_config.json");
        save(&cfg, &json!({"report_error_logs":true})).unwrap();
        let mock = Receiver::start(vec![Reply::status(500)]);
        let mut owner = Reporter::new(
            p.clone(),
            VERSION.into(),
            BUILD.into(),
            true,
            Some(mock.endpoint()),
            c.clone(),
            Some(cfg.clone()),
        );
        mock.next();
        let mut secondary = Reporter::new(
            p.clone(),
            VERSION.into(),
            BUILD.into(),
            true,
            None,
            c.clone(),
            Some(cfg.clone()),
        );
        assert!(secondary._lease.is_none());
        assert!(
            secondary.set_enabled(false).is_err(),
            "second reporter cannot claim it cleared a queue it does not own"
        );
        save(&cfg, &json!({"report_error_logs":false})).unwrap();
        owner.capture("import", "file");
        assert!(disk(&p).rows.is_empty());
        advance(&owner, &time, 100000);
        mock.quiet();
    }
    #[test]
    fn reports_packaged_metadata_allowlist_and_actual_backend_route() {
        assert_eq!(
            format!("{SITE}{ROUTE}"),
            "https://viprpg.org/api/tools/windy-translator/error-reports"
        );
        assert!(public_build(BUILD));
        assert!(public_version(VERSION));
        assert!(!public_build("windy:local:unsafe-private-build"));
        assert!(!public_version("C:/Users/private"));
        assert!(
            app_endpoint(VERSION, BUILD).is_none(),
            "unit tests must never route production"
        );
        assert!(Endpoint::Loopback("192.0.2.1:8080".parse().unwrap())
            .url()
            .is_err());
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        fs::create_dir_all(root.join("_internal")).unwrap();
        save(&root.join("_internal/build-info.json"),&json!({"version":VERSION,"applicationBuildId":BUILD,"updateSite":"https://example.invalid"})).unwrap();
        let mut config = defaults();
        config["updates"]["check_on_startup"] = false.into();
        config["enable_completion_notification"] = false.into();
        save(&root.join("app_config.json"), &config).unwrap();
        let (tx, rx) = mpsc::channel();
        let (out, events) = mpsc::channel();
        let app = root.clone();
        let join = thread::spawn(move || {
            run(app, rx, move |v, _| {
                let _ = out.send(v);
            })
            .unwrap()
        });
        let wait = |id: &str, ok: bool| loop {
            let e = events.recv_timeout(Duration::from_secs(4)).unwrap();
            if e["request_id"] == id && e["event"] == "done" {
                assert_eq!(e["ok"], ok);
                break;
            }
        };
        let path = root.join("logs/windy-errors-v2.json");
        tx.send(json!({"op":"action","name":"translate","request_id":"bad-task"}))
            .unwrap();
        wait("bad-task", false);
        assert_eq!(disk(&path).rows.len(), 1);
        tx.send(json!({"op":"update","action":"preferences","report":false,"auto":false,"request_id":"disable"})).unwrap();
        wait("disable", true);
        assert!(disk(&path).rows.is_empty());
        assert_eq!(
            object(&root.join("app_config.json")).unwrap()["report_error_logs"],
            false
        );
        tx.send(json!({"op":"action","name":"translate","request_id":"disabled-task"}))
            .unwrap();
        wait("disabled-task", false);
        assert!(disk(&path).rows.is_empty());
        tx.send(json!({"op":"update","action":"preferences","report":true,"auto":false,"request_id":"enable"})).unwrap();
        wait("enable", true);
        tx.send(json!({"op":"action","name":"translate","request_id":"enabled-task"}))
            .unwrap();
        wait("enabled-task", false);
        assert_eq!(disk(&path).rows.len(), 1);
        tx.send(json!({"op":"close"})).unwrap();
        join.join().unwrap();
        let q = disk(&root.join("logs/windy-errors-v2.json"));
        assert_eq!(q.rows.len(), 1);
        assert_eq!(q.rows[0].task, "translate");
    }
    #[test]
    fn reports_rejects_legacy_or_unclassified_disk_samples_and_bad_preferences() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (_, c) = clock();
        {
            let mut r = open(&p, true, None, c.clone());
            r.capture("import", "HTTP");
        }
        let mut q = disk(&p);
        q.rows[0].rule = "secret-raw-error".into();
        save(&p, &q).unwrap();
        let r = open(&p, true, None, c.clone());
        assert!(disk(&p).rows.is_empty());
        drop(r);
        q.rows[0].rule = "interface".into();
        q.schema = 1;
        save(&p, &q).unwrap();
        let r = open(&p, true, None, c.clone());
        assert!(disk(&p).rows.is_empty());
        drop(r);
        let pref = tmp.path().join("app_config.json");
        fs::write(&pref, b"\xef\xbb\xbf{\"report_error_logs\":true}").unwrap();
        assert!(!externally_disabled(&pref));
        fs::write(&pref, b"\xef\xbb\xbf{\"report_error_logs\":false}").unwrap();
        assert!(externally_disabled(&pref));
        fs::write(&pref, b"{invalid").unwrap();
        assert!(externally_disabled(&pref));
        assert_eq!(retry_after("99999999", 0), 86400);
        assert_eq!(retry_after("garbage", 0), 0);
        assert_eq!(retry_after("Thu, 01 Jan 1970 00:02:00 GMT", 0), 120);
    }
    #[test]
    fn reports_acknowledges_only_the_inflight_occurrence_count() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (time, c) = clock();
        let (release, gate) = mpsc::channel();
        let mock = Receiver::start(vec![
            Reply {
                status: 204,
                header: String::new(),
                gate: Some(gate),
            },
            Reply::status(204),
        ]);
        let mut r = open(&p, true, Some(mock.endpoint()), c);
        r.capture("export", "file missing");
        let sample = mock.next();
        assert_eq!(sample["occurrences"], 1);
        r.capture("export", "file missing");
        assert_eq!(stats(&r)[0].1, 2);
        assert_eq!(stats(&r)[0].2, 0);
        release.send(()).unwrap();
        until(|| stats(&r)[0].2 == 1);
        mock.quiet();
        advance(&r, &time, 6600);
        let follow = mock.next();
        assert_eq!(sample["id"], follow["id"]);
        assert_eq!(follow["occurrences"], 2);
        until(|| stats(&r)[0].2 == 2);
    }

    #[test]
    fn reports_connection_failure_preserves_record_and_recovers_on_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (time, c) = clock();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let closed_mock = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        drop(stream);
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline);
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
        let mut r = open(&p, true, Some(Endpoint::Loopback(closed)), c.clone());
        r.capture("export", "file missing");
        closed_mock.join().unwrap();
        until(|| disk(&p).due == 6030);
        let record = disk(&p).rows[0].id.clone();
        assert_eq!(disk(&p).rows[0].acknowledged, 0);
        drop(r);
        let mock = Receiver::start(vec![Reply::status(204)]);
        let r = open(&p, true, Some(mock.endpoint()), c);
        mock.quiet();
        advance(&r, &time, 6030);
        let retry = mock.next();
        assert_eq!(retry["id"], record);
        until(|| stats(&r)[0].2 == 1);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn reports_lease_explicit_unlock_releases_inherited_descriptor_but_not_live_competition() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("queue.json");
        let (_, c) = clock();
        let owner = open(&p, true, None, c.clone());
        // dup shares the same open-file description, as an inherited fd
        // does across fork. Keep this descriptor alive after owner drops.
        let inherited = owner._lease.as_ref().unwrap().0.try_clone().unwrap();
        let competitor = open(&p, true, None, c.clone());
        assert!(
            competitor._lease.is_none(),
            "a true concurrent owner must be rejected"
        );
        drop(competitor);
        assert!(
            open(&p, true, None, c.clone())._lease.is_none(),
            "nonowner drop cannot unlock owner"
        );
        drop(owner);
        let next = open(&p, true, None, c.clone());
        assert!(
            next._lease.is_some(),
            "inherited fd must not retain an abandoned lease"
        );
        assert!(
            open(&p, true, None, c.clone())._lease.is_none(),
            "new owner must still be exclusive"
        );
        drop(next);
        drop(inherited);

        // Failure path: the dedicated queue file cannot be persisted because
        // a directory exists there, but the acquired lease must be released.
        let failed = tmp.path().join("failed.json");
        fs::create_dir(&failed).unwrap();
        let broken = open(&failed, true, None, c.clone());
        assert!(broken._lease.is_some());
        assert!(!broken.shared.state.lock().unwrap().storage_ok);
        let inherited = broken._lease.as_ref().unwrap().0.try_clone().unwrap();
        drop(broken);
        assert!(
            open(&failed, true, None, c)._lease.is_some(),
            "failed queue persistence must not strand inherited lock"
        );
        drop(inherited);
    }
}
