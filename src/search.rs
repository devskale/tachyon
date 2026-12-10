//! One query against one shard.
//!
//! The query's words are each expanded to the dictionary words they may mean: the word itself, the words it
//! begins while it is still being typed, words one or two typos away, words that sound the same. The entries
//! those words name are gathered from the posting lists, each is checked against every word of the query and
//! scored.
//!
//! What keeps this fast, after flea's file search (github.com/thisisgm/flea): a word's letters are one 64-bit
//! mask, so a dictionary word missing more letters than the typos allowed is passed over without an edit
//! distance; the query's words are marked once by their dictionary numbers and an entry is then checked by its
//! word numbers alone, never by its text; entries are numbered by rank, so a word too common to gather in full
//! gives its most important entries first, and the entries around the map's centre cell by cell.
use crate::build::norm_num;
use crate::format::{Shard, CELL, NONE, PFX_MIN_WORDS, UNIT};
use crate::memo::{Key, Memo};
use crate::scan;
use crate::stage::{self, Stage};
use crate::text;
use std::cell::RefCell;
use std::sync::Arc;

/// Words a query is read with at most (pairs of characters count one each: a Japanese address needs 16).
pub const MAX_WORDS: usize = 16;
/// A word whose entries (by name and by place) take more than this many bytes of posting lists is too common to
/// look at every one of them.
const CAP_BYTES: usize = 16_000;
/// When every word is common, another word's lists are walked up to this many bytes.
const COMMON_WALK: usize = 150_000;
/// How many entries of a common word are held as a set to meet another word's entries.
const SET_IDS: usize = 60_000;
/// A word's posting lists are walked in full to meet another word's places up to this many bytes.
const WALK_BYTES: usize = 400_000;
/// A place with at most this many bytes of entries is looked at whole.
const SMALL_PLACE: usize = 6_000;
/// How many entries a query looks at, at most: the most important ones, and those around the centre of the map.
const MAX_CANDIDATES: usize = 6_000;
/// How much a word counts that names the county, state or country an object or a street lies in (a town or a
/// part of a town: 0.7): "Kirchengasse 4, Bruck an der Leitha" is the street in the town, not in its county.
const FAR_ROLE: f32 = 0.4;
const MARKS: usize = 1 << 13;

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub q: String,
    pub lon: Option<f64>,
    pub lat: Option<f64>,
    pub limit: usize,
    /// west, south, east, north
    pub bbox: Option<[f64; 4]>,
    /// false: only the words as typed and what they begin
    pub typos: bool,
    /// the map's zoom (as Photon's `zoom`): how far the view around `lon`, `lat` reaches
    pub zoom: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub shard: u16,
    pub ent: u32,
    /// which of the street's house numbers, or NONE
    pub num: u32,
    pub score: f32,
    pub x: i32,
    pub y: i32,
}

// the dictionary words of this query, by word number: how well each query word means it
struct Marks {
    key: Vec<u32>,
    stamp: Vec<u32>,
    row: Vec<[f32; MAX_WORDS]>,
    epoch: u32,
    used: usize,
}
impl Marks {
    fn new() -> Marks {
        Marks { key: vec![0; MARKS], stamp: vec![0; MARKS], row: vec![[0.0; MAX_WORDS]; MARKS], epoch: 0, used: 0 }
    }
    fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamp.iter_mut().for_each(|x| *x = 0);
            self.epoch = 1;
        }
        self.used = 0;
    }
    #[inline]
    fn slot(&self, id: u32) -> (usize, bool) {
        let mut i = (id.wrapping_mul(0x9E37_79B1) >> 19) as usize & (MARKS - 1);
        loop {
            if self.stamp[i] != self.epoch {
                return (i, false);
            }
            if self.key[i] == id {
                return (i, true);
            }
            i = (i + 1) & (MARKS - 1);
        }
    }
    fn add(&mut self, id: u32, word: usize, score: f32) -> bool {
        let (i, found) = self.slot(id);
        if !found {
            if self.used >= MARKS / 2 {
                return false;
            }
            self.used += 1;
            self.stamp[i] = self.epoch;
            self.key[i] = id;
            self.row[i] = [0.0; MAX_WORDS];
        }
        let r = &mut self.row[i][word];
        *r = r.max(score);
        true
    }
    #[inline]
    fn get(&self, id: u32) -> Option<&[f32; MAX_WORDS]> {
        let (i, found) = self.slot(id);
        found.then(|| &self.row[i])
    }
}
// a set of entry numbers, emptied by raising a counter
struct IdSet {
    key: Vec<u32>,
    stamp: Vec<u32>,
    epoch: u32,
    used: usize,
}
const SET: usize = 1 << 17;
const SET_MAX: usize = SET - SET / 4;
impl IdSet {
    fn new() -> IdSet {
        IdSet { key: vec![0; SET], stamp: vec![0; SET], epoch: 0, used: 0 }
    }
    fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamp.iter_mut().for_each(|x| *x = 0);
            self.epoch = 1;
        }
        self.used = 0;
    }
    #[inline]
    fn slot(&self, id: u32) -> (usize, bool) {
        let mut i = (id.wrapping_mul(0x9E37_79B1) >> 15) as usize & (SET - 1);
        loop {
            if self.stamp[i] != self.epoch {
                return (i, false);
            }
            if self.key[i] == id {
                return (i, true);
            }
            i = (i + 1) & (SET - 1);
        }
    }
    fn add(&mut self, id: u32) {
        if self.used >= SET_MAX {
            return;
        }
        let (i, found) = self.slot(id);
        if !found {
            self.stamp[i] = self.epoch;
            self.key[i] = id;
            self.used += 1;
        }
    }
    #[inline]
    fn has(&self, id: u32) -> bool {
        self.slot(id).1
    }
}
type PostcodeMap = std::collections::HashMap<u32, String, std::hash::BuildHasherDefault<crate::memo::Fx>>;
struct Scratch {
    marks: Marks,
    set: IdSet,
    cands: Vec<u32>,
    near: Vec<u32>,
    hits: Vec<(Hit, u32)>,
    postcodes: PostcodeMap,
}
impl Scratch {
    fn new() -> Scratch {
        Scratch {
            marks: Marks::new(),
            set: IdSet::new(),
            cands: Vec::with_capacity(2048),
            near: Vec::with_capacity(512),
            hits: Vec::with_capacity(256),
            postcodes: Default::default(),
        }
    }
}
thread_local! {
    static TRACE: bool = std::env::var_os("TACHYON_TRACE").is_some() || std::env::var_os("ORTOLAN_TRACE").is_some();
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::new());
}

/// What a typed word may mean in a shard's dictionary.
#[derive(Default)]
pub struct Expansion {
    /// (word number, how well), the best first
    pub(crate) ids: Vec<(u32, f32)>,
    /// the words it begins, as a range of word numbers
    pub(crate) range: (u32, u32),
    pub(crate) chars: f32,
    pub(crate) bytes: usize,
    /// the place tuples the word names
    pub(crate) places: Vec<u32>,
    pub(crate) place_bytes: usize,
}

/// An expansion as one query uses it: the words the query's marks could hold, of the expansion (perhaps
/// remembered and shared).
struct Ex {
    x: Arc<Expansion>,
    ids: Vec<(u32, f32)>,
}
impl std::ops::Deref for Ex {
    type Target = Expansion;
    fn deref(&self) -> &Expansion {
        &self.x
    }
}

/// `strict`: in a query of several words, a word that is in use as typed is left as typed.
fn expand(s: &Shard, w: &str, prefix: bool, typos: bool, strict: bool) -> Expansion {
    let t_all = std::time::Instant::now();
    let x = expand_inner(s, w, prefix, typos, strict);
    stage::add(Stage::Expand, t_all);
    x
}

fn expand_inner(s: &Shard, w: &str, prefix: bool, typos: bool, strict: bool) -> Expansion {
    let dict = s.dict();
    let mut x = Expansion { chars: w.chars().count() as f32, ..Default::default() };
    let nchars = x.chars as usize;
    let exact = dict.find(w);
    if let Some(i) = exact {
        x.ids.push((i, 1.0));
    }
    if let Some(alt) = text::directional_alt(w, s.meta.langs) {
        if let Some(i) = dict.find(alt) {
            x.ids.push((i, 0.999));
        }
    }
    if prefix {
        x.range = dict.prefix_range(w);
        for alt in text::prefix_alts(w, s.meta.langs) {
            if let Some(i) = dict.find(alt) {
                x.ids.push((i, 0.9));
            }
        }
    }
    // (a common word typed in full, "Straße", "Wien": its typos would add only other common words, and the scan
    // costs the most of all; a rarer word, even one that exists, "Stefansplatz", still gets them)
    let common = exact.is_some_and(|i| s.post_bytes(i, i + 1) > if strict { 300 } else { 4000 });
    let first = w.chars().next().unwrap();
    if typos && nchars >= 4 && !first.is_numeric() && !common {
        let maxd = if nchars <= 7 { 1 } else { 2 };
        let qm = text::mask(w);
        let qp = text::pairs(w);
        let (masks, lens, pairs) = (s.masks(), s.lens(), s.pairs());
        let (lo, hi) = dict.prefix_range(&w[..first.len_utf8()]);
        let mut buf = String::new();
        let t_scan = std::time::Instant::now();
        // (the lengths first: a byte a word, and most words are too short or too long; then the letters and the
        // pairs: a word of the same letters in another order passes the letters, the pairs and the distance decide)
        let (lo_len, hi_len) = (nchars.saturating_sub(maxd) as u8, (nchars + maxd).min(255) as u8);
        let mut passed: Vec<u32> = Vec::new();
        scan::typo(lens, masks, pairs, lo as usize, hi as usize, lo_len, hi_len, qm, qp, maxd, &mut passed);
        dict.walk(&passed, &mut buf, |i, word| {
            if let Some(d) = text::word_distance(w, word, maxd) {
                if d > 0 {
                    x.ids.push((i, 0.85 - 0.15 * d as f32));
                }
            }
        });
        stage::add(Stage::Typo, t_scan);
        // a typo in what is still being typed: a word whose beginning is one typo away
        let t_scan = std::time::Instant::now();
        if prefix && nchars >= 5 {
            let second = first.len_utf8() + w[first.len_utf8()..].chars().next().map_or(0, char::len_utf8);
            let (lo, hi) = dict.prefix_range(&w[..second]);
            if hi - lo <= 200_000 {
                let longer = nchars.min(254) as u8;
                passed.clear();
                scan::prefix(lens, masks, pairs, lo as usize, hi as usize, longer, qm, qp, &mut passed);
                dict.walk(&passed, &mut buf, |i, word| {
                    let cut = word.char_indices().nth(nchars).map_or(word.len(), |c| c.0);
                    let head = &word[..cut];
                    // (the last letter typed is taken as right: a typo there is every word that begins like
                    // the letters before it)
                    if head != w && head.chars().next_back() == w.chars().next_back() && text::word_distance(w, head, 1).is_some() {
                        x.ids.push((i, 0.5));
                    }
                });
            }
            stage::add(Stage::TypoPrefix, t_scan);
        }
        let t_scan = std::time::Instant::now();
        // the same sound, only for a word that is not itself in the dictionary: "Weiringergasse" is the
        // Weyringergasse, "Daliastraße" the Thaliastraße (a first letter wrong, which the typos above never
        // reach), but "Mödling" stays Mödling and does not become Meidling
        if s.meta.langs & text::DE != 0 && exact.is_none() && w.bytes().all(|b| b.is_ascii_lowercase()) {
            let code = text::koeln(w);
            if code.len() >= 3 {
                let mut same = Vec::new();
                s.phon(text::code_hash(&code), |i| same.push(i));
                if same.len() <= 400 {
                    for i in same {
                        if text::koeln(dict.get(i, &mut buf)) == code {
                            x.ids.push((i, 0.55));
                        }
                    }
                }
            }
            stage::add(Stage::Sounds, t_scan);
        }
    }
    x.ids.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
    x.ids.dedup_by_key(|x| x.0);
    if x.ids.len() > 600 {
        x.ids.sort_by(|a, b| b.1.total_cmp(&a.1));
        x.ids.truncate(600);
    }
    x.bytes = x.ids.iter().map(|&(i, _)| s.post_bytes(i, i + 1)).sum::<usize>() + s.post_bytes(x.range.0, x.range.1);
    // (the best first, should there be more than a query's marks hold; a stable sort, so equals stay in word order)
    x.ids.sort_by(|a, b| b.1.total_cmp(&a.1));
    // the places it names: a town, a district, a county
    let begun = s.adm_with(x.range.0, x.range.1);
    if begun.len() > 4096 {
        x.place_bytes = usize::MAX / 4;
    } else {
        x.places.extend(begun.iter().map(|&p| p as u32));
        for &(i, _) in &x.ids {
            x.places.extend(s.adm_with(i, i + 1).iter().map(|&p| p as u32));
        }
        x.places.sort_unstable();
        x.places.dedup();
        x.place_bytes = x.places.iter().map(|&a| s.adm_member_bytes(a)).sum();
    }
    x
}

/// The entries of a set that lie around a point: cell by cell outwards until there are enough.
fn around(s: &Shard, lon: f64, lat: f64, set: &IdSet, cands: &mut Vec<u32>) {
    let (cx, cy) = (((lon * UNIT) as i32).div_euclid(CELL), ((lat * UNIT) as i32).div_euclid(CELL));
    let mut found = 0usize;
    for r in 0..=15i32 {
        for dx in -r..=r {
            for dy in -r..=r {
                if dx.abs() != r && dy.abs() != r {
                    continue;
                }
                s.cell(cx + dx, cy + dy, |id| {
                    if set.has(id) {
                        cands.push(id);
                        found += 1;
                    }
                });
            }
        }
        if found >= 300 {
            return;
        }
    }
}

/// Entries inside a bounding box: for boxes up to 256 grid cells, walk the cells directly and match
/// against `set` (or accept cell entries up to a cap if `set` overflowed on a tiny box); for larger
/// boxes, fall back to `around` at the map centre or box centre.
fn in_bbox(s: &Shard, b: [f64; 4], center: Option<(f64, f64)>, set: &IdSet, complete: bool, cands: &mut Vec<u32>) {
    let x0 = ((b[0] * UNIT).floor() as i32).div_euclid(CELL);
    let x1 = ((b[2] * UNIT).ceil() as i32).div_euclid(CELL);
    let y0 = ((b[1] * UNIT).floor() as i32).div_euclid(CELL);
    let y1 = ((b[3] * UNIT).ceil() as i32).div_euclid(CELL);
    let nx = (x1 - x0 + 1).max(0) as u64;
    let ny = (y1 - y0 + 1).max(0) as u64;
    let cells = nx.saturating_mul(ny);
    if cells > 256 {
        let (lon, lat) = center.unwrap_or(((b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5));
        around(s, lon, lat, set, cands);
        return;
    }
    let scan_all = !complete && cells <= 9;
    let cap = if scan_all { 4000 } else { 1000 };
    let mut found = 0usize;
    for cx in x0..=x1 {
        for cy in y0..=y1 {
            s.cell(cx, cy, |id| {
                if found < cap && (scan_all || set.has(id)) {
                    cands.push(id);
                    found += 1;
                }
            });
            if found >= cap {
                return;
            }
        }
    }
}

fn eq_norm_num(raw: &str, norm: &str) -> bool {
    raw.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).eq(norm.chars())
}

fn in_range(rest: &str, a: u32, n: u32) -> bool {
    let Some(b) = rest.strip_prefix('-') else { return false };
    let b = b.trim_start();
    let end = b.bytes().take_while(u8::is_ascii_digit).count();
    if end == 0 {
        return false;
    }
    match b[..end].parse::<u32>() {
        Ok(b) => a <= n && n <= b && ((n - a) % 2 == 0 || n == b),
        Err(_) => false,
    }
}

pub fn metres(lon1: f64, lat1: f64, lon2: f64, lat2: f64) -> f64 {
    let mut dlon = (lon1 - lon2) % 360.0;
    if dlon > 180.0 {
        dlon -= 360.0;
    } else if dlon < -180.0 {
        dlon += 360.0;
    }
    (dlon * 111_320.0 * lat1.to_radians().cos()).hypot((lat1 - lat2) * 110_540.0)
}

/// The best entries of one shard for a query. `shard` is only written into the hits.
pub fn search(s: &Shard, shard: u16, p: &Query) -> Vec<Hit> {
    search_full(s, shard, p).0
}

/// The best entries of one shard, and whether one of them has every word of the query (as typed, or with
/// typos when they are tried).
pub fn search_full(s: &Shard, shard: u16, p: &Query) -> (Vec<Hit>, bool) {
    search_memo(s, shard, p, None)
}

/// `search_full` with the expansions of its words remembered in `memo` (the same answers).
pub fn search_memo(s: &Shard, shard: u16, p: &Query, memo: Option<&Memo>) -> (Vec<Hit>, bool) {
    let (h, f, _) = search_typed(s, shard, p, memo);
    (h, f)
}

/// `search_memo`, and whether an answer with every word was found with the words as typed (two words or more,
/// no typo needed).
pub fn search_typed(s: &Shard, shard: u16, p: &Query, memo: Option<&Memo>) -> (Vec<Hit>, bool, bool) {
    let t = std::time::Instant::now();
    let out = search_shard(s, shard, p, memo.filter(|m| m.enabled()));
    stage::add(Stage::Shard, t);
    out
}

thread_local! {
    /// the words of the last query, in each set of languages it was read in: a query asks several shards
    static WORDS: RefCell<(String, Vec<(u32, std::rc::Rc<Vec<String>>)>)> = RefCell::new((String::new(), Vec::new()));
}

thread_local! {
    static PARSED: RefCell<(String, std::rc::Rc<text::Parsed>)> = RefCell::new((String::new(), Default::default()));
}

/// `text::parse`, remembered for the last query of this thread.
pub fn parse_of(q: &str) -> std::rc::Rc<text::Parsed> {
    PARSED.with(|c| {
        let mut c = c.borrow_mut();
        if c.0 != q || c.0.is_empty() {
            *c = (q.to_string(), std::rc::Rc::new(text::parse(q)));
        }
        c.1.clone()
    })
}

/// `text::words`, remembered for the last query of this thread.
pub fn words_of(q: &str, langs: u32) -> std::rc::Rc<Vec<String>> {
    WORDS.with(|c| {
        let mut c = c.borrow_mut();
        if c.0 != q {
            c.0.clear();
            c.0.push_str(q);
            c.1.clear();
        }
        if let Some((_, w)) = c.1.iter().find(|x| x.0 == langs) {
            return w.clone();
        }
        let w = std::rc::Rc::new(text::words(q, langs));
        c.1.push((langs, w.clone()));
        w
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SplitMode {
    /// Split compound words only when every resulting token exists in `s`'s dictionary (allowing a prefix on
    /// the last token when `last_text` is true). Skips typo queries in ~100 ns with zero wasted search passes.
    Exact,
    /// Split only words absent from `s`'s dictionary, used as a fast fallback after a typo scan still failed.
    UnknownOnly,
}

fn word_in_dict(dict: crate::format::Fc<'_>, w: &str, prefix: bool) -> bool {
    if prefix {
        let (a, b) = dict.prefix_range(w);
        b > a
    } else {
        dict.find(w).is_some()
    }
}

/// Splits compound German/Dutch street words inside a multi-word query (e.g. `["maria", "theresienstrasse"]`
/// -> `["maria", "theresien", "strasse"]`) so half-hyphenated queries match hyphenated street names without
/// changing the shard format.
fn split_compound_words<'a>(
    s: &Shard,
    words: &[&'a str],
    langs: u32,
    after_comma_mask: u32,
    last_text: bool,
    mode: SplitMode,
) -> Option<(Vec<&'a str>, u32)> {
    if words.len() < 2 || langs & (text::DE | text::NL) == 0 {
        return None;
    }
    let nt = words.len();
    // Fast pre-check: avoid touching the dictionary unless at least one word has a splittable street suffix.
    if !words.iter().any(|&w| text::split_suffix(w, langs).is_some()) {
        return None;
    }
    let dict = s.dict();
    let mut parts: [Option<(&'a str, &'static str)>; MAX_WORDS] = [None; MAX_WORDS];
    let mut extra = 0usize;
    for (i, &w) in words.iter().enumerate() {
        let is_last = last_text && i + 1 == nt;
        match mode {
            SplitMode::Exact => {
                if let Some((stem, suffix)) = text::split_suffix(w, langs) {
                    if dict.find(stem).is_some() && word_in_dict(dict, suffix, is_last) {
                        parts[i] = Some((stem, suffix));
                        extra += 1;
                        continue;
                    }
                }
                if !word_in_dict(dict, w, is_last) {
                    return None;
                }
            }
            SplitMode::UnknownOnly => {
                if !word_in_dict(dict, w, is_last) {
                    if let Some((stem, suffix)) = text::split_suffix(w, langs) {
                        parts[i] = Some((stem, suffix));
                        extra += 1;
                    } else {
                        // Another non-splittable word is also absent from this shard (e.g. a foreign city in
                        // World search): skip the fallback typo pass on irrelevant shards.
                        return None;
                    }
                }
            }
        }
    }
    if extra == 0 || nt + extra > MAX_WORDS {
        return None;
    }
    let mut out = Vec::with_capacity(nt + extra);
    let mut mask = 0u32;
    for (i, &w) in words.iter().enumerate() {
        let after = i < 32 && (after_comma_mask & (1 << i)) != 0;
        if let Some((stem, suffix)) = parts[i] {
            if after && out.len() < 32 {
                mask |= 1 << out.len();
            }
            out.push(stem);
            if after && out.len() < 32 {
                mask |= 1 << out.len();
            }
            out.push(suffix);
        } else {
            if after && out.len() < 32 {
                mask |= 1 << out.len();
            }
            out.push(w);
        }
    }
    Some((out, mask))
}

fn merge_split_hits(base: &mut Vec<Hit>, extra: Vec<Hit>, limit: usize) {
    for mut h in extra {
        h.score -= 0.02;
        if let Some(ex) = base.iter_mut().find(|x| x.ent == h.ent && x.num == h.num) {
            if h.score > ex.score {
                ex.score = h.score;
            }
        } else {
            base.push(h);
        }
    }
    base.sort_by(|a, b| b.score.total_cmp(&a.score));
    base.truncate(limit);
}

/// On a full exact hit without house numbers, only consider a split pass when a trailing word (`words[1..]`,
/// e.g. `"Maria Theresienstraße"`) is a splittable compound whose stem exists in `s`, and either the top hit is
/// weak (`score < 4.0`) or only a single rare street matched (`hits.len() == 1 && post_bytes < 64`). Normal
/// `<street> <city>` queries have their compound at `words[0]` and return `false` without touching the dictionary.
fn should_merge_full_split(s: &Shard, words: &[&str], hits: &[Hit], langs: u32) -> bool {
    if hits.len() > 2 || langs & (text::DE | text::NL) == 0 || words.len() < 2 {
        return false;
    }
    let weak = hits.first().is_none_or(|h| h.score < 4.0);
    if !weak && hits.len() > 1 {
        return false;
    }
    let mut dict_opt = None;
    for &w in &words[1..] {
        let Some((stem, _)) = text::split_suffix(w, langs) else {
            continue;
        };
        let dict = *dict_opt.get_or_insert_with(|| s.dict());
        if dict.find(stem).is_none() {
            continue;
        }
        if weak || dict.find(w).is_none_or(|id| s.post_bytes(id, id + 1) < 64) {
            return true;
        }
    }
    false
}

fn search_shard(s: &Shard, shard: u16, p: &Query, memo: Option<&Memo>) -> (Vec<Hit>, bool, bool) {
    let all = words_of(&p.q, s.meta.langs);
    if all.is_empty() || s.n_ents == 0 {
        return (vec![], false, false);
    }
    let digit = |w: &str| w.as_bytes()[0].is_ascii_digit();
    let mut last_text = !digit(all.last().unwrap());
    // House numbers are read from the query as typed, so "4/2" and "12-14" stay one house number: its digits and
    // letters, and how many of them are the leading number. A number inside a name ("国道266号", "US-101") is a
    // word of the text like any other.
    let parsed = parse_of(&p.q);
    let mut nums: Vec<(String, usize)> = parsed.nums.iter().take(32).cloned().collect();
    let text = words_of(&parsed.text, s.meta.langs);
    let mut words: Vec<&str> = text.iter().take(MAX_WORDS).map(String::as_str).collect();
    if words.is_empty() {
        // only numbers: a postcode, or a name that is a number; allow prefix autocomplete on the last token
        words = all.iter().take(MAX_WORDS).map(String::as_str).collect();
        nums.clear();
        last_text = true;
    }
    let after_comma_mask: u32 = if let Some((_, after)) = p.q.split_once(',') {
        let after_words = text::words(after, s.meta.langs);
        let mut mask = 0u32;
        for (i, w) in words.iter().enumerate() {
            if i < 32 && after_words.iter().any(|aw| aw == w) {
                mask |= 1 << i;
            }
        }
        mask
    } else {
        0
    };
    SCRATCH.with(|m| {
        let sc = &mut *m.borrow_mut();
        // Most queries are spelled right. From two words on, the words are first taken as typed; only when no
        // entry has all of them are typos and sounds tried.
        if words.len() >= 2 && p.typos {
            let (mut hits, full) = run(s, shard, p, &words, &nums, after_comma_mask, last_text, false, true, sc, memo);
            if full {
                if nums.is_empty() && should_merge_full_split(s, &words, &hits, s.meta.langs) {
                    if let Some((sw, smask)) =
                        split_compound_words(s, &words, s.meta.langs, after_comma_mask, last_text, SplitMode::Exact)
                    {
                        let (shits, sfull) = run(s, shard, p, &sw, &nums, smask, last_text, false, true, sc, memo);
                        if sfull && !shits.is_empty() {
                            merge_split_hits(&mut hits, shits, p.limit);
                        }
                    }
                }
                return (hits, true, true);
            }
            // Before falling back to typo scans, try splitting compound street words when every resulting token
            // exists in the shard ("Franz Josefskai", "Kurt Schumacherstraße", "Sankt Veitgasse"): exact hits
            // here are both more accurate and faster than a typo scan.
            if let Some((sw, smask)) =
                split_compound_words(s, &words, s.meta.langs, after_comma_mask, last_text, SplitMode::Exact)
            {
                let (shits, sfull) = run(s, shard, p, &sw, &nums, smask, last_text, false, true, sc, memo);
                if sfull {
                    return (shits, true, true);
                }
            }
        }
        let (mut hits, mut full) = run(s, shard, p, &words, &nums, after_comma_mask, last_text, p.typos, false, sc, memo);
        if words.len() >= 2 {
            if full && !p.typos && nums.is_empty() && should_merge_full_split(s, &words, &hits, s.meta.langs) {
                if let Some((sw, smask)) =
                    split_compound_words(s, &words, s.meta.langs, after_comma_mask, last_text, SplitMode::Exact)
                {
                    let (shits, sfull) = run(s, shard, p, &sw, &nums, smask, last_text, false, false, sc, memo);
                    if sfull && !shits.is_empty() {
                        merge_split_hits(&mut hits, shits, p.limit);
                    }
                }
            } else if !full {
                let mode = if !p.typos { SplitMode::Exact } else { SplitMode::UnknownOnly };
                if let Some((sw, smask)) = split_compound_words(s, &words, s.meta.langs, after_comma_mask, last_text, mode) {
                    let (shits, sfull) = run(s, shard, p, &sw, &nums, smask, last_text, p.typos, false, sc, memo);
                    if sfull {
                        return (shits, true, !p.typos);
                    }
                    if !shits.is_empty() {
                        merge_split_hits(&mut hits, shits, p.limit);
                        full |= sfull;
                    }
                }
            }
        }
        (hits, full, full && !p.typos && words.len() >= 2)
    })
}

#[allow(clippy::too_many_arguments)]
fn run(
    s: &Shard,
    shard: u16,
    p: &Query,
    words: &[&str],
    nums: &[(String, usize)],
    after_comma_mask: u32,
    last_text: bool,
    typos: bool,
    speculative_exact: bool,
    sc: &mut Scratch,
    memo: Option<&Memo>,
) -> (Vec<Hit>, bool) {
    let m = &mut sc.marks;
    let set = &mut sc.set;
    let cands = &mut sc.cands;
    let near = &mut sc.near;
    let hits = &mut sc.hits;
    let postcodes = &mut sc.postcodes;
    cands.clear();
    near.clear();
    hits.clear();
    postcodes.clear();
    let nt = words.len();
    let lens = s.lens();
    m.clear();
    let t0 = std::time::Instant::now();
    let mut exp: Vec<Ex> = Vec::with_capacity(nt);
    for (i, w) in words.iter().enumerate() {
        let prefix = last_text && i == nt - 1;
        let strict = nt >= 2;
        // (only expansions with typos are remembered: the others cost little)
        let x = match memo.filter(|_| typos) {
            Some(memo) => {
                let k = Key { shard, flags: prefix as u8 | (strict as u8) << 1, word: (*w).into() };
                let st = if prefix { Stage::MemoLast } else { Stage::MemoWord };
                match memo.get(&k) {
                    Some(x) => {
                        stage::add_nanos(st, 1);
                        x
                    }
                    None => {
                        stage::add_nanos(st, 0);
                        let x = Arc::new(expand(s, w, prefix, typos, strict));
                        memo.put(k, x.clone());
                        x
                    }
                }
            }
            None => Arc::new(expand(s, w, prefix, typos, strict)),
        };
        // (the best first, should there be more than the marks hold)
        let ids = x.ids.iter().copied().filter(|&(id, sc)| m.add(id, i, sc)).collect();
        exp.push(Ex { x, ids });
    }
    let t1 = std::time::Instant::now();
    // a number that is part of a name ("5th Avenue", "Straße des 17. Juni")
    let dict = s.dict();
    let num_word: Vec<u32> = nums.iter().map(|n| dict.find(&n.0).unwrap_or(NONE)).collect();
    let (plo, phi) = exp[nt - 1].range;
    let pchars = exp[nt - 1].chars;
    let begins = |t: u32| -> f32 {
        if t >= plo && t < phi && lens[t as usize] as f32 > pchars {
            0.55 + 0.4 * pchars / lens[t as usize] as f32
        } else {
            0.0
        }
    };

    // ---- the entries to check: every entry of a word that is not too common; else the most important ones of
    // the rarest word and those around the centre of the map
    let names = |i: usize, each: &mut dyn FnMut(u32) -> bool| {
        for &(id, _) in &exp[i].ids {
            for e in s.postings(id) {
                if !each(e) {
                    return;
                }
            }
        }
        for id in exp[i].range.0..exp[i].range.1 {
            for e in s.postings(id) {
                if !each(e) {
                    return;
                }
            }
        }
    };
    // Every answer names or lies in every word of the query (all but one, from three words on). So it is enough
    // to start from the rarest word: the entries that carry it in their name, and the entries of the places it
    // names that carry another word of the query. When typos are tried the second rarest too, should the rarest
    // be the word an answer may lack.
    let cost = |i: usize| if nt == 1 { exp[i].bytes } else { exp[i].bytes.saturating_add(exp[i].place_bytes) };
    let mut order: Vec<usize> = (0..nt).collect();
    order.sort_by_key(|&i| cost(i));
    // From three words on an answer may lack one. Where words are pairs of characters (Chinese, Japanese, Thai),
    // one wrong character breaks two pairs, and a pair across the border of a town and a street ("市岩" in
    // "佐久市岩村田") is in no name: one in three may be missing.
    let is_pair: Vec<bool> = words.iter().map(|w| w.chars().any(text::is_ngram_script)).collect();
    let pairs = is_pair.iter().filter(|&&p| p).count();
    let allowed = if nt >= 3 { (pairs / 3).max(1) } else { 0 };
    // (as many words to start from as may be missing, and one: an answer has at least one of them)
    let pivots = if pairs >= 3 && typos { allowed + 1 } else if nt >= 3 && typos { 2 } else { 1 };
    if cost(order[0]) <= CAP_BYTES {
        let mut skipped_pivot = false;
        for &i in order.iter().take(pivots) {
            if cost(i) > CAP_BYTES {
                skipped_pivot = true;
                continue;
            }
            names(i, &mut |e| {
                cands.push(e);
                true
            });
            if exp[i].places.is_empty() || nt == 1 {
                continue;
            }
            if exp[i].place_bytes <= SMALL_PLACE {
                for &a in &exp[i].places {
                    s.adm_members(a, |e| cands.push(e));
                }
                continue;
            }
            set.clear();
            for &a in &exp[i].places {
                s.adm_members(a, |e| set.add(e));
            }
            for k in (0..nt).filter(|&k| k != i && exp[k].bytes <= WALK_BYTES) {
                names(k, &mut |e| {
                    if set.has(e) {
                        cands.push(e);
                    }
                    true
                });
            }
        }
        // When a rare cross-boundary CJK pair (e.g. "市本" in "仙台市本町") took order[0] and the next pivot
        // exceeded CAP_BYTES, also intersect the two rarest remaining words so valid entries are not starved.
        if skipped_pivot && pairs >= 2 && nt >= 3 {
            let mut rest: Vec<usize> = order[1..].to_vec();
            rest.sort_by_key(|&i| exp[i].bytes);
            let (a, b) = (rest[0], rest[1]);
            for (u, v, both) in [(a, b, true), (b, a, false)] {
                if !both && (exp[v].places.is_empty() || exp[v].place_bytes > 2 * COMMON_WALK) {
                    continue;
                }
                set.clear();
                let mut held = 0;
                names(u, &mut |e| {
                    set.add(e);
                    held += 1;
                    held < SET_IDS
                });
                if both && exp[v].bytes <= COMMON_WALK {
                    names(v, &mut |e| {
                        if set.has(e) {
                            cands.push(e);
                        }
                        true
                    });
                }
                if exp[v].place_bytes <= 2 * COMMON_WALK {
                    for &t in &exp[v].places {
                        s.adm_members(t, |e| {
                            if set.has(e) {
                                cands.push(e);
                            }
                        });
                    }
                }
            }
        }
        // Exact pass-1 pre-intersection (step 36): when every query word must match (`speculative_exact` or
        // `allowed == 0`) and `cands` is large enough that walking a small second word's postings pays back
        // far more in `Score` than it costs in `Gather`, intersect before decoding entries.
        if !typos && (speculative_exact || allowed == 0) && nt >= 2 && cands.len() > 600 {
            let max_walk = (cands.len() * 12).min(64_000);
            if let Some(&k) = order[1..].iter().find(|&&k| {
                let is_last_pfx = last_text && k == nt - 1;
                !is_last_pfx && exp[k].bytes.saturating_add(exp[k].place_bytes) <= max_walk
            }) {
                set.clear();
                names(k, &mut |e| {
                    set.add(e);
                    true
                });
                for &a in &exp[k].places {
                    s.adm_members(a, |e| set.add(e));
                }
                if set.used < SET_MAX {
                    cands.retain(|&e| set.has(e));
                }
            }
        }
    } else if nt >= 2 {
        // every word is common: the entries that carry the two rarest by name, or one by name in a place the
        // other names
        order.sort_by_key(|&i| exp[i].bytes);
        let (a, b) = (order[0], order[1]);
        for (u, v, both) in [(a, b, true), (b, a, false)] {
            if !both && (exp[v].places.is_empty() || exp[v].place_bytes > 2 * COMMON_WALK) {
                continue;
            }
            set.clear();
            let mut held = 0;
            names(u, &mut |e| {
                set.add(e);
                held += 1;
                held < SET_IDS
            });
            if both && exp[v].bytes <= COMMON_WALK {
                names(v, &mut |e| {
                    if set.has(e) {
                        cands.push(e);
                    }
                    true
                });
            }
            if exp[v].place_bytes <= 2 * COMMON_WALK {
                for &t in &exp[v].places {
                    s.adm_members(t, |e| {
                        if set.has(e) {
                            cands.push(e);
                        }
                    });
                }
            }
            if both {
                // the rarer word's entries inside the bounding box or around the centre of the map, else its most important ones
                if let Some(b) = p.bbox {
                    in_bbox(s, b, p.lon.zip(p.lat), set, held < SET_IDS, near);
                } else if let (Some(lon), Some(lat)) = (p.lon, p.lat) {
                    around(s, lon, lat, set, near);
                } else {
                    let mut n = 0;
                    names(u, &mut |e| {
                        cands.push(e);
                        n += 1;
                        n < 1500
                    });
                }
            }
        }
    } else {
        // one common word: its most important entries, and its entries inside the bounding box or around the map centre
        let i = 0;
        for &(id, _) in exp[i].ids.iter().take(3000) {
            cands.extend(s.postings(id).take(40));
            if cands.len() >= 4000 {
                break;
            }
        }
        let (lo, hi) = exp[i].range;
        if hi > lo {
            let top = if (hi - lo) as usize > PFX_MIN_WORDS { s.prefix_top(words[i]) } else { None };
            match top {
                Some(top) => cands.extend_from_slice(top),
                None => {
                    for id in (lo..hi).take(3000) {
                        cands.extend(s.postings(id).take(40));
                    }
                }
            }
        }
        if p.bbox.is_some() || (p.lon.is_some() && p.lat.is_some()) {
            set.clear();
            let mut held = 0;
            names(i, &mut |e| {
                set.add(e);
                held += 1;
                held < SET_IDS
            });
            if let Some(b) = p.bbox {
                in_bbox(s, b, p.lon.zip(p.lat), set, held < SET_IDS, near);
            } else if let (Some(lon), Some(lat)) = (p.lon, p.lat) {
                around(s, lon, lat, set, near);
            }
        }
    }
    // (entry numbers are ranks: the first are the most important)
    cands.sort_unstable();
    cands.dedup();
    cands.truncate(MAX_CANDIDATES);
    if !near.is_empty() {
        cands.extend_from_slice(near);
        cands.sort_unstable();
        cands.dedup();
    }
    let t2 = std::time::Instant::now();
    stage::add_nanos(Stage::Gather, (t2 - t1).as_nanos() as u64);

    // ---- each entry checked against every word of the query
    let mut full = false;
    let mut toks = [0u32; 96];
    let mut buf = String::new();
    let block = s.meta.cc == "jp";
    let mut dup_mask = 0u32;
    for i in 0..nt.min(32) {
        if words.iter().filter(|&&w| w == words[i]).count() >= 2 {
            dup_mask |= 1 << i;
        }
    }
    let mut cursor = (usize::MAX, 0usize, 0usize);
    // 1-entry stack caches for `e.adm` and `e.class` scoring: consecutive candidates in the same town or of the
    // same class skip varints & hash probes
    let mut adm_cache: (u32, [f32; MAX_WORDS], [f32; MAX_WORDS], u32, u32) = (NONE, [0.0; MAX_WORDS], [0.0; MAX_WORDS], 0, 0);
    let mut cls_cache: (u32, [f32; MAX_WORDS], u32, bool) = (NONE, [0.0; MAX_WORDS], 0, false);
    for &id in cands.iter() {
        let (e, n) = s.ent_tokens(id, &mut toks, &mut cursor);
        if let Some(b) = p.bbox {
            if e.nnum == 0 {
                let (x, y) = (e.lon(), e.lat());
                if x < b[0] || x > b[2] || y < b[1] || y > b[3] {
                    continue;
                }
            }
        }
        let (nn, nw) = (e.nn as usize, e.nw as usize);
        let mut best = [0f32; MAX_WORDS];
        let mut by_name = false;
        let (mut covered, mut exact) = (0u32, 0u32);
        let mut split_part = false;
        let mut num_named = 0u32;
        // which query words a name names at all, exactly, and which another name or spelling of it names exactly
        let (mut name_mask, mut exact_name_mask, mut alt_mask) = (0u32, 0u32, 0u32);
        let named = nn + e.nx as usize;
        for (j, &t) in toks[..n].iter().enumerate() {
            let role = if j < nw {
                1.0
            } else if j < named {
                0.92
            } else {
                0.7
            };
            let pre = begins(t);
            let row = m.get(t);
            if j < nn {
                for (k, &word) in num_word.iter().enumerate().take(32) {
                    if word == t {
                        num_named |= 1 << k;
                        if j < nw && j < 32 {
                            covered |= 1 << j;
                            exact |= 1 << j;
                        }
                    }
                }
            }
            if row.is_none() && pre == 0.0 {
                continue;
            }
            for i in 0..nt {
                let mut r = row.map_or(0.0, |r| r[i]);
                if i == nt - 1 {
                    r = r.max(pre);
                }
                if r <= 0.0 {
                    continue;
                }
                best[i] = best[i].max(r * role);
                if j >= named {
                    continue;
                }
                by_name = true;
                name_mask |= 1 << i;
                if r >= 0.999 {
                    exact_name_mask |= 1 << i;
                }
                if j >= nw && r >= 0.999 {
                    alt_mask |= 1 << i;
                }
                if j < nw && j < 32 {
                    covered |= 1 << j;
                    if r >= 0.999 {
                        exact |= 1 << j;
                    }
                }
                if j == nn && e.joined {
                    covered = u32::MAX;
                    if r >= 0.999 {
                        exact = u32::MAX;
                    }
                } else if j >= nn {
                    split_part = true;
                }
            }
        }
        // what its kind is called (single pass over class words, 1-entry cached across consecutive equal classes)
        if cls_cache.0 != e.class {
            let mut cb = [0.0f32; MAX_WORDS];
            let mut cm = 0u32;
            let mut any = false;
            s.class(e.class).words(|t| {
                let pre = begins(t);
                let row = m.get(t);
                if row.is_none() && pre == 0.0 {
                    return;
                }
                for i in 0..nt {
                    let mut r = row.map_or(0.0, |r| r[i]);
                    if i == nt - 1 {
                        r = r.max(pre);
                    }
                    if r > 0.0 {
                        any = true;
                        cb[i] = cb[i].max(r * 0.8);
                        if (r >= 0.85 || (i == nt - 1 && pre > 0.0)) && i < 32 {
                            cm |= 1 << i;
                        }
                    }
                }
            });
            cls_cache = (e.class, cb, cm, any);
        }
        let mut cls = [false; MAX_WORDS];
        let any_cls = cls_cache.2 != 0;
        if cls_cache.3 {
            by_name = true;
            for i in 0..nt {
                if cls_cache.1[i] > 0.0 {
                    best[i] = best[i].max(cls_cache.1[i]);
                }
                if i < 32 && cls_cache.2 & (1 << i) != 0 {
                    cls[i] = true;
                }
            }
        }
        let kind_hit = any_cls && nums.is_empty() && cls[..nt].iter().all(|&c| c);
        // the kind and a town ("Apotheke Mödling"): words for what it is, the others where it lies (not its name)
        let named_before = name_mask;
        // (a street whose name is a number, as blocks in Japan: named by a number of the query)
        if !by_name && num_named == 0 {
            continue;
        }
        let mut adm_near_exact = 0u32;
        let mut adm_all_exact = 0u32;
        if e.adm != NONE && (nt >= 2 || best[..nt].iter().any(|&b| b <= 0.0)) {
            if adm_cache.0 != e.adm {
                let a = s.adm(e.adm);
                let (mut nb, mut fb) = ([0.0f32; MAX_WORDS], [0.0f32; MAX_WORDS]);
                let (mut ne, mut fe) = (0u32, 0u32);
                a.near(|t| {
                    let pre = begins(t);
                    let row = m.get(t);
                    if row.is_none() && pre == 0.0 {
                        return;
                    }
                    for i in 0..nt {
                        let mut r = row.map_or(0.0, |r| r[i]);
                        if i == nt - 1 {
                            r = r.max(pre);
                        }
                        if r > 0.0 {
                            nb[i] = nb[i].max(r);
                            if r >= 0.999 && i < 32 {
                                ne |= 1 << i;
                            }
                        }
                    }
                });
                a.far(|t| {
                    let pre = begins(t);
                    let row = m.get(t);
                    if row.is_none() && pre == 0.0 {
                        return;
                    }
                    for i in 0..nt {
                        let mut r = row.map_or(0.0, |r| r[i]);
                        if i == nt - 1 {
                            r = r.max(pre);
                        }
                        if r > 0.0 {
                            fb[i] = fb[i].max(r);
                            if r >= 0.999 && i < 32 {
                                fe |= 1 << i;
                            }
                        }
                    }
                });
                adm_cache = (e.adm, nb, fb, ne, ne | fe);
            }
            let far_role = if e.kind == 0 { 0.7 } else { FAR_ROLE };
            adm_near_exact = adm_cache.3;
            adm_all_exact = adm_cache.4;
            for i in 0..nt {
                if adm_cache.1[i] > 0.0 {
                    best[i] = best[i].max(adm_cache.1[i] * 0.7);
                }
                if adm_cache.2[i] > 0.0 {
                    best[i] = best[i].max(adm_cache.2[i] * far_role);
                }
            }
        }
        let unmatched = best[..nt].iter().filter(|&&b| b <= 0.0).count();
        if unmatched > allowed {
            continue;
        }
        let kind_town = !kind_hit
            && any_cls
            && nums.is_empty()
            && nt >= 2
            && unmatched == 0
            && e.adm != NONE
            && (0..nt).all(|i| cls[i] || (named_before & (1 << i) == 0 && (adm_all_exact & (1 << i) != 0)));
        full |= unmatched == 0;
        let nwc = (nw as u32).clamp(1, 32);
        let all_words = if nwc >= 32 { u32::MAX } else { (1u32 << nwc) - 1 };
        let mut cov = (covered & all_words).count_ones() as f32 / nwc as f32;
        if cov == 0.0 && split_part {
            cov = 0.6;
        }
        // found by another of its names ("Athens" for Αθήνα, "Beograd" for Београд): as good as most of the name
        if alt_mask != 0 {
            cov = cov.max(0.8 * alt_mask.count_ones() as f32 / name_mask.count_ones() as f32);
        }
        let mut full_exact = unmatched == 0 && exact & all_words == all_words;
        // When a place (`kind == 0`) matches its English or translated display name completely
        // ("Rome" -> Roma, "Athens" -> Αθήνα, "Venice" -> Venezia, "Cologne" -> Köln, "Vienna" -> Wien),
        // score it on par with an exact local-name match so major cities do not lose to small namesakes.
        if e.kind == 0 && alt_mask != 0 && unmatched == 0 && !full_exact {
            let matches_full = |sid: u32, buf: &mut String| -> bool {
                if sid == NONE {
                    return false;
                }
                let aw = text::words(s.strs().get(sid, buf), s.meta.langs);
                !aw.is_empty() && aw.len() <= nt && aw.iter().all(|w| words.iter().any(|qw| qw == w))
            };
            let mut alt_buf = String::new();
            if matches_full(e.name_en, &mut alt_buf)
                || s.lang_name(id, "de").is_some_and(|sid| matches_full(sid, &mut alt_buf))
                || s.lang_name(id, "fr").is_some_and(|sid| matches_full(sid, &mut alt_buf))
                || s.lang_name(id, "it").is_some_and(|sid| matches_full(sid, &mut alt_buf))
            {
                for i in 0..nt {
                    if i < 32 && alt_mask & (1 << i) != 0 {
                        best[i] = best[i].max(1.0);
                    }
                }
                cov = 1.0;
                full_exact = true;
            }
        }
        let text_avg = best[..nt].iter().sum::<f32>() / nt as f32;
        // (a missing pair of characters costs less than a missing word)
        let missing_cost: f32 = (0..nt).filter(|&i| best[i] <= 0.0).map(|i| if is_pair[i] { 0.5 } else { 2.0 }).sum();
        let mut score = 3.0 * text_avg + 1.2 * cov + 2.5 * (e.imp as f32 / 255.0) - missing_cost;
        if full_exact {
            score += 0.6;
        }
        // exact city/district/locality match that is not already an exact display-name word (or appears repeatedly /
        // after a comma): "Hagener Straße, Hagen" beats "Hagener Straße" in Drolshagen, and "Hüttentalstraße,
        // Siegen" beats Kreuztal in Kreis Siegen-Wittgenstein
        let place_hits = (adm_near_exact & (!exact_name_mask | dup_mask | after_comma_mask)).count_ones();
        if place_hits > 0 {
            score += (place_hits as f32 * 0.35).min(0.70);
        }
        if kind_town {
            // (an object of that kind in that town, before one that only has the word in its name)
            score += 2.5;
        }
        score += match (e.kind, e.rank >> 4) {
            (0, 1) => 0.6,
            (0, 2) => 0.45,
            (0, 3) => 0.25,
            (0, 4) => 0.3,
            (0, 5) => 0.1,
            (0, _) => 0.05,
            (1, _) => 0.25,
            _ => 0.0,
        };

        // ---- house numbers and postcodes
        let mut num = NONE;
        let (mut hx, mut hy) = (e.x, e.y);
        let mut missing = 0;
        // (a postcode is normalised once a query, however many candidates share it)
        let postcode: &str = if e.postcode != NONE && !nums.is_empty() {
            postcodes.entry(e.postcode).or_insert_with(|| norm_num(s.strs().get(e.postcode, &mut buf)))
        } else {
            ""
        };
        for (k, (q, digits)) in nums.iter().enumerate() {
            let digits = *digits;
            let typing = !last_text && k == nums.len() - 1;
            if !postcode.is_empty() && postcode == q.as_str() {
                score += 0.3;
                continue;
            }
            if k < 32 && num_named & (1 << k) != 0 {
                score += 0.5;
                continue;
            }
            if num == NONE && e.nnum > 0 {
                let lead: u32 = q[..digits].parse().unwrap_or(u32::MAX);
                let rest = &q[digits..];
                // the number itself, else one that begins with it ("12-16", "12a"), else a range on the house
                // that holds it ("5" of "3-5", "7" of "3-9" on the same side), else, while it is still being
                // typed, the first that begins so ("12" of "121")
                let mut found: Option<(u32, f32, i32, i32)> = None;
                s.nums(&e, |i, h| {
                    if h.n == u32::MAX {
                        if found.is_none() && eq_norm_num(h.rest, q) {
                            found = Some((i, 1.2, h.x, h.y));
                        }
                        return found.is_none();
                    }
                    if h.n == lead {
                        if eq_norm_num(h.rest, rest) {
                            found = Some((i, 1.2, h.x, h.y));
                            return false;
                        }
                        if found.is_none() {
                            found = Some((i, 0.8, h.x, h.y));
                        }
                    } else if h.n < lead {
                        // (in Japan "9-1" is block 9, house 1, never the houses 9 to 1)
                        if found.is_none() && !block && in_range(h.rest, h.n, lead) {
                            found = Some((i, 0.8, h.x, h.y));
                        }
                    } else if typing && found.is_none() {
                        if norm_num(&h.text()).starts_with(q.as_str()) {
                            found = Some((i, 0.6, h.x, h.y));
                            return false;
                        }
                    } else if !typing {
                        return false;
                    }
                    true
                });
                if let Some((i, bonus, x, y)) = found {
                    num = i;
                    (hx, hy) = (x, y);
                    score += bonus;
                    continue;
                }
            }
            if e.hnr != NONE && eq_norm_num(s.strs().get(e.hnr, &mut buf), q) {
                score += 0.8;
                continue;
            }
            missing += 1;
        }
        if let Some(b) = p.bbox {
            let (fx, fy) = (hx as f64 / UNIT, hy as f64 / UNIT);
            if fx < b[0] || fx > b[2] || fy < b[1] || fy > b[3] {
                continue;
            }
        }
        if missing > 0 {
            // a number the street does not have: the street itself, further down
            score -= if num != NONE {
                0.2
            } else if e.nnum > 0 {
                0.5
            } else {
                0.8
            } * missing as f32;
        }
        if let (Some(lon), Some(lat)) = (p.lon, p.lat) {
            // near the centre of the map first: use exact house coordinates for houses, and nearest point on the
            // bounding box for streets so long highways/avenues are not penalized by a far centroid
            let (px, py) = if num != NONE {
                (hx as f64 / UNIT, hy as f64 / UNIT)
            } else if let Some([w, n, ea, s]) = e.ext {
                if e.kind == 1 {
                    (lon.clamp(w as f64 / UNIT, ea as f64 / UNIT), lat.clamp(s as f64 / UNIT, n as f64 / UNIT))
                } else {
                    (e.lon(), e.lat())
                }
            } else {
                (e.lon(), e.lat())
            };
            let km = metres(lon, lat, px, py) / 1000.0;
            score += 2.0 / (1.0 + km as f32 / 3.0);
            if kind_hit {
                // objects of the kind asked for, nearest first, over the scale of the view: before anything that
                // only carries the word in its name
                let scale = (crate::world::view_km(lat, p.zoom) / 4.0).max(0.5) as f32;
                score += 3.0 + 3.0 / (1.0 + km as f32 / scale);
            }
        }
        hits.push((Hit { shard, ent: id, num, score, x: hx, y: hy }, e.name));
    }
    stage::add(Stage::Score, t2);
    if TRACE.with(|t| *t) {
        eprintln!(
            "trace ({} words): expand {} µs (ids {:?}, ranges {:?}, bytes {:?}), gather {} µs ({} candidates, order {:?}), score {} µs ({} hits)",
            words.len(),
            (t1 - t0).as_micros(),
            exp.iter().map(|x| x.ids.len()).collect::<Vec<_>>(),
            exp.iter().map(|x| x.range.1 - x.range.0).collect::<Vec<_>>(),
            exp.iter().map(|x| x.bytes).collect::<Vec<_>>(),
            (t2 - t1).as_micros(),
            cands.len(),
            order,
            t2.elapsed().as_micros(),
            hits.len()
        );
    }
    hits.sort_by(|a, b| b.0.score.total_cmp(&a.0.score));
    // the same thing twice (a station's building and its platform, two pieces of one street): once
    let mut out: Vec<Hit> = Vec::with_capacity(p.limit);
    let mut kept: Vec<(u32, u32, i32, i32)> = Vec::new();
    for &(h, name) in hits.iter() {
        let near_hit = |k: &(u32, u32, i32, i32)| metres(k.2 as f64 / UNIT, k.3 as f64 / UNIT, h.x as f64 / UNIT, h.y as f64 / UNIT) < 400.0;
        if kept.iter().any(|k| k.0 == name && (k.1 == NONE) == (h.num == NONE) && near_hit(k)) {
            continue;
        }
        kept.push((name, h.num, h.x, h.y));
        out.push(h);
        if out.len() >= p.limit {
            break;
        }
    }
    (out, full)
}
