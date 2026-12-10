//! The shard file: one read-only file per country, memory-mapped, never loaded.
//!
//! A shard is a header, a table of sections and the sections themselves, each starting on an 8-byte boundary so
//! the arrays of numbers in it can be read in place. Nothing is parsed when a shard opens: the operating system
//! pages in what a search touches and drops it again under memory pressure. docs/format.md describes every
//! section.
use memmap2::Mmap;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

pub const MAGIC: &[u8; 8] = b"TACHYON\x03";
/// Legacy v3 shard magic accepted on read.
pub const MAGIC_LEGACY: &[u8; 8] = b"ORTOLAN\x03";
pub const NONE: u32 = u32::MAX;
/// Strings and words are front-coded in blocks of this many.
pub const FC_BLOCK: usize = 16;
/// Entry records are addressed in blocks of this many.
pub const ENT_BLOCK: usize = 8;
/// Coordinates are kept in units of 1e-5 degrees (about a metre).
pub const UNIT: f64 = 1e5;
/// The grid's cells are this many units wide: 0.01 degrees, about a kilometre.
pub const CELL: i32 = 1000;
/// How many of its most important entries a very common beginning of a word keeps ready.
pub const PFX_TOP: usize = 64;
pub const PFX_KEY: usize = 16;
/// A beginning shared by more words than this keeps its most important entries ready.
pub const PFX_MIN_WORDS: usize = 1500;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Sec {
    Meta = 1,
    StrBlocks,
    StrData,
    DictBlocks,
    DictData,
    DictMask,
    DictLen,
    PostOff,
    PostData,
    EntBlocks,
    EntData,
    AdmOff,
    AdmData,
    ClsOff,
    ClsData,
    NumData,
    GridKeys,
    GridOff,
    GridData,
    Phon,
    PfxKeys,
    PfxIds,
    Cover,
    DictPairs,
    AdmWords,
    AdmMemOff,
    AdmMem,
    GeomOff,
    GeomData,
    LangNames,
    WordBloom,
    AdmLangNames,
}
const N_SEC: usize = 33;

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Meta {
    /// ISO country code in lower case, or "world" for the shard of places known everywhere
    pub cc: String,
    pub langs: u32,
    pub built: String,
    pub data_date: String,
    pub sources: Vec<String>,
    pub entries: u64,
    pub words: u64,
    pub strings: u64,
    pub house_numbers: u64,
    /// west, south, east, north in degrees
    pub bbox: [f64; 4],
    /// the point coordinates are counted from, in units
    pub origin: [i32; 2],
    /// country code -> its name, and its names by language
    pub countries: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}

/* ------------------------------------------------------------------------------------------------ varints */

pub fn put(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}
pub fn put_signed(v: i64, out: &mut Vec<u8>) {
    put(((v << 1) ^ (v >> 63)) as u64, out)
}
#[inline]
pub fn get(b: &[u8], pos: &mut usize) -> u64 {
    let mut v = 0u64;
    let mut shift = 0u32;
    while *pos < b.len() {
        let x = b[*pos];
        *pos += 1;
        if shift < 64 {
            v |= ((x & 0x7f) as u64) << shift;
        }
        if x < 0x80 {
            return v;
        }
        shift += 7;
    }
    v
}
#[inline]
pub fn get_signed(b: &[u8], pos: &mut usize) -> i64 {
    let v = get(b, pos);
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/* ------------------------------------------------------------------------------------------------ writing */

pub struct Writer {
    w: BufWriter<File>,
    pos: u64,
    table: Vec<(u32, u64, u64)>,
    open: Option<(u32, u64)>,
}
const HEADER: u64 = 16 + (N_SEC as u64) * 24;

impl Writer {
    pub fn create(path: &Path) -> io::Result<Writer> {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
        w.write_all(&vec![0u8; HEADER as usize])?;
        Ok(Writer { w, pos: HEADER, table: Vec::new(), open: None })
    }
    pub fn begin(&mut self, s: Sec) -> io::Result<()> {
        assert!(self.open.is_none());
        let pad = (8 - self.pos % 8) % 8;
        self.w.write_all(&[0u8; 8][..pad as usize])?;
        self.pos += pad;
        self.open = Some((s as u32, self.pos));
        Ok(())
    }
    pub fn write(&mut self, b: &[u8]) -> io::Result<()> {
        self.pos += b.len() as u64;
        self.w.write_all(b)
    }
    /// How many bytes the open section has so far.
    pub fn len(&self) -> u64 {
        self.pos - self.open.expect("a section is open").1
    }
    pub fn end(&mut self) {
        let (id, start) = self.open.take().expect("a section is open");
        self.table.push((id, start, self.pos - start));
    }
    pub fn section(&mut self, s: Sec, b: &[u8]) -> io::Result<()> {
        self.begin(s)?;
        self.write(b)?;
        self.end();
        Ok(())
    }
    pub fn section_u32(&mut self, s: Sec, v: &[u32]) -> io::Result<()> {
        self.begin(s)?;
        for x in v {
            self.write(&x.to_le_bytes())?;
        }
        self.end();
        Ok(())
    }
    pub fn section_u64(&mut self, s: Sec, v: &[u64]) -> io::Result<()> {
        self.begin(s)?;
        for x in v {
            self.write(&x.to_le_bytes())?;
        }
        self.end();
        Ok(())
    }
    pub fn finish(mut self) -> io::Result<u64> {
        self.w.flush()?;
        let mut f = self.w.into_inner().map_err(|e| e.into_error())?;
        f.seek(SeekFrom::Start(0))?;
        let mut head = Vec::with_capacity(HEADER as usize);
        head.extend_from_slice(MAGIC);
        head.extend_from_slice(&(self.table.len() as u64).to_le_bytes());
        for (id, off, len) in &self.table {
            head.extend_from_slice(&(*id as u64).to_le_bytes());
            head.extend_from_slice(&off.to_le_bytes());
            head.extend_from_slice(&len.to_le_bytes());
        }
        f.write_all(&head)?;
        f.sync_all()?;
        Ok(self.pos)
    }
}

/// Sorted strings, front-coded: the first of every block in full, the others as what they share with the one
/// before and what follows. Returns the offset of every block.
pub fn write_front_coded<S: AsRef<str>>(w: &mut Writer, sorted: &[S]) -> io::Result<Vec<u32>> {
    let mut blocks = Vec::with_capacity(sorted.len() / FC_BLOCK + 1);
    let mut buf = Vec::with_capacity(256);
    let mut prev: &[u8] = b"";
    for (i, s) in sorted.iter().enumerate() {
        let s = s.as_ref().as_bytes();
        buf.clear();
        if i % FC_BLOCK == 0 {
            let at = w.len();
            assert!(at <= u32::MAX as u64, "string section over 4 GB: split the shard");
            blocks.push(at as u32);
            put(s.len() as u64, &mut buf);
            buf.extend_from_slice(s);
        } else {
            let mut lcp = prev.iter().zip(s).take_while(|(a, b)| a == b).count();
            while lcp > 0 && lcp < s.len() && (s[lcp] & 0xC0) == 0x80 {
                lcp -= 1; // never cut inside a character
            }
            put(lcp as u64, &mut buf);
            put((s.len() - lcp) as u64, &mut buf);
            buf.extend_from_slice(&s[lcp..]);
        }
        w.write(&buf)?;
        prev = s;
    }
    Ok(blocks)
}

/* ------------------------------------------------------------------------------------------------ reading */

/// Stack-backed byte scratch for front-coded decoding: zero heap allocations for strings up to 256 bytes.
struct FcBuf {
    stack: [u8; 256],
    len: usize,
    heap: Vec<u8>,
    on_heap: bool,
}
impl FcBuf {
    #[inline]
    fn new() -> FcBuf {
        FcBuf { stack: [0; 256], len: 0, heap: Vec::new(), on_heap: false }
    }
    #[inline]
    fn clear(&mut self) {
        self.len = 0;
        self.heap.clear();
        self.on_heap = false;
    }
    #[inline]
    fn truncate(&mut self, n: usize) {
        if self.on_heap {
            self.heap.truncate(n.min(self.heap.len()));
        } else {
            self.len = n.min(self.len);
        }
    }
    #[inline]
    fn extend(&mut self, bytes: &[u8]) {
        if !self.on_heap && self.len + bytes.len() <= self.stack.len() {
            self.stack[self.len..self.len + bytes.len()].copy_from_slice(bytes);
            self.len += bytes.len();
            return;
        }
        if !self.on_heap {
            self.heap.clear();
            self.heap.extend_from_slice(&self.stack[..self.len]);
            self.on_heap = true;
        }
        self.heap.extend_from_slice(bytes);
    }
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        if self.on_heap {
            &self.heap
        } else {
            &self.stack[..self.len]
        }
    }
}

/// Two independent 64-bit hashes for a shard's per-word Bloom filter (`tag = 0` for whole words, `1` for 3-char prefixes).
#[inline]
pub fn bloom_hashes(tag: u8, bytes: &[u8]) -> (u64, u64) {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (tag as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut h1 = h ^ (h >> 30);
    h1 = h1.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h1 ^= h1 >> 27;
    h1 = h1.wrapping_mul(0x94d0_49bb_1331_11eb);
    h1 ^= h1 >> 31;
    let mut h2 = h1.wrapping_add(0x9e37_79b9_7f4a_7c15);
    h2 = (h2 ^ (h2 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h2 = (h2 ^ (h2 >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h2 ^= h2 >> 31;
    (h1, h2)
}

/// First three UTF-8 characters of `w`, or `None` if `w` has fewer than three characters.
#[inline]
pub fn prefix3(w: &str) -> Option<&str> {
    let mut it = w.char_indices();
    it.next()?;
    it.next()?;
    it.next()?;
    Some(match it.next() {
        Some((end, _)) => &w[..end],
        None => w,
    })
}

/// A front-coded set of sorted strings, read in place.
#[derive(Clone, Copy)]
pub struct Fc<'a> {
    blocks: &'a [u32],
    data: &'a [u8],
    pub len: u32,
}

impl<'a> Fc<'a> {
    fn head(&self, b: usize) -> &'a str {
        let Some(&off) = self.blocks.get(b) else { return "" };
        let mut p = off as usize;
        let n = get(self.data, &mut p) as usize;
        self.data.get(p..p.saturating_add(n)).and_then(|s| std::str::from_utf8(s).ok()).unwrap_or("")
    }
    /// The string with this number, written into `buf`.
    pub fn get<'b>(&self, id: u32, buf: &'b mut String) -> &'b str {
        buf.clear();
        let b = id as usize / FC_BLOCK;
        let Some(&off) = self.blocks.get(b) else { return "" };
        let mut p = off as usize;
        let n = get(self.data, &mut p) as usize;
        let Some(first) = self.data.get(p..p.saturating_add(n)) else { return "" };
        let mut tmp = FcBuf::new();
        tmp.extend(first);
        p += n;
        for _ in 0..id as usize % FC_BLOCK {
            let lcp = get(self.data, &mut p) as usize;
            let n = get(self.data, &mut p) as usize;
            let Some(rest) = self.data.get(p..p.saturating_add(n)) else { break };
            tmp.truncate(lcp);
            tmp.extend(rest);
            p += n;
        }
        if let Ok(s) = std::str::from_utf8(tmp.as_bytes()) {
            buf.push_str(s);
        }
        buf.as_str()
    }
    pub fn string(&self, id: u32) -> String {
        let mut s = String::new();
        self.get(id, &mut s);
        s
    }
    /// The number of the first string that is not below `s`.
    pub fn lower_bound(&self, s: &str) -> u32 {
        // the last block whose first string is not above s
        let (mut lo, mut hi) = (0usize, self.blocks.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.head(mid) <= s {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return 0;
        }
        let b = lo - 1;
        let mut found = self.len.min(((b + 1) * FC_BLOCK) as u32);
        let mut buf = String::new();
        self.scan((b * FC_BLOCK) as u32, found, &mut buf, |id, w| {
            if w >= s {
                found = id;
                return false;
            }
            true
        });
        found
    }
    pub fn find(&self, s: &str) -> Option<u32> {
        let i = self.lower_bound(s);
        let mut buf = String::new();
        (i < self.len && self.get(i, &mut buf) == s).then_some(i)
    }
    /// The numbers [lo, hi) of the strings that begin with `p`.
    pub fn prefix_range(&self, p: &str) -> (u32, u32) {
        let lo = self.lower_bound(p);
        let mut end = p.as_bytes().to_vec();
        // the smallest string above everything that begins with p
        while let Some(last) = end.pop() {
            if last < 0xFF {
                end.push(last + 1);
                break;
            }
        }
        if end.is_empty() {
            return (lo, self.len);
        }
        // (compared as bytes: the bumped end may not be valid text)
        let hi = self.lower_bound_bytes(&end);
        (lo, hi.max(lo))
    }
    fn lower_bound_bytes(&self, s: &[u8]) -> u32 {
        let (mut lo, mut hi) = (0usize, self.blocks.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.head(mid).as_bytes() <= s {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return 0;
        }
        let b = lo - 1;
        let mut found = self.len.min(((b + 1) * FC_BLOCK) as u32);
        let mut buf = String::new();
        self.scan((b * FC_BLOCK) as u32, found, &mut buf, |id, w| {
            if w.as_bytes() >= s {
                found = id;
                return false;
            }
            true
        });
        found
    }
    /// The strings with these numbers (in ascending order), each given to `each`: the strings of one block are
    /// decoded in one walk, not one walk each.
    pub fn walk(&self, ids: &[u32], buf: &mut String, mut each: impl FnMut(u32, &str)) {
        buf.clear();
        let mut v = FcBuf::new();
        // the string decoded last, and where the next begins
        let mut at: Option<(u32, usize)> = None;
        for &id in ids {
            let (mut cur, mut p) = match at {
                Some((c, p)) if c / FC_BLOCK as u32 == id / FC_BLOCK as u32 && c <= id => (c, p),
                _ => {
                    let b = id as usize / FC_BLOCK;
                    let Some(&off) = self.blocks.get(b) else { continue };
                    let mut p = off as usize;
                    let n = get(self.data, &mut p) as usize;
                    let Some(first) = self.data.get(p..p.saturating_add(n)) else { continue };
                    v.clear();
                    v.extend(first);
                    ((b * FC_BLOCK) as u32, p + n)
                }
            };
            while cur < id {
                let lcp = get(self.data, &mut p) as usize;
                let n = get(self.data, &mut p) as usize;
                let Some(rest) = self.data.get(p..p.saturating_add(n)) else { break };
                v.truncate(lcp);
                v.extend(rest);
                p += n;
                cur += 1;
            }
            at = Some((cur, p));
            if let Ok(s) = std::str::from_utf8(v.as_bytes()) {
                each(id, s);
            }
        }
    }
    /// Every string from `lo` up to `hi` in order, until `each` returns false.
    pub fn scan(&self, lo: u32, hi: u32, buf: &mut String, mut each: impl FnMut(u32, &str) -> bool) {
        let hi = hi.min(self.len);
        if lo >= hi {
            return;
        }
        buf.clear();
        let mut v = FcBuf::new();
        let mut id = (lo as usize / FC_BLOCK * FC_BLOCK) as u32;
        let Some(&off) = self.blocks.get(id as usize / FC_BLOCK) else { return };
        let mut p = off as usize;
        while id < hi {
            if id as usize % FC_BLOCK == 0 {
                let n = get(self.data, &mut p) as usize;
                let Some(first) = self.data.get(p..p.saturating_add(n)) else { return };
                v.clear();
                v.extend(first);
                p += n;
            } else {
                let lcp = get(self.data, &mut p) as usize;
                let n = get(self.data, &mut p) as usize;
                let Some(rest) = self.data.get(p..p.saturating_add(n)) else { return };
                v.truncate(lcp);
                v.extend(rest);
                p += n;
            }
            if id >= lo {
                if let Ok(s) = std::str::from_utf8(v.as_bytes()) {
                    if !each(id, s) {
                        return;
                    }
                }
            }
            id += 1;
        }
    }
}

/// One entry, decoded from its record.
#[derive(Clone, Copy, Default)]
pub struct Ent<'a> {
    /// 0 a place, 1 a street, 2 a named object
    pub kind: u8,
    /// the first extra word is the display name's words written together
    pub joined: bool,
    pub class: u32,
    pub name: u32,
    pub name_en: u32,
    pub adm: u32,
    pub postcode: u32,
    pub street: u32,
    pub hnr: u32,
    /// in units of 1e-5 degrees
    pub x: i32,
    pub y: i32,
    /// west, north, east, south
    pub ext: Option<[i32; 4]>,
    pub imp: u8,
    /// low four bits: what it is as an address (`atype`), high four: how large a place (`psize`)
    pub rank: u8,
    pub osm_type: u8,
    pub osm_id: u64,
    /// how many of the name words are the display name's
    pub nw: u8,
    pub nn: u8,
    pub nx: u8,
    /// words of the street a named object stands on
    pub nc: u8,
    toks: &'a [u8],
    pub num_off: u64,
    pub nnum: u32,
}
/// What an entry is as part of an address (Photon's `type`).
pub const ATYPE: [&str; 9] = ["house", "street", "locality", "district", "city", "county", "state", "country", "other"];
pub fn atype(name: &str) -> u8 {
    ATYPE.iter().position(|a| *a == name).unwrap_or(8) as u8
}
/// How large a place is: 0 none, 1 city, 2 town, 3 village, 4 part of a town, 5 an administrative area, 6 other.
pub fn psize(key: &str, value: &str) -> u8 {
    match (key, value) {
        ("place", "city") => 1,
        ("place", "town") => 2,
        ("place", "village") => 3,
        ("place", "suburb" | "borough" | "quarter") => 4,
        ("boundary", "administrative") => 5,
        _ => 6,
    }
}
pub const F_EXT: u8 = 4;
pub const F_NUM: u8 = 8;
pub const F_OSM: u8 = 16;
pub const F_EN: u8 = 32;
pub const F_ADDR: u8 = 64;
pub const F_JOINED: u8 = 128;

impl Ent<'_> {
    /// Its word numbers: names first, then extras, then the words of its street. Returns how many.
    #[inline]
    pub fn tokens(&self, out: &mut [u32; 96]) -> usize {
        let n = (self.nn as usize + self.nx as usize + self.nc as usize).min(96);
        let mut p = 0;
        for slot in out.iter_mut().take(n) {
            *slot = get(self.toks, &mut p) as u32;
        }
        n
    }
    pub fn lon(&self) -> f64 {
        self.x as f64 / UNIT
    }
    pub fn lat(&self) -> f64 {
        self.y as f64 / UNIT
    }
}

/// The places an entry lies in, kept once for all entries that share them.
pub struct Adm<'a> {
    pub city: u32,
    pub district: u32,
    pub county: u32,
    pub state: u32,
    pub cc: u32,
    /// the neighbourhood or quarter
    pub locality: u32,
    near: &'a [u8],
    far: &'a [u8],
}
impl Adm<'_> {
    /// Word numbers of the city and the district.
    pub fn near(&self, mut each: impl FnMut(u32)) {
        let mut p = 0;
        while p < self.near.len() {
            each(get(self.near, &mut p) as u32)
        }
    }
    /// Word numbers of the county, the state and the country.
    pub fn far(&self, mut each: impl FnMut(u32)) {
        let mut p = 0;
        while p < self.far.len() {
            each(get(self.far, &mut p) as u32)
        }
    }
}

pub struct Class<'a> {
    pub key: u32,
    pub value: u32,
    words: &'a [u8],
}
impl Class<'_> {
    /// Word numbers of what people call this kind of object ("pharmacy", "Apotheke").
    pub fn words(&self, mut each: impl FnMut(u32)) {
        let mut p = 0;
        while p < self.words.len() {
            each(get(self.words, &mut p) as u32)
        }
    }
}

/// One house number of a street.
pub struct Num<'a> {
    /// the leading number ("12" of "12-16"), u32::MAX when it does not begin with one
    pub n: u32,
    /// what follows the leading number ("a", "-16"), or all of it
    pub rest: &'a str,
    pub x: i32,
    pub y: i32,
}
impl Num<'_> {
    pub fn text(&self) -> String {
        if self.n == u32::MAX {
            self.rest.to_string()
        } else {
            format!("{}{}", self.n, self.rest)
        }
    }
}

pub struct Shard {
    map: Mmap,
    sec: [(usize, usize); N_SEC],
    pub meta: Meta,
    pub n_ents: u32,
    pub n_words: u32,
    /// the file it was opened from: path, inode, size, modification time (seconds and nanoseconds)
    pub ident: (std::path::PathBuf, u64, u64, i64, i64),
}

/// The sections every question touches: the dictionary and its masks, pairs and lengths, where postings and
/// entries begin, the place words, the grid's keys and the prefix keys (warm start, level 0).
pub const LEVEL0: [Sec; 18] = [
    Sec::Meta,
    Sec::DictBlocks,
    Sec::DictData,
    Sec::DictMask,
    Sec::DictLen,
    Sec::DictPairs,
    Sec::PostOff,
    Sec::EntBlocks,
    Sec::AdmOff,
    Sec::AdmWords,
    Sec::AdmMemOff,
    Sec::ClsOff,
    Sec::ClsData,
    Sec::GridKeys,
    Sec::GridOff,
    Sec::PfxKeys,
    Sec::Phon,
    Sec::WordBloom,
];
/// The rest: postings, entries, strings, house numbers, places, the grid, street lines, translated names (level 1).
pub const LEVEL1: [Sec; 14] = [
    Sec::PostData,
    Sec::EntData,
    Sec::StrBlocks,
    Sec::StrData,
    Sec::AdmData,
    Sec::AdmMem,
    Sec::NumData,
    Sec::GridData,
    Sec::PfxIds,
    Sec::Cover,
    Sec::GeomOff,
    Sec::GeomData,
    Sec::LangNames,
    Sec::AdmLangNames,
];

fn cast<T>(b: &[u8]) -> &[T] {
    let (a, mid, _) = unsafe { b.align_to::<T>() };
    assert!(a.is_empty(), "section not aligned");
    mid
}

impl Shard {
    pub fn open(path: &Path) -> Result<Shard, String> {
        if cfg!(target_endian = "big") {
            return Err("shard files are little-endian".into());
        }
        let f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let ident = {
            use std::os::unix::fs::MetadataExt;
            let m = f.metadata().map_err(|e| format!("{}: {e}", path.display()))?;
            (path.to_path_buf(), m.ino(), m.len(), m.mtime(), m.mtime_nsec())
        };
        let map = unsafe { Mmap::map(&f) }.map_err(|e| format!("{}: {e}", path.display()))?;
        if map.len() < 16 || (&map[..8] != MAGIC && &map[..8] != MAGIC_LEGACY) {
            return Err(format!("{}: not a shard of this version", path.display()));
        }
        let n = u64::from_le_bytes(map[8..16].try_into().unwrap()) as usize;
        let n_read = n.min(N_SEC);
        if map.len() < 16 + n_read * 24 {
            return Err(format!("{}: truncated section table", path.display()));
        }
        let mut sec = [(0usize, 0usize); N_SEC];
        for i in 0..n_read {
            let at = 16 + i * 24;
            let f = |k: usize| u64::from_le_bytes(map[at + k * 8..at + k * 8 + 8].try_into().unwrap()) as usize;
            let (id, off, len) = (f(0), f(1), f(2));
            if id < N_SEC && off.checked_add(len).is_some_and(|end| end <= map.len()) {
                sec[id] = (off, len);
            } else {
                return Err(format!("{}: a section lies outside the file", path.display()));
            }
        }
        for s in [
            Sec::StrBlocks,
            Sec::DictBlocks,
            Sec::PostOff,
            Sec::AdmOff,
            Sec::ClsOff,
            Sec::GridKeys,
            Sec::GridOff,
            Sec::PfxIds,
            Sec::AdmMemOff,
        ] {
            let (off, len) = sec[s as usize];
            if off % 4 != 0 || len % 4 != 0 {
                return Err(format!("{}: section {:?} not aligned to 4 bytes", path.display(), s));
            }
        }
        for s in [Sec::DictMask, Sec::DictPairs, Sec::EntBlocks, Sec::Phon, Sec::AdmWords, Sec::GeomOff, Sec::LangNames, Sec::AdmLangNames] {
            let (off, len) = sec[s as usize];
            if off % 8 != 0 || len % 8 != 0 {
                return Err(format!("{}: section {:?} not aligned to 8 bytes", path.display(), s));
            }
        }
        let (_, cov_len) = sec[Sec::Cover as usize];
        if cov_len != 0 && cov_len < 360 * 180 / 8 {
            return Err(format!("{}: coverage section truncated ({cov_len} bytes)", path.display()));
        }
        let (o, l) = sec[Sec::Meta as usize];
        let meta: Meta = serde_json::from_slice(&map[o..o + l]).map_err(|e| format!("{}: {e}", path.display()))?;
        let (n_ents, n_words) = (meta.entries as u32, meta.words as u32);
        let shard = Shard { map, sec, meta, n_ents, n_words, ident };
        shard.validate_tables(path)?;
        Ok(shard)
    }
    /// Verifies that every offset table in the shard is monotonic, within its data section, and matches `meta`
    /// counts, so a truncated or malformed shard is rejected on open instead of panicking on queries.
    fn validate_tables(&self, path: &Path) -> Result<(), String> {
        let check_u32 = |name: &str, off_sec: Sec, data_sec: Sec, min_len: usize| -> Result<(), String> {
            let offs: &[u32] = cast(self.s(off_sec));
            let dlen = self.s(data_sec).len();
            if offs.len() < min_len {
                return Err(format!("{}: {name} truncated ({} < {min_len})", path.display(), offs.len()));
            }
            if offs.is_empty() {
                return Ok(());
            }
            let mut prev = 0u32;
            for &v in offs {
                if v < prev || (v as usize) > dlen {
                    return Err(format!("{}: {name} has out-of-bounds or non-monotonic offset ({v} vs {prev}/{dlen})", path.display()));
                }
                prev = v;
            }
            Ok(())
        };
        let nw = self.n_words as usize;
        let ne = self.n_ents as usize;
        if cast::<u64>(self.s(Sec::DictMask)).len() < nw
            || cast::<u64>(self.s(Sec::DictPairs)).len() < nw
            || self.s(Sec::DictLen).len() < nw
        {
            return Err(format!("{}: word metadata sections shorter than meta.words ({nw})", path.display()));
        }
        check_u32("PostOff", Sec::PostOff, Sec::PostData, if nw > 0 { nw + 1 } else { 0 })?;
        check_u32("AdmOff", Sec::AdmOff, Sec::AdmData, 0)?;
        check_u32("AdmMemOff", Sec::AdmMemOff, Sec::AdmMem, 0)?;
        check_u32("ClsOff", Sec::ClsOff, Sec::ClsData, 0)?;
        check_u32("StrBlocks", Sec::StrBlocks, Sec::StrData, 0)?;
        check_u32("DictBlocks", Sec::DictBlocks, Sec::DictData, 0)?;
        let n_grid = cast::<u32>(self.s(Sec::GridKeys)).len();
        check_u32("GridOff", Sec::GridOff, Sec::GridData, if n_grid > 0 { n_grid + 1 } else { 0 })?;
        let ent_blocks: &[u64] = cast(self.s(Sec::EntBlocks));
        let need_blocks = ne.div_ceil(ENT_BLOCK);
        let ent_len = self.s(Sec::EntData).len() as u64;
        if ent_blocks.len() < need_blocks {
            return Err(format!("{}: EntBlocks truncated ({} < {need_blocks})", path.display(), ent_blocks.len()));
        }
        let mut prev_eb = 0u64;
        for &v in ent_blocks {
            if v < prev_eb || v > ent_len {
                return Err(format!("{}: EntBlocks offset out of bounds ({v} > {ent_len})", path.display()));
            }
            prev_eb = v;
        }
        let geom_len = self.s(Sec::GeomData).len();
        for &entry in cast::<u64>(self.s(Sec::GeomOff)) {
            if (entry & 0xffff_ffff) as usize > geom_len {
                return Err(format!("{}: GeomOff offset out of bounds", path.display()));
            }
        }
        Ok(())
    }
    /// Bytes of the sections of a warm level (0 or 1).
    pub fn level_bytes(&self, level: u8) -> usize {
        let secs: &[Sec] = if level == 0 { &LEVEL0 } else { &LEVEL1 };
        secs.iter().map(|&s| self.sec[s as usize].1).sum()
    }
    /// Reads the sections of a warm level into memory, in file order, at most `budget` bytes (it is lowered by
    /// what was read). Returns the bytes read. The pages are read ahead in large pieces, which a disk does far
    /// faster than the single pages a cold search faults in one after the other.
    pub fn warm(&self, level: u8, budget: &mut usize) -> usize {
        let secs: &[Sec] = if level == 0 { &LEVEL0 } else { &LEVEL1 };
        let mut ranges: Vec<(usize, usize)> = secs.iter().map(|&s| self.sec[s as usize]).filter(|r| r.1 > 0).collect();
        ranges.sort_unstable();
        let mut done = 0;
        const PIECE: usize = 4 << 20;
        for (off, len) in ranges {
            // (from the start of the page that holds the section's first byte)
            let (start, end) = (off & !4095, off + len);
            let mut at = start;
            while at < end {
                if *budget == 0 {
                    return done;
                }
                let n = (end - at).min(PIECE).min(*budget);
                #[cfg(target_os = "linux")]
                let populated = self.map.advise_range(memmap2::Advice::PopulateRead, at, n).is_ok();
                #[cfg(not(target_os = "linux"))]
                let populated = false;
                if !populated {
                    let _ = self.map.advise_range(memmap2::Advice::WillNeed, at, n);
                    let mut sum = 0u8;
                    for p in (at..at + n).step_by(4096) {
                        sum = sum.wrapping_add(unsafe { std::ptr::read_volatile(&self.map[p]) });
                    }
                    std::hint::black_box(sum);
                }
                at += n;
                done += n;
                *budget -= n;
            }
        }
        done
    }
    #[inline]
    fn s(&self, s: Sec) -> &[u8] {
        let (o, l) = self.sec[s as usize];
        &self.map[o..o + l]
    }
    pub fn file_len(&self) -> usize {
        self.map.len()
    }
    pub fn section_sizes(&self) -> Vec<(u32, usize)> {
        (1..N_SEC).map(|i| (i as u32, self.sec[i].1)).collect()
    }
    pub fn strs(&self) -> Fc<'_> {
        Fc { blocks: cast(self.s(Sec::StrBlocks)), data: self.s(Sec::StrData), len: self.meta.strings as u32 }
    }
    pub fn dict(&self) -> Fc<'_> {
        Fc { blocks: cast(self.s(Sec::DictBlocks)), data: self.s(Sec::DictData), len: self.n_words }
    }
    pub fn str(&self, id: u32) -> Option<String> {
        (id != NONE).then(|| self.strs().string(id))
    }
    pub fn masks(&self) -> &[u64] {
        cast(self.s(Sec::DictMask))
    }
    pub fn lens(&self) -> &[u8] {
        self.s(Sec::DictLen)
    }
    /// Per word, which pairs of neighbouring letters it has (64 bits, several pairs a bit).
    pub fn pairs(&self) -> &[u64] {
        cast(self.s(Sec::DictPairs))
    }
    /// The place tuples that carry a word in their town, district, county, state or country.
    pub fn adm_with(&self, lo: u32, hi: u32) -> &[u64] {
        let v: &[u64] = cast(self.s(Sec::AdmWords));
        let a = v.partition_point(|x| ((x >> 32) as u32) < lo);
        let b = a + v[a..].partition_point(|x| ((x >> 32) as u32) < hi);
        &v[a..b]
    }
    /// How many bytes the list of a place tuple's entries takes.
    pub fn adm_member_bytes(&self, adm: u32) -> usize {
        let off: &[u32] = cast(self.s(Sec::AdmMemOff));
        (off[adm as usize + 1] - off[adm as usize]) as usize
    }
    /// The entries that lie in a place tuple, in rank order.
    pub fn adm_members(&self, adm: u32, mut each: impl FnMut(u32)) {
        let off: &[u32] = cast(self.s(Sec::AdmMemOff));
        let b = &self.s(Sec::AdmMem)[off[adm as usize] as usize..off[adm as usize + 1] as usize];
        let (mut p, mut id) = (0, 0u32);
        while p < b.len() {
            id += get(b, &mut p) as u32;
            each(id);
        }
    }
    fn post_off(&self) -> &[u32] {
        cast(self.s(Sec::PostOff))
    }
    /// How many bytes the posting lists of the words [lo, hi) take: a quick measure of how common they are.
    pub fn post_bytes(&self, lo: u32, hi: u32) -> usize {
        let o = self.post_off();
        (o[hi as usize] - o[lo as usize]) as usize
    }
    /// The entries that carry this word, most important first.
    pub fn postings(&self, w: u32) -> Postings<'_> {
        let o = self.post_off();
        let b = &self.s(Sec::PostData)[o[w as usize] as usize..o[w as usize + 1] as usize];
        let mut pos = 0;
        let left = if b.is_empty() { 0 } else { get(b, &mut pos) as u32 };
        Postings { b, pos, left, last: 0 }
    }
    pub fn ent(&self, id: u32) -> Ent<'_> {
        let mut cur = (usize::MAX, 0, 0);
        self.ent_raw(id, None, &mut cur).0
    }
    /// Decodes entry `id` and its tokens in one pass, advancing `cursor` (`(block, entry_in_block, byte_off)`)
    /// when called on ascending `id`s so consecutive entries of one `ENT_BLOCK` are walked once.
    pub fn ent_tokens(&self, id: u32, toks: &mut [u32; 96], cursor: &mut (usize, usize, usize)) -> (Ent<'_>, usize) {
        self.ent_raw(id, Some(toks), cursor)
    }
    #[inline]
    fn ent_raw(&self, id: u32, mut out_toks: Option<&mut [u32; 96]>, cursor: &mut (usize, usize, usize)) -> (Ent<'_>, usize) {
        let blocks: &[u64] = cast(self.s(Sec::EntBlocks));
        let data = self.s(Sec::EntData);
        let blk = id as usize / ENT_BLOCK;
        let idx = id as usize % ENT_BLOCK;
        let (mut cur_idx, mut p) = if cursor.0 == blk && cursor.1 <= idx {
            (cursor.1, cursor.2)
        } else {
            (0, blocks[blk] as usize)
        };
        while cur_idx < idx {
            let n = get(data, &mut p) as usize;
            p += n;
            cur_idx += 1;
        }
        let n = get(data, &mut p) as usize;
        let next_p = p + n;
        *cursor = (blk, idx + 1, next_p);
        let b = &data[p..next_p];
        let mut p = 0;
        let flags = b[p];
        p += 1;
        let mut e = Ent { kind: flags & 3, joined: flags & F_JOINED != 0, ..Default::default() };
        e.class = get(b, &mut p) as u32;
        e.name = get(b, &mut p) as u32;
        e.adm = (get(b, &mut p) as u32).wrapping_sub(1);
        e.postcode = (get(b, &mut p) as u32).wrapping_sub(1);
        e.x = get(b, &mut p) as i32 + self.meta.origin[0];
        e.y = get(b, &mut p) as i32 + self.meta.origin[1];
        e.imp = b[p];
        e.rank = b[p + 1];
        p += 2;
        if flags & F_OSM != 0 {
            e.osm_type = b[p];
            p += 1;
            e.osm_id = get(b, &mut p);
        }
        if flags & F_EXT != 0 {
            let w = e.x - get(b, &mut p) as i32;
            let n = e.y + get(b, &mut p) as i32;
            let ea = e.x + get(b, &mut p) as i32;
            let s = e.y - get(b, &mut p) as i32;
            e.ext = Some([w, n, ea, s]);
        }
        e.name_en = if flags & F_EN != 0 { get(b, &mut p) as u32 } else { NONE };
        if flags & F_ADDR != 0 {
            e.street = (get(b, &mut p) as u32).wrapping_sub(1);
            e.hnr = (get(b, &mut p) as u32).wrapping_sub(1);
        } else {
            e.street = NONE;
            e.hnr = NONE;
        }
        e.nw = b[p];
        e.nn = b[p + 1];
        e.nx = b[p + 2];
        e.nc = b[p + 3];
        p += 4;
        let start = p;
        let total = e.nn as usize + e.nx as usize + e.nc as usize;
        let mut ntok = 0usize;
        if let Some(out) = out_toks.as_deref_mut() {
            for k in 0..total {
                let t = get(b, &mut p) as u32;
                if k < 96 {
                    out[k] = t;
                    ntok = k + 1;
                }
            }
        } else {
            for _ in 0..total {
                get(b, &mut p);
            }
        }
        e.toks = &b[start..p];
        if flags & F_NUM != 0 {
            e.num_off = get(b, &mut p);
            e.nnum = get(b, &mut p) as u32;
        }
        (e, ntok)
    }
    pub fn adm(&self, id: u32) -> Adm<'_> {
        let off: &[u32] = cast(self.s(Sec::AdmOff));
        let b = &self.s(Sec::AdmData)[off[id as usize] as usize..off[id as usize + 1] as usize];
        let mut p = 0;
        let mut f = || (get(b, &mut p) as u32).wrapping_sub(1);
        let (city, district, county, state, cc, locality) = (f(), f(), f(), f(), f(), f());
        let n = get(b, &mut p) as usize;
        Adm { city, district, county, state, cc, locality, near: &b[p..p + n], far: &b[p + n..] }
    }
    pub fn n_classes(&self) -> usize {
        cast::<u32>(self.s(Sec::ClsOff)).len().saturating_sub(1)
    }
    pub fn class(&self, id: u32) -> Class<'_> {
        let off: &[u32] = cast(self.s(Sec::ClsOff));
        let b = &self.s(Sec::ClsData)[off[id as usize] as usize..off[id as usize + 1] as usize];
        let mut p = 0;
        let key = get(b, &mut p) as u32;
        let value = get(b, &mut p) as u32;
        Class { key, value, words: &b[p..] }
    }
    /// The house numbers of a street, in the order of their leading number.
    pub fn nums(&self, e: &Ent, mut each: impl FnMut(u32, Num) -> bool) {
        if e.nnum == 0 {
            return;
        }
        let b = &self.s(Sec::NumData)[e.num_off as usize..];
        let mut p = 0;
        let (mut n, mut x, mut y) = (0u32, e.x, e.y);
        for i in 0..e.nnum {
            let v = get(b, &mut p);
            let mut rest = "";
            if v & 1 != 0 {
                let Some(&len) = b.get(p) else { return };
                let len = len as usize;
                let Some(slice) = b.get(p + 1..p + 1 + len) else { return };
                rest = std::str::from_utf8(slice).unwrap_or("");
                p += 1 + len;
            }
            let num = if v & 2 != 0 {
                u32::MAX
            } else {
                n += (v >> 2) as u32;
                n
            };
            x += get_signed(b, &mut p) as i32;
            y += get_signed(b, &mut p) as i32;
            if !each(i, Num { n: num, rest, x, y }) {
                return;
            }
        }
    }
    pub fn num(&self, e: &Ent, i: u32) -> Option<(String, i32, i32)> {
        let mut out = None;
        self.nums(e, |k, n| {
            if k == i {
                out = Some((n.text(), n.x, n.y));
                return false;
            }
            true
        });
        out
    }
    /// The entries in the grid cell around a point (in units), most important first.
    pub fn cell(&self, cx: i32, cy: i32, mut each: impl FnMut(u32)) {
        let (cx, cy) = (cx - self.meta.origin[0].div_euclid(CELL), cy - self.meta.origin[1].div_euclid(CELL));
        if !(0..65536).contains(&cx) || !(0..65536).contains(&cy) {
            return;
        }
        let key = (cx as u32) << 16 | cy as u32;
        let keys: &[u32] = cast(self.s(Sec::GridKeys));
        let Ok(i) = keys.binary_search(&key) else { return };
        let off: &[u32] = cast(self.s(Sec::GridOff));
        let b = &self.s(Sec::GridData)[off[i] as usize..off[i + 1] as usize];
        let (mut p, mut id) = (0, 0u32);
        while p < b.len() {
            id += get(b, &mut p) as u32;
            each(id);
        }
    }
    /// The dictionary words with this phonetic code.
    pub fn phon(&self, hash: u32, mut each: impl FnMut(u32)) {
        let v: &[u64] = cast(self.s(Sec::Phon));
        let lo = v.partition_point(|x| ((x >> 32) as u32) < hash);
        for x in &v[lo..] {
            if (x >> 32) as u32 != hash {
                break;
            }
            each(*x as u32);
        }
    }
    /// The most important entries of the words that begin with `p`, when `p` is common enough to have them.
    pub fn prefix_top(&self, p: &str) -> Option<&[u32]> {
        if p.len() > PFX_KEY {
            return None;
        }
        let keys = self.s(Sec::PfxKeys);
        let mut key = [0u8; PFX_KEY];
        key[..p.len()].copy_from_slice(p.as_bytes());
        let n = keys.len() / PFX_KEY;
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if keys[mid * PFX_KEY..(mid + 1) * PFX_KEY] < key[..] {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo < n && keys[lo * PFX_KEY..(lo + 1) * PFX_KEY] == key[..] {
            let ids: &[u32] = cast(self.s(Sec::PfxIds));
            let s = &ids[lo * PFX_TOP..(lo + 1) * PFX_TOP];
            let n = s.iter().position(|&x| x == NONE).unwrap_or(PFX_TOP);
            return Some(&s[..n]);
        }
        None
    }
    /// The one-degree cells the shard has anything in: bit `y * 360 + x` for the cell west of `x - 179`
    /// degrees east and south of `y - 89` degrees north.
    pub fn cover(&self) -> &[u8] {
        self.s(Sec::Cover)
    }
    /// Simplified polylines of a street (each polyline as `(x, y)` in units of 1e-5 degrees).
    /// Returns true if the street had stored geometry.
    pub fn geom(&self, id: u32, ex: i32, ey: i32, pts: &mut Vec<(i32, i32)>, mut each: impl FnMut(&[(i32, i32)])) -> bool {
        let idx: &[u64] = cast(self.s(Sec::GeomOff));
        if idx.is_empty() {
            return false;
        }
        let pos = idx.partition_point(|&v| (v >> 32) < id as u64);
        let Some(&entry) = idx.get(pos) else { return false };
        if (entry >> 32) as u32 != id {
            return false;
        }
        let data = self.s(Sec::GeomData);
        let mut p = (entry as u32) as usize;
        if p >= data.len() {
            return false;
        }
        let n_lines = get(data, &mut p) as usize;
        for _ in 0..n_lines.min(64) {
            let n_pts = get(data, &mut p) as usize;
            pts.clear();
            let (mut x, mut y) = (ex, ey);
            for _ in 0..n_pts.min(256) {
                if p >= data.len() {
                    break;
                }
                x += get_signed(data, &mut p) as i32;
                y += get_signed(data, &mut p) as i32;
                pts.push((x, y));
            }
            if pts.len() >= 2 {
                each(pts);
            }
        }
        true
    }
    /// Translated display name string id for `lang` (`de`, `fr`, `it`), if stored.
    pub fn lang_name(&self, id: u32, lang: &str) -> Option<u32> {
        let code: u64 = match lang {
            "de" => 1,
            "fr" => 2,
            "it" => 3,
            _ => return None,
        };
        let v: &[u64] = cast(self.s(Sec::LangNames));
        let key = (id as u64) << 32 | (code << 28);
        let pos = v.partition_point(|&x| x < key);
        let &entry = v.get(pos)?;
        if (entry >> 28) == (id as u64) << 4 | code {
            Some((entry & 0x0FFF_FFFF) as u32)
        } else {
            None
        }
    }
    /// Translated administrative field string id for `adm` tuple, `field` (`0=city, 1=district, 2=county,
    /// 3=state, 4=locality`) and `lang` (`en`, `de`, `fr`, `it`), if stored.
    pub fn adm_lang(&self, adm: u32, field: u8, lang: &str) -> Option<u32> {
        let code: u64 = match lang {
            "en" => 0,
            "de" => 1,
            "fr" => 2,
            "it" => 3,
            _ => return None,
        };
        let v: &[u64] = cast(self.s(Sec::AdmLangNames));
        if v.is_empty() {
            return None;
        }
        let tag = ((adm as u64) << 8) | ((field as u64) << 4) | code;
        let key = tag << 28;
        let pos = v.partition_point(|&x| x < key);
        let &entry = v.get(pos)?;
        if (entry >> 28) == tag {
            Some((entry & 0x0FFF_FFFF) as u32)
        } else {
            None
        }
    }
    /// Fast membership filter for `World::guess()` so shards that do not know a query word never fault in their
    /// dictionary pages. False positives are possible (~1 %); false negatives never occur.
    #[inline]
    pub fn may_have_word(&self, w: &str) -> bool {
        self.bloom_has(0, w.as_bytes())
    }
    /// Fast membership filter for a prefix word in `World::guess()`: checks the 3-character prefix when `w` has
    /// at least 3 characters.
    #[inline]
    pub fn may_have_prefix(&self, w: &str) -> bool {
        match prefix3(w) {
            Some(p3) => self.bloom_has(1, p3.as_bytes()),
            None => true,
        }
    }
    #[inline]
    fn bloom_has(&self, tag: u8, bytes: &[u8]) -> bool {
        let b = self.s(Sec::WordBloom);
        if b.is_empty() {
            return true;
        }
        let bits = (b.len() as u64) * 8;
        let (h1, h2) = bloom_hashes(tag, bytes);
        let b1 = ((h1 as u128 * bits as u128) >> 64) as usize;
        let b2 = ((h2 as u128 * bits as u128) >> 64) as usize;
        (b[b1 >> 3] & (1 << (b1 & 7))) != 0 && (b[b2 >> 3] & (1 << (b2 & 7))) != 0
    }
    /// Whether the shard has anything in the one-degree cell around a point.
    pub fn covers(&self, lon: f64, lat: f64) -> bool {
        let c = self.s(Sec::Cover);
        let (x, y) = ((lon + 180.0).floor() as i32, (lat + 90.0).floor() as i32);
        if !(0..360).contains(&x) || !(0..180).contains(&y) || c.len() < 360 * 180 / 8 {
            return false;
        }
        let bit = (y * 360 + x) as usize;
        c[bit / 8] & (1 << (bit % 8)) != 0
    }
}

pub struct Postings<'a> {
    b: &'a [u8],
    pos: usize,
    pub left: u32,
    last: u32,
}
impl Iterator for Postings<'_> {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        self.last += get(self.b, &mut self.pos) as u32;
        Some(self.last)
    }
}
