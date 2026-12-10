//! The service: Photon's `/api` and `/reverse`, plus `/health` and `/metrics`.
//!
//! No query is logged. The data is the file or directory `--data` names; when it changes (a link pointed at a
//! new directory, a shard replaced), the new shards are opened beside the old ones and take over without a
//! restart.
//!
//! HTTP/1.1 by hand, GET only, keep-alive, each answer in one write with TCP_NODELAY: a client waiting for a
//! delayed ACK between head and body would cost 40 ms an answer.
use crate::search::Query;
use crate::stage::{self, Stage};
use crate::world::{Filter, World};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// upper bounds of the time buckets, in microseconds
const BUCKETS: [u64; 10] = [250, 500, 1_000, 2_000, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000];
const MAX_CONNECTIONS: usize = 512;
const MAX_PARAMS: usize = 64;
const MAX_FILTER_ITEMS: usize = 16;
const MAX_BLANK_LINES: usize = 4;

const RECENT: usize = 1024;
struct Recent {
    us: Vec<AtomicU32>,
    next: AtomicUsize,
}
impl Default for Recent {
    fn default() -> Recent {
        Recent { us: (0..RECENT).map(|_| AtomicU32::new(0)).collect(), next: AtomicUsize::new(0) }
    }
}
impl Recent {
    fn push(&self, us: u64) {
        let i = self.next.fetch_add(1, Relaxed) % RECENT;
        self.us[i].store(us.min(u32::MAX as u64) as u32, Relaxed);
    }
    fn all(&self) -> Vec<u32> {
        let n = self.next.load(Relaxed).min(RECENT);
        self.us[..n].iter().map(|v| v.load(Relaxed)).collect()
    }
}

#[derive(Default)]
struct Stats {
    requests: AtomicU64,
    answered: AtomicU64,
    empty: AtomicU64,
    bad: AtomicU64,
    errors: AtomicU64,
    micros: AtomicU64,
    buckets: [AtomicU64; BUCKETS.len() + 1],
    /// the times of the last searches, a ring
    recent: Recent,
    reloads: AtomicU64,
    reload_failed: AtomicU64,
    connections: AtomicUsize,
    refused: AtomicU64,
    /// nanoseconds and calls per stage of a request (`stage::NAMES`)
    stage_ns: [AtomicU64; stage::N],
    stage_calls: [AtomicU64; stage::N],
    /// bytes read ahead (warm start and swaps)
    warmed: AtomicU64,
    /// requests answered without a search: past the queue's deadline, replaced by a newer one of the session
    shed: [AtomicU64; 2],
    /// searches answered from the answer cache
    cached: AtomicU64,
}

impl Stats {
    /// Adds what this thread's stages took since the last time.
    fn add_stages(&self) {
        let (ns, calls) = stage::take();
        for i in 0..stage::N {
            if calls[i] > 0 {
                self.stage_ns[i].fetch_add(ns[i], Relaxed);
                self.stage_calls[i].fetch_add(calls[i], Relaxed);
            }
        }
    }
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(v) => {
                    out.push(v);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn params(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|x| !x.is_empty())
        .take(MAX_PARAMS)
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (decode(k), decode(v))
        })
        .collect()
}

/// Validates `--cors-origin` against empty values and HTTP header injection (CR/LF/control bytes).
pub fn validate_cors_origin(origin: &str) -> Result<String, &'static str> {
    let o = origin.trim();
    if o.is_empty() || o.bytes().any(|b| b < 0x21 || b == 0x7f) {
        return Err("invalid --cors-origin: must be a single non-empty token without whitespace or control characters");
    }
    Ok(o.to_string())
}

struct Answer {
    status: u16,
    ctype: &'static str,
    body: String,
    extra: String,
}
fn answer(status: u16, ctype: &'static str, body: String) -> Answer {
    Answer { status, ctype, body, extra: String::new() }
}

struct Shared {
    current: RwLock<Arc<World>>,
    stats: Stats,
    started: Instant,
    /// searches waiting for a worker: the request's target, when it came, where its answer goes
    queue: Mutex<VecDeque<Job>>,
    ready: Condvar,
    workers: usize,
    /// a search that waited longer is answered 503 without being searched
    queue_ms: u64,
    /// level 0 of every shard read ahead (or no warming asked for)
    warm_done: std::sync::atomic::AtomicBool,
    /// active warming threads (startup or reload): synchronized instead of racy stores to io_mode
    warming_active: AtomicUsize,
    /// high major page-fault rate observed by the watchdog
    io_faults: std::sync::atomic::AtomicBool,
    /// extra workers search while warming or under real I/O page-fault pressure
    io_mode: std::sync::atomic::AtomicBool,
    /// optional validated `Access-Control-Allow-Origin` value (empty when disabled)
    cors_origin: String,
}

struct ConnGuard<'a>(&'a Shared);
impl Drop for ConnGuard<'_> {
    fn drop(&mut self) {
        self.0.stats.connections.fetch_sub(1, Relaxed);
    }
}

impl Shared {
    fn update_io_mode(&self) {
        let on = self.warming_active.load(Relaxed) > 0 || self.io_faults.load(Relaxed);
        self.io_mode.store(on, Relaxed);
    }
}

struct WarmGuard<'a>(&'a Shared);
impl<'a> WarmGuard<'a> {
    fn new(sh: &'a Shared) -> WarmGuard<'a> {
        sh.warming_active.fetch_add(1, Relaxed);
        sh.update_io_mode();
        WarmGuard(sh)
    }
}
impl Drop for WarmGuard<'_> {
    fn drop(&mut self) {
        self.0.warming_active.fetch_sub(1, Relaxed);
        self.0.update_io_mode();
    }
}

/// Ensures a single-flight answer-cache ticket is always completed even if the search panics.
struct FlightGuard<'a> {
    answers: &'a crate::memo::Answers,
    key: &'a str,
    ticket: Option<Arc<(Mutex<Option<crate::memo::Answer>>, Condvar)>>,
}
impl Drop for FlightGuard<'_> {
    fn drop(&mut self) {
        if let Some(t) = self.ticket.take() {
            self.answers.fill(self.key, &t, None);
        }
    }
}

/// Collision-free canonical cache key from known query parameters only (length-prefixed).
fn cache_key(path: &str, ps: &[(String, String)]) -> String {
    let ep = if path.starts_with("/structured") { "/structured" } else { "/api" };
    let mut k = String::with_capacity(64);
    k.push_str(ep);
    let single: &[&str] = if ep == "/structured" {
        &[
            "street", "housenumber", "postcode", "city", "district", "county", "state", "countrycode", "lat", "lon", "limit", "zoom", "lang",
            "bbox", "location_bias_scale", "dedupe", "debug",
        ]
    } else {
        &["q", "lat", "lon", "limit", "zoom", "lang", "bbox", "location_bias_scale", "dedupe", "debug"]
    };
    for &name in single {
        if let Some((_, v)) = ps.iter().find(|(a, _)| a == name) {
            k.push('\0');
            k.push_str(name);
            k.push(':');
            k.push_str(&v.len().to_string());
            k.push(':');
            k.push_str(v);
        }
    }
    for &name in &["osm_tag", "layer"] {
        for (_, v) in ps.iter().filter(|(a, _)| a == name) {
            k.push('\0');
            k.push_str(name);
            k.push(':');
            k.push_str(&v.len().to_string());
            k.push(':');
            k.push_str(v);
        }
    }
    k
}

struct Job {
    target: String,
    came: Instant,
    reply: mpsc::SyncSender<Answer>,
    /// the session a request belongs to (`session=`), whose newer keystroke replaces it while it waits
    session: Option<u64>,
}

/// A search that waited longer than this is not searched: 503 and `Retry-After` (one keystroke's distance).
const OLDEST_FIRST_MS: u128 = 20;

fn shed(reason: usize, st: &Stats) -> Answer {
    st.shed[reason].fetch_add(1, Relaxed);
    let mut a = if reason == SHED_REPLACED {
        answer(429, "application/json", r#"{"message":"replaced by a newer request of the session"}"#.into())
    } else {
        answer(503, "application/json", r#"{"message":"busy"}"#.into())
    };
    a.extra = "Retry-After: 1\r\n".into();
    a
}
const SHED_DEADLINE: usize = 0;
const SHED_REPLACED: usize = 1;

/// What Photon refuses with 400: a position that is not a number or comes without its other half, a `bbox` that
/// is not four numbers, a language it does not know, a `geometry` that is not true or false.
fn bad_params<'a>(get: &impl Fn(&str) -> Option<&'a str>) -> Option<&'static str> {
    let num = |k: &str| get(k).map(|v| v.trim().parse::<f64>().ok().filter(|x| x.is_finite()));
    match (num("lat"), num("lon")) {
        (Some(None), _) | (_, Some(None)) => return Some("lat and lon must be numbers"),
        (Some(Some(_)), None) | (None, Some(Some(_))) => return Some("lat and lon go together"),
        (Some(Some(lat)), Some(Some(lon))) if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) => {
            return Some("lat must be in [-90, 90] and lon in [-180, 180]");
        }
        _ => {}
    }
    if let Some(b) = get("bbox") {
        let vals: Vec<f64> = b.split(',').filter_map(|v| v.trim().parse::<f64>().ok().filter(|x| x.is_finite())).collect();
        if vals.len() != 4 || b.split(',').count() != 4 {
            return Some("bbox must be four numbers: west,south,east,north");
        }
        if !(-180.0..=180.0).contains(&vals[0])
            || !(-90.0..=90.0).contains(&vals[1])
            || !(-180.0..=180.0).contains(&vals[2])
            || !(-90.0..=90.0).contains(&vals[3])
        {
            return Some("bbox coordinates out of range");
        }
    }
    if let Some(l) = get("lang") {
        if !matches!(l, "" | "default" | "local" | "en" | "de" | "fr" | "it") {
            return Some("unknown lang");
        }
    }
    if let Some(g) = get("geometry") {
        if !matches!(g, "true" | "false") {
            return Some("geometry must be true or false");
        }
    }
    None
}

/// The session number in a request's target, if any.
fn session_of(target: &str) -> Option<u64> {
    let q = target.split_once('?')?.1;
    q.split('&').find_map(|kv| kv.strip_prefix("session=")).and_then(|v| v.parse().ok())
}

/// A search worker: takes the oldest waiting search, answers it. The workers are the only threads that search, so
/// the search scratch (marks and sets, 1.4 MB) is one per worker, not one per connection. An extra worker
/// (`extra`) searches only while the data is not all in memory, when searches wait for page faults, not for a CPU.
fn worker(sh: &Shared, extra: bool) {
    loop {
        if extra && !sh.io_mode.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let job = 'take: {
            let mut q = sh.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                // past their deadline: answered at once, not searched
                while q.front().is_some_and(|j| j.came.elapsed().as_millis() >= sh.queue_ms as u128) {
                    let j = q.pop_front().unwrap();
                    let _ = j.reply.send(shed(SHED_DEADLINE, &sh.stats));
                }
                // oldest first while the oldest has waited briefly; under a queue, newest first
                let j = if q.front().is_some_and(|j| j.came.elapsed().as_millis() >= OLDEST_FIRST_MS) { q.pop_back() } else { q.pop_front() };
                if let Some(j) = j {
                    break 'take Some(j);
                }
                if extra {
                    // (looks again whether the data has come into memory meanwhile)
                    let (g, _) = sh.ready.wait_timeout(q, Duration::from_millis(500)).unwrap_or_else(|e| e.into_inner());
                    q = g;
                    if !sh.io_mode.load(Relaxed) && q.is_empty() {
                        break 'take None;
                    }
                } else {
                    q = sh.ready.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            }
        };
        let Some(job) = job else { continue };
        let i = Stage::Queue as usize;
        sh.stats.stage_ns[i].fetch_add(job.came.elapsed().as_nanos() as u64, Relaxed);
        sh.stats.stage_calls[i].fetch_add(1, Relaxed);
        let a = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(sh, &job.target))) {
            Ok(a) => a,
            Err(_) => {
                sh.stats.errors.fetch_add(1, Relaxed);
                eprintln!("tachyon: a worker request panicked");
                answer(500, "application/json", r#"{"message":"error"}"#.into())
            }
        };
        let _ = job.reply.send(a);
    }
}

/// A search through the workers, or anything else at once.
fn dispatch(sh: &Shared, target: &str) -> Answer {
    let search = target.starts_with("/api") || target.starts_with("/reverse") || target.starts_with("/structured");
    if !search || sh.workers == 0 {
        return handle(sh, target);
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let session = session_of(target);
    {
        let mut q = sh.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sid) = session {
            // a newer keystroke of the same person: the waiting one is answered 429 and never searched
            if let Some(k) = q.iter().position(|j| j.session == Some(sid)) {
                let old = q.remove(k).unwrap();
                let _ = old.reply.send(shed(SHED_REPLACED, &sh.stats));
            }
        }
        // bound queue depth only under genuine overload (head already waiting >= 50 ms) so brief jitter never
        // sheds under capacity, while sustained overload still frees connections fast
        let max_q = (sh.workers * 16).max(128);
        if q.front().is_some_and(|j| j.came.elapsed().as_millis() >= 50) {
            while q.len() >= max_q {
                if let Some(old) = q.pop_front() {
                    let _ = old.reply.send(shed(SHED_DEADLINE, &sh.stats));
                }
            }
        }
        q.push_back(Job { target: target.to_string(), came: Instant::now(), reply: tx, session });
    }
    sh.ready.notify_one();
    rx.recv().unwrap_or_else(|_| answer(500, "application/json", r#"{"message":"error"}"#.into()))
}

fn handle(sh: &Shared, target: &str) -> Answer {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let st = &sh.stats;
    match path {
        "/api" | "/api/" | "/structured" | "/structured/" => {
            st.requests.fetch_add(1, Relaxed);
            let t_parse = Instant::now();
            let ps = params(query);
            let get = |k: &str| ps.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
            let all = |k: &str| ps.iter().filter(|(x, _)| x == k).take(MAX_FILTER_ITEMS).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
            let mut filter = Filter::parse(&all("osm_tag"), &all("layer"));
            let structured = path.starts_with("/structured");
            let q: String = if structured {
                // a structured search, read as the text a person would type: street and number, postcode and
                // town, district, county, state; the country as a filter; implicit layer when only admin fields
                filter.country = get("countrycode").map(|c| c.trim().to_lowercase()).filter(|c| !c.is_empty());
                let part = |k: &str| get(k).unwrap_or("").trim().to_string();
                let (p_street, p_hn, p_pc, p_city, p_dist, p_county, p_state) =
                    (part("street"), part("housenumber"), part("postcode"), part("city"), part("district"), part("county"), part("state"));
                if filter.layers.is_empty() && p_street.is_empty() && p_hn.is_empty() && p_pc.is_empty() && p_dist.is_empty() {
                    if !p_city.is_empty() {
                        filter.layers.push("city".into());
                    } else if !p_county.is_empty() {
                        filter.layers.push("county".into());
                    } else if !p_state.is_empty() {
                        filter.layers.push("state".into());
                    }
                }
                let mut parts: Vec<String> = Vec::new();
                let street = format!("{p_street} {p_hn}").trim().to_string();
                for x in [street, format!("{p_pc} {p_city}").trim().to_string(), p_dist, p_county, p_state] {
                    if !x.is_empty() {
                        parts.push(x);
                    }
                }
                if parts.is_empty() {
                    if let Some(c) = &filter.country {
                        parts.push(c.clone());
                    }
                }
                parts.join(", ").chars().take(200).collect()
            } else {
                get("q").unwrap_or("").chars().take(200).collect()
            };
            let f = |k: &str| get(k).and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite());
            let bbox = get("bbox")
                .map(|b| b.split(',').filter_map(|v| v.parse::<f64>().ok()).collect::<Vec<_>>())
                .filter(|v| v.len() == 4)
                .map(|v| [v[0], v[1], v[2], v[3]]);
            if q.trim().is_empty() {
                st.bad.fetch_add(1, Relaxed);
                let msg = if structured { r#"{"message":"missing query"}"# } else { r#"{"message":"missing q"}"# };
                return answer(400, "application/json", msg.into());
            }
            if let Some(m) = bad_params(&get) {
                st.bad.fetch_add(1, Relaxed);
                return answer(400, "application/json", format!(r#"{{"message":"{m}"}}"#));
            }
            let limit = get("limit").and_then(|v| v.parse().ok()).unwrap_or(10).clamp(1, 50);
            let zoom = f("zoom").map(|z| z.clamp(0.0, 22.0));
            // (with a filter, more answers are looked at, then filtered)
            let ask = if filter.is_empty() { limit } else { 250 };
            let p = Query { q, lon: f("lon"), lat: f("lat"), limit: ask, bbox, typos: true, zoom };
            let lang = get("lang").unwrap_or("").to_string();
            stage::add(Stage::Parse, t_parse);
            let w = sh.current.read().unwrap_or_else(|e| e.into_inner()).clone();
            let t = Instant::now();
            // the answer cache: canonical known parameters only, length-prefixed (collision-free)
            let key = if w.answers.enabled() { cache_key(path, &ps) } else { String::new() };
            let ticket = match w.answers.get(&key) {
                crate::memo::Lookup::Hit(a) if a.1 != "\u{0}" => {
                    let us = t.elapsed().as_micros() as u64;
                    st.answered.fetch_add(1, Relaxed);
                    st.cached.fetch_add(1, Relaxed);
                    if a.0.starts_with("{\"features\":[]") {
                        st.empty.fetch_add(1, Relaxed);
                    }
                    st.micros.fetch_add(us, Relaxed);
                    st.buckets[BUCKETS.iter().position(|&x| us <= x).unwrap_or(BUCKETS.len())].fetch_add(1, Relaxed);
                    st.recent.push(us);
                    return Answer {
                        status: 200,
                        ctype: "application/json; charset=utf-8",
                        body: a.0.clone(),
                        extra: format!("X-Search-Micros: {us}\r\nX-Shards: {}\r\n", a.1),
                    };
                }
                crate::memo::Lookup::Hit(_) => None,
                crate::memo::Lookup::Miss(t) => t,
            };
            let mut guard = FlightGuard { answers: &w.answers, key: &key, ticket };
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let t_search = Instant::now();
                let (mut hits, asked) = w.search_traced(&p);
                if !filter.is_empty() {
                    hits.retain(|h| w.keeps(&filter, h));
                    hits.truncate(limit);
                }
                stage::add(Stage::Search, t_search);
                let asked: Vec<&str> = asked.iter().map(|&i| w.shards[i].meta.cc.as_str()).collect();
                let t_json = Instant::now();
                let body = w.photon_json(&hits, &lang);
                stage::add(Stage::Json, t_json);
                (hits.len(), body, asked.join(","))
            }));
            let us = t.elapsed().as_micros() as u64;
            st.add_stages();
            if let Some(ticket) = guard.ticket.take() {
                w.answers.fill(&key, &ticket, res.as_ref().ok().map(|(_, body, asked)| Arc::new((body.clone(), asked.clone()))));
            }
            match res {
                Ok((n, body, asked)) => {
                    st.answered.fetch_add(1, Relaxed);
                    if n == 0 {
                        st.empty.fetch_add(1, Relaxed);
                    }
                    st.micros.fetch_add(us, Relaxed);
                    st.buckets[BUCKETS.iter().position(|&x| us <= x).unwrap_or(BUCKETS.len())].fetch_add(1, Relaxed);
                    st.recent.push(us);
                    // (which shards were asked: for the benchmark, and to see why an answer came or did not)
                    Answer {
                        status: 200,
                        ctype: "application/json; charset=utf-8",
                        body,
                        extra: format!("X-Search-Micros: {us}\r\nX-Shards: {asked}\r\n"),
                    }
                }
                Err(_) => {
                    st.errors.fetch_add(1, Relaxed);
                    eprintln!("tachyon: a search failed");
                    answer(500, "application/json", r#"{"message":"error"}"#.into())
                }
            }
        }
        "/reverse" | "/reverse/" => {
            st.requests.fetch_add(1, Relaxed);
            let ps = params(query);
            let get = |k: &str| ps.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
            if let Some(m) = bad_params(&get) {
                st.bad.fetch_add(1, Relaxed);
                return answer(400, "application/json", format!(r#"{{"message":"{m}"}}"#));
            }
            let f = |k: &str| get(k).and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite());
            let (Some(lon), Some(lat)) = (f("lon"), f("lat")) else {
                st.bad.fetch_add(1, Relaxed);
                return answer(400, "application/json", r#"{"message":"missing lon or lat"}"#.into());
            };
            let limit = get("limit").and_then(|v| v.parse().ok()).unwrap_or(1).clamp(1, 50);
            let radius = f("radius").unwrap_or(1.0).clamp(0.01, 5.0);
            let all = |k: &str| ps.iter().filter(|(x, _)| x == k).take(MAX_FILTER_ITEMS).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
            let mut filter = Filter::parse(&all("osm_tag"), &all("layer"));
            if let Some(qsf) = get("query_string_filter") {
                if let Some((fk, fv)) = qsf.split_once(':') {
                    let fv = fv.trim();
                    if !fv.is_empty() {
                        match fk.trim() {
                            "osm_key" => filter.include.push((Some(fv.to_string()), None)),
                            "osm_value" => filter.include.push((None, Some(fv.to_string()))),
                            "type" => filter.layers.push(fv.to_string()),
                            _ => {}
                        }
                    }
                }
            }
            let lang = get("lang").unwrap_or("").to_string();
            let w = sh.current.read().unwrap_or_else(|e| e.into_inner()).clone();
            let t = Instant::now();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let t_search = Instant::now();
                let mut hits = w.reverse(lon, lat, if filter.is_empty() { limit } else { 200 }, radius);
                if !filter.is_empty() {
                    hits.retain(|h| w.keeps(&filter, h));
                    hits.truncate(limit);
                }
                stage::add(Stage::Search, t_search);
                let t_json = Instant::now();
                let body = w.photon_json(&hits, &lang);
                stage::add(Stage::Json, t_json);
                (hits.len(), body)
            }));
            let us = t.elapsed().as_micros() as u64;
            st.add_stages();
            match res {
                Ok((n, body)) => {
                    st.answered.fetch_add(1, Relaxed);
                    if n == 0 {
                        st.empty.fetch_add(1, Relaxed);
                    }
                    st.micros.fetch_add(us, Relaxed);
                    st.buckets[BUCKETS.iter().position(|&x| us <= x).unwrap_or(BUCKETS.len())].fetch_add(1, Relaxed);
                    st.recent.push(us);
                    Answer { status: 200, ctype: "application/json; charset=utf-8", body, extra: format!("X-Search-Micros: {us}\r\n") }
                }
                Err(_) => {
                    st.errors.fetch_add(1, Relaxed);
                    answer(500, "application/json", r#"{"message":"error"}"#.into())
                }
            }
        }
        "/status" | "/status/" => {
            // as Photon answers it: whether it is up, and the date of its data
            let w = sh.current.read().unwrap_or_else(|e| e.into_inner()).clone();
            let date = w.shards.iter().map(|s| s.meta.data_date.as_str()).max().unwrap_or("").to_string();
            answer(200, "application/json", serde_json::json!({ "status": "Ok", "import_date": date }).to_string())
        }
        "/health" => {
            let w = sh.current.read().unwrap_or_else(|e| e.into_inner()).clone();
            let mut r = st.recent.all();
            r.sort_unstable();
            let pct = |p: f64| if r.is_empty() { 0.0 } else { r[((r.len() as f64 * p) as usize).min(r.len() - 1)] as f64 / 1000.0 };
            let age = SystemTime::now().duration_since(w.loaded_at).map(|d| d.as_secs()).unwrap_or(0);
            let shards: Vec<_> = w
                .shards
                .iter()
                .map(|s| serde_json::json!({ "cc": s.meta.cc, "built": s.meta.built, "data": s.meta.data_date, "entries": s.meta.entries, "numbers": s.meta.house_numbers, "bytes": s.file_len() }))
                .collect();
            let ready = sh.warm_done.load(Relaxed);
            let body = serde_json::json!({
                "ok": true, "ready": ready, "warmedBytes": st.warmed.load(Relaxed), "uptime": sh.started.elapsed().as_secs(),
                "index": { "source": w.source, "entries": w.entries(), "numbers": w.house_numbers(), "bytes": w.bytes(), "loadedSecondsAgo": age, "shards": shards },
                "requests": st.requests.load(Relaxed), "answered": st.answered.load(Relaxed), "empty": st.empty.load(Relaxed),
                "bad": st.bad.load(Relaxed), "errors": st.errors.load(Relaxed), "reloads": st.reloads.load(Relaxed),
                "reloadFailed": st.reload_failed.load(Relaxed), "connections": st.connections.load(Relaxed), "refused": st.refused.load(Relaxed),
                "ms": { "p50": pct(0.5), "p95": pct(0.95), "p99": pct(0.99), "of": r.len() },
            });
            // (503 until the sections every question touches are read: a balancer waits, searches are answered)
            answer(if ready { 200 } else { 503 }, "application/json", body.to_string())
        }
        "/metrics" => {
            let w = sh.current.read().unwrap_or_else(|e| e.into_inner()).clone();
            let mut m = String::new();
            let c = |m: &mut String, name: &str, help: &str, kind: &str, v: String| {
                m.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {v}\n"));
            };
            c(&mut m, "tachyon_requests_total", "Searches asked.", "counter", st.requests.load(Relaxed).to_string());
            c(&mut m, "tachyon_empty_total", "Searches answered with nothing found.", "counter", st.empty.load(Relaxed).to_string());
            c(&mut m, "tachyon_errors_total", "Searches that failed.", "counter", st.errors.load(Relaxed).to_string());
            c(
                &mut m,
                "tachyon_reload_failed_total",
                "New data that failed to open.",
                "counter",
                st.reload_failed.load(Relaxed).to_string(),
            );
            c(&mut m, "tachyon_index_shards", "Shards in use.", "gauge", w.shards.len().to_string());
            c(&mut m, "tachyon_index_entries", "Entries in the shards in use.", "gauge", w.entries().to_string());
            c(&mut m, "tachyon_index_numbers", "House numbers in the shards in use.", "gauge", w.house_numbers().to_string());
            c(&mut m, "tachyon_index_bytes", "Size of the shards in use.", "gauge", w.bytes().to_string());
            let loaded = w.loaded_at.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            c(&mut m, "tachyon_index_loaded_timestamp_seconds", "When the shards in use were opened.", "gauge", loaded.to_string());
            m.push_str(
                "# HELP tachyon_search_seconds Time to answer a search, in this process.\n# TYPE tachyon_search_seconds histogram\n",
            );
            let mut cum = 0;
            for (i, b) in BUCKETS.iter().enumerate() {
                cum += st.buckets[i].load(Relaxed);
                m.push_str(&format!("tachyon_search_seconds_bucket{{le=\"{}\"}} {cum}\n", *b as f64 / 1e6));
            }
            cum += st.buckets[BUCKETS.len()].load(Relaxed);
            m.push_str(&format!(
                "tachyon_search_seconds_bucket{{le=\"+Inf\"}} {cum}\ntachyon_search_seconds_sum {}\ntachyon_search_seconds_count {cum}\n",
                st.micros.load(Relaxed) as f64 / 1e6
            ));
            m.push_str("# HELP tachyon_shed_total Requests answered without a search.\n# TYPE tachyon_shed_total counter\n");
            m.push_str(&format!("tachyon_shed_total{{reason=\"deadline\"}} {}\n", st.shed[SHED_DEADLINE].load(Relaxed)));
            m.push_str(&format!("tachyon_shed_total{{reason=\"replaced\"}} {}\n", st.shed[SHED_REPLACED].load(Relaxed)));
            c(&mut m, "tachyon_answer_cache_hits_total", "Searches answered from the answer cache.", "counter", st.cached.load(Relaxed).to_string());
            c(&mut m, "tachyon_ready", "1 when every shard's most used sections are read ahead.", "gauge", (sh.warm_done.load(Relaxed) as u8).to_string());
            c(&mut m, "tachyon_io_mode", "1 while the data is not all in memory and the extra workers search too.", "gauge", (sh.io_mode.load(Relaxed) as u8).to_string());
            c(&mut m, "tachyon_warmed_bytes_total", "Bytes read ahead at start and before swaps.", "counter", st.warmed.load(Relaxed).to_string());
            m.push_str("# HELP tachyon_shard_asked_total Searches each shard was asked.\n# TYPE tachyon_shard_asked_total counter\n");
            for (i, s) in w.shards.iter().enumerate() {
                let n = w.asked[i].load(Relaxed);
                if n > 0 {
                    m.push_str(&format!("tachyon_shard_asked_total{{cc=\"{}\"}} {n}\n", s.meta.cc));
                }
            }
            m.push_str("# HELP tachyon_stage_seconds_total Time spent in each stage of searches, summed over all threads.\n# TYPE tachyon_stage_seconds_total counter\n");
            for (i, name) in stage::NAMES.iter().enumerate() {
                m.push_str(&format!("tachyon_stage_seconds_total{{stage=\"{name}\"}} {}\n", st.stage_ns[i].load(Relaxed) as f64 / 1e9));
            }
            m.push_str("# HELP tachyon_stage_calls_total How often each stage ran.\n# TYPE tachyon_stage_calls_total counter\n");
            for (i, name) in stage::NAMES.iter().enumerate() {
                m.push_str(&format!("tachyon_stage_calls_total{{stage=\"{name}\"}} {}\n", st.stage_calls[i].load(Relaxed)));
            }
            answer(200, "text/plain; version=0.0.4", m)
        }
        _ => answer(404, "application/json", r#"{"message":"not here"}"#.into()),
    }
}

fn reason(s: u16) -> &'static str {
    match s {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        414 => "URI Too Long",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

const MAX_HEAD: usize = 16384;

/// Reads one HTTP line with a hard byte bound so an unbounded line without `\n` cannot exhaust memory.
/// Returns `Ok(None)` when the line exceeds `max` bytes.
fn read_line_limited<R: BufRead>(rd: &mut R, out: &mut String, max: usize) -> std::io::Result<Option<usize>> {
    out.clear();
    let n = rd.take((max + 1) as u64).read_line(out)?;
    if n == 0 {
        return Ok(Some(0));
    }
    if out.len() > max || (!out.ends_with('\n') && n > max) {
        return Ok(None);
    }
    Ok(Some(n))
}

fn connection(sh: &Shared, stream: TcpStream) {
    const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
    const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(IDLE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let Ok(mut out) = stream.try_clone() else { return };
    let mut rd = BufReader::with_capacity(8192, stream);
    let mut line = String::new();
    let mut blanks = 0usize;
    loop {
        let _ = rd.get_ref().set_read_timeout(Some(IDLE_TIMEOUT));
        match read_line_limited(&mut rd, &mut line, MAX_HEAD) {
            Ok(Some(0)) | Err(_) => return,
            Ok(None) => {
                let _ = out.write_all(b"HTTP/1.1 414 URI Too Long\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                return;
            }
            Ok(Some(_)) => {}
        }
        if line.trim().is_empty() {
            blanks += 1;
            if blanks > MAX_BLANK_LINES {
                return;
            }
            continue;
        }
        blanks = 0;
        let header_deadline = Instant::now() + HEADER_TIMEOUT;
        let mut parts = line.split_whitespace();
        let (method, target, version) =
            (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
        if method.is_empty() || target.is_empty() || !version.starts_with("HTTP/") {
            let _ = out.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return;
        }
        // the headers: bounded size and total deadline, reject Transfer-Encoding, parse comma-separated Connection tokens
        let mut size = line.len();
        let mut close = version != "HTTP/1.1";
        let mut force_close = false;
        let mut accepts_gzip = false;
        let mut head = String::new();
        loop {
            let Some(left) = header_deadline.checked_duration_since(Instant::now()) else { return };
            let _ = rd.get_ref().set_read_timeout(Some(left.max(Duration::from_millis(1))));
            let rem = MAX_HEAD.saturating_sub(size);
            match read_line_limited(&mut rd, &mut head, rem) {
                Ok(Some(0)) | Err(_) => return,
                Ok(None) => {
                    let _ = out.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                }
                Ok(Some(n)) => size += n,
            }
            let h = head.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.eq_ignore_ascii_case("transfer-encoding") {
                    let _ = out.write_all(b"HTTP/1.1 501 Not Implemented\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                }
                if k.eq_ignore_ascii_case("connection") {
                    let mut saw_close = false;
                    let mut saw_keep_alive = false;
                    for tok in v.split(',') {
                        let tok = tok.trim();
                        if tok.eq_ignore_ascii_case("close") {
                            saw_close = true;
                        } else if tok.eq_ignore_ascii_case("keep-alive") {
                            saw_keep_alive = true;
                        }
                    }
                    if saw_close {
                        close = true;
                    } else if saw_keep_alive {
                        close = false;
                    }
                }
                // (a body is never expected: a request with one is answered and the connection closed regardless of Connection header order)
                if k.eq_ignore_ascii_case("content-length") && v.trim() != "0" {
                    force_close = true;
                }
                if k.eq_ignore_ascii_case("accept-encoding")
                    && v.split(',').any(|t| t.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("gzip"))
                {
                    accepts_gzip = true;
                }
            }
        }
        let close = close || force_close;
        let cors = !sh.cors_origin.is_empty();
        let a = if method == "GET" || method == "HEAD" {
            dispatch(sh, &target)
        } else if method == "OPTIONS" && cors {
            Answer {
                status: 204,
                ctype: "text/plain",
                body: String::new(),
                extra: "Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Max-Age: 86400\r\n".into(),
            }
        } else {
            answer(405, "text/plain", "GET only".into())
        };
        let t_write = Instant::now();
        let cors_hdr = if cors { format!("Access-Control-Allow-Origin: {}\r\n", sh.cors_origin) } else { String::new() };
        let vary_origin = cors && sh.cors_origin != "*";
        let written = if accepts_gzip && method == "GET" && a.body.len() > 1024 {
            let mut enc = flate2::write::GzEncoder::new(Vec::with_capacity(a.body.len() / 2), flate2::Compression::fast());
            let gz = enc.write_all(a.body.as_bytes()).and_then(|()| enc.finish());
            match gz {
                Ok(gz) => {
                    let vary = if vary_origin { "Origin, Accept-Encoding" } else { "Accept-Encoding" };
                    let mut msg = Vec::with_capacity(256 + gz.len());
                    let _ = write!(
                        msg,
                        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Encoding: gzip\r\nVary: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{}{}Connection: {}\r\n\r\n",
                        a.status,
                        reason(a.status),
                        a.ctype,
                        vary,
                        gz.len(),
                        cors_hdr,
                        a.extra,
                        if close { "close" } else { "keep-alive" },
                    );
                    msg.extend_from_slice(&gz);
                    out.write_all(&msg)
                }
                Err(_) => {
                    let vary = if vary_origin { "Vary: Origin\r\n" } else { "" };
                    let msg = format!(
                        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{}{}{}Connection: {}\r\n\r\n{}",
                        a.status,
                        reason(a.status),
                        a.ctype,
                        a.body.len(),
                        vary,
                        cors_hdr,
                        a.extra,
                        if close { "close" } else { "keep-alive" },
                        a.body
                    );
                    out.write_all(msg.as_bytes())
                }
            }
        } else {
            let body = if method == "HEAD" || a.status == 204 { "" } else { a.body.as_str() };
            let vary = if vary_origin { "Vary: Origin\r\n" } else { "" };
            let msg = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{}{}{}Connection: {}\r\n\r\n{}",
                a.status,
                reason(a.status),
                a.ctype,
                a.body.len(),
                vary,
                cors_hdr,
                a.extra,
                if close { "close" } else { "keep-alive" },
                body
            );
            out.write_all(msg.as_bytes())
        };
        if target.starts_with("/api") || target.starts_with("/reverse") || target.starts_with("/structured") {
            let i = Stage::Write as usize;
            sh.stats.stage_ns[i].fetch_add(t_write.elapsed().as_nanos() as u64, Relaxed);
            sh.stats.stage_calls[i].fetch_add(1, Relaxed);
        }
        if written.is_err() || close {
            return;
        }
    }
}

/// What the data looks like on disk right now: its real path and every shard's inode, size and time (sec + nsec).
fn fingerprint(p: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let real = std::fs::canonicalize(p).ok()?;
    let mut out = real.display().to_string();
    let mut files = vec![];
    if real.is_dir() {
        for f in std::fs::read_dir(&real).ok()? {
            let f = f.ok()?.path();
            if f.extension().is_some_and(|e| e == "idx") {
                files.push(f);
            }
        }
        files.sort();
    } else {
        files.push(real);
    }
    for f in files {
        let m = std::fs::metadata(&f).ok()?;
        out.push_str(&format!("|{}:{}:{}:{}:{}", f.display(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()));
    }
    Some(out)
}

/// How a server runs.
#[derive(Clone)]
pub struct Options {
    /// the expansion memo's budget
    pub memo_mb: usize,
    /// search threads (0: every connection searches on its own thread)
    pub workers: usize,
    /// more search threads that search only while the data is not all in memory
    pub io_workers: usize,
    /// warm the data at start and before a swap; the countries to warm first after the world shard
    pub warm: Option<Vec<String>>,
    /// how long a search may wait for a worker before it is answered 503
    pub queue_ms: u64,
    /// the answer cache's budget (0: off)
    pub answer_cache_mb: usize,
    /// optional `Access-Control-Allow-Origin` header value (`None`: disabled)
    pub cors_origin: Option<String>,
}

/// What the page cache may hold for this process: the smaller of its cgroup's cap and the memory available,
/// less 15 %. When `subtract_current` is true (during a hot reload while old shards are still resident), the
/// cgroup's current usage is subtracted so warming does not evict live pages.
fn memory_budget(subtract_current: bool) -> usize {
    let num = |t: &str| t.trim().parse::<u64>().ok();
    let avail = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| m.lines().find(|l| l.starts_with("MemAvailable:")).and_then(|l| l.split_whitespace().nth(1).and_then(num)))
        .map_or(u64::MAX, |kb| kb * 1024);
    let cg = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|c| c.lines().find_map(|l| l.strip_prefix("0::").map(str::to_string)));
    let cap = cg
        .as_deref()
        .and_then(|g| std::fs::read_to_string(format!("/sys/fs/cgroup{g}/memory.max")).ok())
        .and_then(|v| num(&v))
        .unwrap_or(u64::MAX);
    let head = if subtract_current && cap != u64::MAX {
        let cur = cg
            .as_deref()
            .and_then(|g| std::fs::read_to_string(format!("/sys/fs/cgroup{g}/memory.current")).ok())
            .and_then(|v| num(&v))
            .unwrap_or(0);
        cap.saturating_sub(cur)
    } else {
        cap
    };
    (avail.min(head) / 100 * 85) as usize
}

/// Process major page faults from `/proc/self/stat`.
fn process_majflt() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(9)?.parse().ok()
}

/// Warms the shards `which` of a world at a level, in order, within the budget; counts into the stats.
fn warm(sh: &Shared, w: &World, which: &[usize], level: u8, budget: &mut usize) {
    for &i in which {
        let n = w.shards[i].warm(level, budget);
        sh.stats.warmed.fetch_add(n as u64, Relaxed);
        if *budget == 0 {
            break;
        }
    }
}

#[cfg(unix)]
extern "C" fn handle_stop(_sig: i32) {
    // Async-signal-safe immediate exit: tachyon serve holds read-only mmap shards and no writable state,
    // so PID 1 containers and systemd units stop cleanly on SIGTERM/SIGINT without needing --init.
    unsafe extern "C" {
        fn _exit(status: i32) -> !;
    }
    unsafe { _exit(0) };
}

#[cfg(unix)]
fn install_signal_handlers() {
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    unsafe {
        signal(SIGTERM, handle_stop);
        signal(SIGINT, handle_stop);
    }
}

/// Serves `data` on `listen`.
pub fn run(data: &str, listen: &str, o: &Options) {
    #[cfg(unix)]
    install_signal_handlers();
    let path = std::path::PathBuf::from(data);
    let t = Instant::now();
    let (memo_mb, answer_mb) = (o.memo_mb, o.answer_cache_mb);
    let open = move |p: &std::path::Path, old: Option<&World>| {
        World::open_keeping(p, old).map(|mut w| {
            w.memo = crate::memo::Memo::new(memo_mb << 20);
            w.answers = crate::memo::Answers::new(answer_mb << 20);
            w
        })
    };
    let first = match open(&path, None) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("tachyon: cannot open the data: {e}");
            std::process::exit(1)
        }
    };
    eprintln!(
        "tachyon: {} opened in {:.3} s ({} shards, {} entries, {} house numbers, {:.1} MB on disk)",
        first.source,
        t.elapsed().as_secs_f64(),
        first.shards.len(),
        first.entries(),
        first.house_numbers(),
        first.bytes() as f64 / 1e6
    );
    let cors_origin = match &o.cors_origin {
        Some(raw) => match validate_cors_origin(raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("tachyon: {e}");
                std::process::exit(2);
            }
        },
        None => String::new(),
    };
    let sh = Arc::new(Shared {
        current: RwLock::new(Arc::new(first)),
        started: Instant::now(),
        stats: Stats::default(),
        queue: Mutex::new(VecDeque::new()),
        ready: Condvar::new(),
        workers: o.workers,
        queue_ms: o.queue_ms,
        warm_done: std::sync::atomic::AtomicBool::new(o.warm.is_none()),
        warming_active: AtomicUsize::new(0),
        io_faults: std::sync::atomic::AtomicBool::new(false),
        io_mode: std::sync::atomic::AtomicBool::new(false),
        cors_origin,
    });
    for k in 0..o.workers + if o.workers > 0 { o.io_workers } else { 0 } {
        let sh = sh.clone();
        let extra = k >= o.workers;
        std::thread::Builder::new().stack_size(2 << 20).spawn(move || worker(&sh, extra)).expect("a search worker");
    }
    // watchdog: turn extra I/O workers on only when major page faults are actually happening (>= 200/s),
    // and turn them back off once warm (< 50/s) so CPU-bound traffic never oversubscribes the cores
    if o.workers > 0 && o.io_workers > 0 {
        let sh = sh.clone();
        std::thread::spawn(move || {
            let mut prev = process_majflt().unwrap_or(0);
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let cur = process_majflt().unwrap_or(prev);
                let delta = cur.saturating_sub(prev);
                prev = cur;
                if delta >= 200 {
                    sh.io_faults.store(true, Relaxed);
                    sh.update_io_mode();
                } else if delta < 50 && sh.io_faults.load(Relaxed) {
                    sh.io_faults.store(false, Relaxed);
                    sh.update_io_mode();
                }
            }
        });
    }

    // warm start: the server answers at once and reads its data ahead behind; /health says ready when every
    // shard's level 0 (the sections every question touches) is in
    if let Some(first) = o.warm.clone() {
        let sh = sh.clone();
        std::thread::spawn(move || {
            let _wg = WarmGuard::new(&sh);
            let t = Instant::now();
            let w = sh.current.read().unwrap_or_else(|e| e.into_inner()).clone();
            let mut budget = memory_budget(false);
            let order = w.warm_order(&first);
            warm(&sh, &w, &order, 0, &mut budget);
            sh.warm_done.store(true, Relaxed);
            eprintln!("tachyon: ready, {:.1} MB read ahead in {:.1} s", sh.stats.warmed.load(Relaxed) as f64 / 1e6, t.elapsed().as_secs_f64());
            // then the rest, the shards asked so far first
            let order = w.warm_order(&first);
            warm(&sh, &w, &order, 1, &mut budget);
            eprintln!("tachyon: {:.1} MB read ahead in {:.1} s", sh.stats.warmed.load(Relaxed) as f64 / 1e6, t.elapsed().as_secs_f64());
        });
    }

    // the data watched: when it changes, the new shards are opened beside the old ones (a shard whose file is the
    // same is kept, not opened again), the new ones warmed within remaining headroom, then swapped in
    {
        let sh = sh.clone();
        let mut loaded = fingerprint(&path).unwrap_or_default();
        let warm_on = o.warm.is_some();
        std::thread::spawn(move || {
            let mut tried = String::new();
            loop {
                std::thread::sleep(Duration::from_secs(30));
                let Some(k) = fingerprint(&path) else { continue };
                if k == loaded || k == tried {
                    continue;
                }
                tried = k.clone();
                let old = sh.current.read().unwrap_or_else(|e| e.into_inner()).clone();
                match open(&path, Some(&old)) {
                    Ok(w) => {
                        let fresh: Vec<usize> =
                            (0..w.shards.len()).filter(|&i| !old.shards.iter().any(|s| Arc::ptr_eq(s, &w.shards[i]))).collect();
                        drop(old);
                        let _wg = if warm_on { Some(WarmGuard::new(&sh)) } else { None };
                        if warm_on {
                            let mut budget = memory_budget(true);
                            warm(&sh, &w, &fresh, 0, &mut budget);
                        }
                        eprintln!("tachyon: switched to {} ({} shards, {} new)", w.source, w.shards.len(), fresh.len());
                        let w = Arc::new(w);
                        *sh.current.write().unwrap_or_else(|e| e.into_inner()) = w.clone();
                        sh.stats.reloads.fetch_add(1, Relaxed);
                        loaded = k;
                        tried.clear();
                        if warm_on {
                            let mut budget = memory_budget(true);
                            warm(&sh, &w, &fresh, 1, &mut budget);
                        }
                    }
                    Err(e) => {
                        eprintln!("tachyon: kept the data in use, the new data failed: {e}");
                        sh.stats.reload_failed.fetch_add(1, Relaxed);
                    }
                }
            }
        });
    }

    let listener = match TcpListener::bind(listen) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("tachyon: cannot listen on {listen}: {e}");
            std::process::exit(1)
        }
    };
    eprintln!("tachyon on http://{listen}");
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        // one thread a connection, a cap on how many
        if sh.stats.connections.fetch_add(1, Relaxed) >= MAX_CONNECTIONS {
            sh.stats.connections.fetch_sub(1, Relaxed);
            sh.stats.refused.fetch_add(1, Relaxed);
            let mut s = stream;
            let _ = s.set_write_timeout(Some(Duration::from_millis(100)));
            let _ = s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        let mine = sh.clone();
        let spawned = std::thread::Builder::new().stack_size(512 * 1024).spawn(move || {
            let _cg = ConnGuard(&mine);
            connection(&mine, stream);
        });
        if spawned.is_err() {
            sh.stats.connections.fetch_sub(1, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_what_photon_refuses() {
        let check = |q: &str| {
            let ps: Vec<(String, String)> = q.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
            let get = |k: &str| ps.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
            bad_params(&get).is_some()
        };
        assert!(!check("q=wien&lat=48.2&lon=16.3&lang=de&bbox=16,48,17,49&geometry=false"));
        assert!(check("q=wien&lat=abc&lon=16"));
        assert!(check("q=wien&lat=48"));
        assert!(check("q=wien&bbox=1,2,3"));
        assert!(check("q=wien&lat=91&lon=16"));
        assert!(check("q=wien&lat=48&lon=-181"));
        assert!(check("q=wien&bbox=-181,48,17,49"));
        assert!(check("q=wien&lang=xx"));
        assert!(check("q=wien&geometry=1"));
    }

    #[test]
    fn validates_cors_origin_and_caps_params() {
        assert_eq!(validate_cors_origin("*").unwrap(), "*");
        assert_eq!(validate_cors_origin("https://example.com").unwrap(), "https://example.com");
        assert!(validate_cors_origin("").is_err());
        assert!(validate_cors_origin("https://a.com\r\nX-Evil: 1").is_err());
        assert!(validate_cors_origin("https://a.com https://b.com").is_err());
        let flood = (0..200).map(|i| format!("osm_tag=k{i}:v{i}")).collect::<Vec<_>>().join("&");
        assert_eq!(params(&flood).len(), MAX_PARAMS);
    }

    #[test]
    fn reads_the_session() {
        assert_eq!(session_of("/api?q=wien&session=42"), Some(42));
        assert_eq!(session_of("/api?session=7&q=x"), Some(7));
        assert_eq!(session_of("/api?q=wien"), None);
        assert_eq!(session_of("/api?q=session=3"), None);
    }

    #[test]
    fn cache_key_has_no_collisions_and_ignores_unknown_params() {
        let k1 = cache_key("/api", &params("q=Wien%0Alimit=1"));
        let k2 = cache_key("/api", &params("q=Wien&limit=1"));
        assert_ne!(k1, k2);
        let k3 = cache_key("/api", &params("q=Wien&limit=1&foo=bar&session=99"));
        assert_eq!(k2, k3);
    }

    #[test]
    fn read_line_limited_caps_unbounded_input() {
        let mut buf = String::new();
        let big = "A".repeat(MAX_HEAD + 100);
        let mut rd = BufReader::new(big.as_bytes());
        assert_eq!(read_line_limited(&mut rd, &mut buf, MAX_HEAD).unwrap(), None);
        let small = "GET /api?q=wien HTTP/1.1\r\n";
        let mut rd = BufReader::new(small.as_bytes());
        assert_eq!(read_line_limited(&mut rd, &mut buf, MAX_HEAD).unwrap(), Some(small.len()));
    }
}
