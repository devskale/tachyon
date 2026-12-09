//! A small load generator for any server that answers HTTP GET. Used by the benchmark, for both engines alike.
//!
//! Closed loop (`run`): some clients, each on its own kept connection, ask the lines of a file one after the other
//! for a while; a client asks again only when its answer is in.
//!
//! Open loop (`open_loop`): every request has a time in a schedule and is released then, whether earlier answers
//! have come back or not, as many people typing at once do. A pool of kept connections (as a proxy in front of a
//! server holds) takes released requests in order; when all are busy, requests wait in the queue. A request's
//! time is measured from its scheduled time, so time spent waiting for a free connection counts.
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const MAX_LOAD_LINE: usize = 16 * 1024;
const MAX_LOAD_HEADERS: usize = 128;
const MAX_LOAD_BODY: usize = 4 * 1024 * 1024;

fn read_line_limited(r: &mut impl BufRead, out: &mut String, max: usize) -> std::io::Result<usize> {
    out.clear();
    let mut raw = Vec::new();
    let mut n = 0usize;
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if n + take > max {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "HTTP header line too long"));
            }
            raw.extend_from_slice(&buf[..take]);
            r.consume(take);
            n += take;
            break;
        }
        let take = buf.len();
        if n + take > max {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "HTTP header line too long"));
        }
        raw.extend_from_slice(buf);
        r.consume(take);
        n += take;
    }
    *out = String::from_utf8_lossy(&raw).into_owned();
    Ok(n)
}

fn drain_exact(r: &mut impl Read, mut n: usize) -> std::io::Result<()> {
    let mut scratch = [0u8; 8192];
    while n > 0 {
        let want = n.min(scratch.len());
        r.read_exact(&mut scratch[..want])?;
        n -= want;
    }
    Ok(())
}

/// One request on a kept connection. Returns the status, the size of the body, and whether the server closes the
/// connection after it (`Connection: close`).
fn ask(conn: &mut BufReader<TcpStream>, host: &str, path: &str) -> std::io::Result<(u16, usize, bool)> {
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: keep-alive\r\n\r\n");
    conn.get_mut().write_all(req.as_bytes())?;
    let mut line = String::new();
    let (mut length, mut chunked, mut close) = (None, false, false);
    if read_line_limited(conn, &mut line, MAX_LOAD_LINE)? == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    let status = line.split_whitespace().nth(1).and_then(|v| v.parse::<u16>().ok()).unwrap_or(0);
    let mut headers = 0usize;
    loop {
        if read_line_limited(conn, &mut line, MAX_LOAD_LINE)? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        headers += 1;
        if headers > MAX_LOAD_HEADERS {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "too many HTTP response headers"));
        }
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                length = v.trim().parse::<usize>().ok();
            } else if k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if k.eq_ignore_ascii_case("connection") && v.trim().eq_ignore_ascii_case("close") {
                close = true;
            }
        }
    }
    let mut total = 0usize;
    if chunked {
        loop {
            if read_line_limited(conn, &mut line, MAX_LOAD_LINE)? == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            let sz = line.split(';').next().unwrap_or("").trim();
            let n = usize::from_str_radix(sz, 16).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad chunk size"))?;
            if n > MAX_LOAD_BODY || total.saturating_add(n) > MAX_LOAD_BODY {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "HTTP response body exceeds limit"));
            }
            if n == 0 {
                // consume optional trailer headers through the terminating blank line
                let mut trailers = 0usize;
                loop {
                    if read_line_limited(conn, &mut line, MAX_LOAD_LINE)? == 0 {
                        return Err(std::io::ErrorKind::UnexpectedEof.into());
                    }
                    if line.trim_end().is_empty() {
                        break;
                    }
                    trailers += 1;
                    if trailers > MAX_LOAD_HEADERS {
                        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "too many HTTP trailer headers"));
                    }
                }
                break;
            }
            drain_exact(conn, n + 2)?;
            total += n;
        }
    } else if let Some(n) = length {
        if n > MAX_LOAD_BODY {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "HTTP response body exceeds limit"));
        }
        drain_exact(conn, n)?;
        total = n;
    }
    Ok((status, total, close))
}

/// Asks `paths` at `addr` ("127.0.0.1:8789") with `clients` connections for `seconds`. Prints one line of JSON.
pub fn run(addr: &str, paths: &[String], clients: usize, seconds: f64) {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let results: Vec<(Vec<u32>, u64, u64)> = std::thread::scope(|sc| {
        let handles: Vec<_> = (0..clients)
            .map(|_| {
                sc.spawn(|| {
                    let (mut times, mut bytes, mut errors) = (Vec::new(), 0u64, 0u64);
                    let mut conn: Option<BufReader<TcpStream>> = None;
                    while !stop.load(Relaxed) {
                        let path = &paths[next.fetch_add(1, Relaxed) % paths.len()];
                        if conn.is_none() {
                            match TcpStream::connect(addr) {
                                Ok(s) => {
                                    let _ = s.set_nodelay(true);
                                    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
                                    conn = Some(BufReader::new(s));
                                }
                                Err(_) => {
                                    errors += 1;
                                    std::thread::sleep(Duration::from_millis(5));
                                    continue;
                                }
                            }
                        }
                        let t = Instant::now();
                        match ask(conn.as_mut().unwrap(), addr, path) {
                            Ok((_, n, close)) => {
                                times.push(t.elapsed().as_micros().min(u32::MAX as u128) as u32);
                                bytes += n as u64;
                                if close {
                                    conn = None;
                                }
                            }
                            Err(_) => {
                                errors += 1;
                                conn = None;
                            }
                        }
                    }
                    (times, bytes, errors)
                })
            })
            .collect();
        std::thread::sleep(Duration::from_secs_f64(seconds));
        stop.store(true, Relaxed);
        handles.into_iter().map(|h| h.join().expect("a client")).collect()
    });
    let took = started.elapsed().as_secs_f64();
    let mut all: Vec<u32> = results.iter().flat_map(|r| r.0.iter().copied()).collect();
    all.sort_unstable();
    let pct = |p: f64| if all.is_empty() { 0.0 } else { all[((all.len() as f64 * p) as usize).min(all.len() - 1)] as f64 / 1000.0 };
    let (bytes, errors): (u64, u64) = results.iter().fold((0, 0), |a, r| (a.0 + r.1, a.1 + r.2));
    println!(
        "{}",
        serde_json::json!({
            "clients": clients, "requests": all.len(), "errors": errors, "seconds": (took * 100.0).round() / 100.0,
            "per_second": (all.len() as f64 / took).round(),
            "ms": { "p50": pct(0.5), "p95": pct(0.95), "p99": pct(0.99), "max": pct(1.0) },
            "answer_bytes": if all.is_empty() { 0 } else { bytes / all.len() as u64 },
        })
    );
}

/// One request of an open-loop run, all times in microseconds from the start.
#[derive(Clone, Copy, Default)]
struct Record {
    scheduled: u64,
    released: u64,
    sent: u64,
    done: u64,
    /// the answer's status; 0: no answer (connection failed or timed out), 1: given up before it was sent
    status: u16,
    bytes: u32,
}

/// Sends `schedule` (microseconds from the start, path) to `addr` in an open loop over at most `connections` kept
/// connections. A request still waiting for a connection `give_up_ms` after its time is not sent and counts as
/// failed, as a person who gave up; an answer slower than that counts as failed too. Writes one line per request
/// to `out` (index, scheduled, released, sent, done in microseconds, status, bytes) and prints a summary as JSON.
pub fn open_loop(addr: &str, schedule: &[(u64, String)], connections: usize, give_up_ms: u64, out: &mut dyn Write) {
    let queue: Mutex<(VecDeque<usize>, bool)> = Mutex::new((VecDeque::new(), false));
    let ready = Condvar::new();
    let records: Mutex<Vec<Record>> = Mutex::new(vec![Record::default(); schedule.len()]);
    let started = Instant::now();
    let now = || started.elapsed().as_micros() as u64;
    let give_up = give_up_ms * 1000;
    let opened = AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for _ in 0..connections {
            sc.spawn(|| {
                let mut conn: Option<BufReader<TcpStream>> = None;
                // (whether the connection has carried a request before)
                let mut used = false;
                let mut mine: Vec<(usize, Record)> = Vec::new();
                loop {
                    let i = {
                        let mut q = queue.lock().unwrap();
                        loop {
                            if let Some(i) = q.0.pop_front() {
                                break Some(i);
                            }
                            if q.1 {
                                break None;
                            }
                            q = ready.wait(q).unwrap();
                        }
                    };
                    let Some(i) = i else { break };
                    let mut r = Record { scheduled: schedule[i].0, ..Record::default() };
                    r.released = r.scheduled; // (the dispatcher writes the real release time below)
                    let t = now();
                    if t > r.scheduled + give_up {
                        r.sent = t;
                        r.done = t;
                        r.status = 1;
                        mine.push((i, r));
                        continue;
                    }
                    if conn.is_none() {
                        match TcpStream::connect(addr) {
                            Ok(s) => {
                                let _ = s.set_nodelay(true);
                                let _ = s.set_read_timeout(Some(Duration::from_millis(give_up_ms.max(1000))));
                                opened.fetch_add(1, Relaxed);
                                conn = Some(BufReader::new(s));
                                used = false;
                            }
                            Err(_) => {
                                r.sent = now();
                                r.done = r.sent;
                                mine.push((i, r));
                                std::thread::sleep(Duration::from_millis(2));
                                continue;
                            }
                        }
                    }
                    r.sent = now();
                    // (a kept connection the server has closed meanwhile fails before any answer: asked again once on
                    // a fresh connection, as a proxy does for a GET; the time of both counts)
                    let mut again = used;
                    loop {
                        match ask(conn.as_mut().unwrap(), addr, &schedule[i].1) {
                            Ok((status, n, close)) => {
                                r.status = status;
                                r.bytes = n.min(u32::MAX as usize) as u32;
                                used = true;
                                if close || !matches!(status, 200 | 429 | 503) {
                                    // (a server that answers an error may close; start afresh; a refusal under load
                                    // keeps the connection, as a proxy would)
                                    conn = None;
                                }
                            }
                            Err(e) => {
                                conn = None;
                                // never retry after a read timeout: that would double the 10 s timeout to 20 s
                                let timed_out = matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock);
                                if again && !timed_out {
                                    again = false;
                                    if let Ok(s) = TcpStream::connect(addr) {
                                        let _ = s.set_nodelay(true);
                                        let _ = s.set_read_timeout(Some(Duration::from_millis(give_up_ms.max(1000))));
                                        opened.fetch_add(1, Relaxed);
                                        conn = Some(BufReader::new(s));
                                        used = false;
                                        continue;
                                    }
                                }
                            }
                        }
                        break;
                    }
                    r.done = now();
                    mine.push((i, r));
                }
                let mut all = records.lock().unwrap();
                for (i, r) in mine {
                    let released = all[i].released;
                    all[i] = Record { released, ..r };
                }
            });
        }
        // the dispatcher: releases each request at its time
        let mut lags: Vec<u64> = Vec::with_capacity(schedule.len());
        for (i, (at, _)) in schedule.iter().enumerate() {
            loop {
                let t = now();
                if t >= *at {
                    break;
                }
                let wait = *at - t;
                if wait > 300 {
                    std::thread::sleep(Duration::from_micros(wait - 200));
                } else {
                    std::hint::spin_loop();
                }
            }
            let t = now();
            records.lock().unwrap()[i].released = t;
            lags.push(t - at);
            queue.lock().unwrap().0.push_back(i);
            ready.notify_one();
        }
        queue.lock().unwrap().1 = true;
        ready.notify_all();
        lags.sort_unstable();
        let lag = |p: f64| if lags.is_empty() { 0 } else { lags[((lags.len() as f64 * p) as usize).min(lags.len() - 1)] };
        eprintln!("dispatch lag us: p50 {} p99 {} max {}", lag(0.5), lag(0.99), lag(1.0));
    });
    let records = records.into_inner().unwrap();
    let mut w = std::io::BufWriter::new(out);
    let (mut ok, mut failed, mut gave_up, mut other) = (0u64, 0u64, 0u64, 0u64);
    for (i, r) in records.iter().enumerate() {
        match r.status {
            200 => ok += 1,
            0 => failed += 1,
            1 => gave_up += 1,
            _ => other += 1,
        }
        let _ = writeln!(w, "{i}\t{}\t{}\t{}\t{}\t{}\t{}", r.scheduled, r.released, r.sent, r.done, r.status, r.bytes);
    }
    let _ = w.flush();
    println!(
        "{}",
        serde_json::json!({
            "requests": records.len(), "ok": ok, "failed": failed, "gave_up": gave_up, "other_status": other,
            "connections_opened": opened.load(Relaxed), "seconds": (started.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        })
    );
}
