//! All loaded shards together: which of them a query goes to, and its answers merged.
//!
//! A server loads the shards of the countries it wants and, when present, the world shard (every country,
//! state, city and town and the best known objects of the planet). A query goes to the world shard, to the
//! shards around the centre of the map, and to the countries of the places its words name ("Marienplatz
//! München" asked from Vienna goes to Germany). With a map position the shards are asked in steps, nearest
//! first, and the search ends as soon as one has an answer with every word (`search_view`).
use crate::format::{Shard, ATYPE, CELL, NONE, UNIT};
use crate::memo::Memo;
use crate::search::{self, Hit, Query};
use crate::stage::{self, Stage};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

/// Shards asked first besides the one under the centre: those within half the view.
const STAGE1_NEAR: usize = 2;
/// Shards asked at most when the first have no full answer.
const STAGE2_NEAR: usize = 6;
/// A view reaches at least this far: a town at a border looks across it.
const MIN_REACH_KM: f64 = 25.0;
/// From this zoom on (a town or closer), answers farther than `FAR_FACTOR` times the view's reach lose
/// `FAR_PENALTY` of their score.
const FAR_ZOOM: f64 = 10.0;
const FAR_FACTOR: f64 = 2.0;
const FAR_PENALTY: f32 = 1.5;

/// How far a map's view reaches from its centre: half the diagonal of a 1280 x 800 window at this zoom (a
/// position without a zoom is read as zoom 10, about 75 km in central Europe).
pub fn view_km(lat: f64, zoom: Option<f64>) -> f64 {
    let z = zoom.unwrap_or(10.0);
    754.7 * 156.543 * lat.to_radians().cos().max(0.05) / 2f64.powf(z)
}

/// With a view zoomed in to a town or closer, answers farther than `FAR_FACTOR` times its reach lose
/// `FAR_PENALTY` of their score.
fn push_back_far(p: &Query, lon: f64, lat: f64, hits: &mut [Hit]) {
    if p.zoom.unwrap_or(10.0) < FAR_ZOOM {
        return;
    }
    let reach = view_km(lat, p.zoom).max(MIN_REACH_KM);
    for h in hits.iter_mut() {
        if search::metres(lon, lat, h.x as f64 / UNIT, h.y as f64 / UNIT) / 1000.0 > reach * FAR_FACTOR {
            h.score -= FAR_PENALTY;
        }
    }
}

/// Whether the best answer so far is near enough to end the search: within one and a half times the view's reach.
fn strong(hits: &[Hit], lon: f64, lat: f64, reach: f64) -> bool {
    let Some(best) = hits.iter().max_by(|a, b| a.score.total_cmp(&b.score)) else { return false };
    search::metres(lon, lat, best.x as f64 / UNIT, best.y as f64 / UNIT) / 1000.0 <= reach * 1.5
}

pub struct World {
    pub shards: Vec<Arc<Shard>>,
    /// how often each shard was asked (for the order of warming)
    pub asked: Vec<AtomicU64>,
    world: Option<usize>,
    pub source: String,
    pub loaded_at: std::time::SystemTime,
    /// for each one-degree cell (`y * 360 + x`), the country shards with anything in it: `cell_shards[cells[c]..cells[c + 1]]`
    cells: Vec<u32>,
    cell_shards: Vec<u16>,
    /// what typed words mean in each shard, remembered (the same answers, less work)
    pub memo: Memo,
    /// whole answers, remembered (off unless the server sets a budget)
    pub answers: crate::memo::Answers,
}

/// The expansion memo's budget unless set otherwise.
pub const MEMO_MB: usize = 32;

impl World {
    /// Opens one shard file, or every `*.idx` in a directory.
    pub fn open(path: &Path) -> Result<World, String> {
        World::open_keeping(path, None)
    }

    /// Opens the data again, keeping every shard of `old` whose file is the same (path, inode, size and time): it
    /// is neither mapped nor read again.
    pub fn open_keeping(path: &Path, old: Option<&World>) -> Result<World, String> {
        let real = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut files = Vec::new();
        if real.is_dir() {
            for f in std::fs::read_dir(&real).map_err(|e| e.to_string())? {
                let f = f.map_err(|e| e.to_string())?.path();
                if f.extension().is_some_and(|e| e == "idx") {
                    files.push(f);
                }
            }
            files.sort();
        } else {
            files.push(real.clone());
        }
        let mut shards: Vec<Arc<Shard>> = Vec::new();
        for f in &files {
            let same = old.and_then(|o| {
                use std::os::unix::fs::MetadataExt;
                let m = std::fs::metadata(f).ok()?;
                o.shards.iter().find(|s| s.ident == (f.clone(), m.ino(), m.len(), m.mtime(), m.mtime_nsec())).cloned()
            });
            shards.push(match same {
                Some(s) => s,
                None => Arc::new(Shard::open(f)?),
            });
        }
        if shards.is_empty() {
            return Err(format!("{}: no shards", real.display()));
        }
        let world = shards.iter().position(|s| s.meta.cc == "world");
        let mut lists: Vec<Vec<u16>> = vec![Vec::new(); 360 * 180];
        for (i, s) in shards.iter().enumerate() {
            if Some(i) == world {
                continue;
            }
            for (b, &byte) in s.cover().iter().enumerate().take(360 * 180 / 8) {
                for k in 0..8 {
                    if byte & (1 << k) != 0 {
                        lists[b * 8 + k].push(i as u16);
                    }
                }
            }
        }
        let mut cells = Vec::with_capacity(lists.len() + 1);
        let mut cell_shards = Vec::new();
        cells.push(0);
        for l in lists {
            cell_shards.extend(l);
            cells.push(cell_shards.len() as u32);
        }
        Ok(World {
            asked: shards.iter().map(|_| AtomicU64::new(0)).collect(),
            shards,
            world,
            source: real.display().to_string(),
            loaded_at: std::time::SystemTime::now(),
            cells,
            cell_shards,
            memo: Memo::new(MEMO_MB << 20),
            answers: crate::memo::Answers::new(0),
        })
    }
    /// The order to warm the shards in: the world shard, the countries named (`first`), then the most asked, then
    /// the largest.
    pub fn warm_order(&self, first: &[String]) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.shards.len()).collect();
        let rank = |i: usize| {
            let s = &self.shards[i];
            let named = first.iter().position(|c| *c == s.meta.cc).unwrap_or(usize::MAX);
            (Some(i) != self.world, named, u64::MAX - self.asked[i].load(Relaxed), u64::MAX - s.file_len() as u64)
        };
        order.sort_by_key(|&i| rank(i));
        order
    }
    pub fn entries(&self) -> u64 {
        self.shards.iter().map(|s| s.meta.entries).sum()
    }
    pub fn house_numbers(&self) -> u64 {
        self.shards.iter().map(|s| s.meta.house_numbers).sum()
    }
    pub fn bytes(&self) -> u64 {
        self.shards.iter().map(|s| s.file_len() as u64).sum()
    }

    /// The country shards with anything within `km` of a point, nearest first, with how far their nearest
    /// one-degree cell is.
    fn shards_near(&self, lon: f64, lat: f64, km: f64) -> Vec<(f64, usize)> {
        let mut out: Vec<(f64, usize)> = Vec::new();
        let (cx, cy) = ((lon + 180.0).floor() as i32, (lat + 90.0).floor() as i32);
        let km_lat = 110.54;
        let rings_y = (km / km_lat).ceil() as i32 + 1;
        let rings_x = ((km / (111.32 * lat.to_radians().cos().max(0.05))).ceil() as i32 + 1).min(180);
        for y in (cy - rings_y).max(0)..=(cy + rings_y).min(179) {
            for dx in -rings_x..=rings_x {
                let x = (cx + dx).rem_euclid(360);
                let c = (y * 360 + x) as usize;
                let list = &self.cell_shards[self.cells[c] as usize..self.cells[c + 1] as usize];
                if list.is_empty() {
                    continue;
                }
                // the nearest point of the cell
                let (w, s) = ((cx + dx) as f64 - 180.0, y as f64 - 90.0);
                let (px, py) = (lon.clamp(w, w + 1.0), lat.clamp(s, s + 1.0));
                let d = search::metres(lon, lat, px, py) / 1000.0;
                if d > km {
                    continue;
                }
                for &i in list {
                    match out.iter_mut().find(|o| o.1 == i as usize) {
                        Some(o) => o.0 = o.0.min(d),
                        None => out.push((d, i as usize)),
                    }
                }
            }
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out
    }

    /// Country shards whose one-degree cells overlap `b` (`[west, south, east, north]`), largest first.
    fn shards_in_bbox(&self, b: [f64; 4]) -> Vec<usize> {
        let [w, s, e, n] = b;
        if !w.is_finite() || !s.is_finite() || !e.is_finite() || !n.is_finite() || w > e || s > n {
            return Vec::new();
        }
        let y0 = ((s + 90.0).floor() as i32).clamp(0, 179);
        let y1 = ((n + 90.0).floor() as i32).clamp(0, 179);
        let x0 = ((w + 180.0).floor() as i32).clamp(0, 359);
        let x1 = ((e + 180.0).floor() as i32).clamp(0, 359);
        let mut seen = vec![false; self.shards.len()];
        let mut out: Vec<(u64, usize)> = Vec::new();
        for y in y0..=y1 {
            for x in x0..=x1 {
                let c = (y * 360 + x) as usize;
                for &i in &self.cell_shards[self.cells[c] as usize..self.cells[c + 1] as usize] {
                    let i = i as usize;
                    if Some(i) != self.world && !seen[i] {
                        seen[i] = true;
                        out.push((self.shards[i].meta.entries, i));
                    }
                }
            }
        }
        out.sort_unstable_by(|a, b| b.cmp(a));
        out.into_iter().map(|(_, i)| i).collect()
    }

    /// Bounded set of country shards for typo-tolerant fallback when exact word routing yields nothing:
    /// either the shards overlapping `p.bbox` (when at most 16 overlap, capped at 8), or all country shards
    /// in a regional deployment (at most 16 country shards). Returns empty on large planet deployments
    /// without a regional `bbox` so routing never fans out across hundreds of shards.
    fn fallback_shards(&self, p: &Query) -> Vec<usize> {
        const REGIONAL_CAP: usize = 16;
        if let Some(b) = p.bbox {
            let in_bbox = self.shards_in_bbox(b);
            if !in_bbox.is_empty() && in_bbox.len() <= REGIONAL_CAP {
                return in_bbox.into_iter().take(8).collect();
            }
            return Vec::new();
        }
        let mut country: Vec<(u64, usize)> = self
            .shards
            .iter()
            .enumerate()
            .filter(|&(i, _)| Some(i) != self.world)
            .map(|(i, s)| (s.meta.entries, i))
            .collect();
        if country.len() <= REGIONAL_CAP {
            country.sort_unstable_by(|a, b| b.cmp(a));
            return country.into_iter().map(|(_, i)| i).collect();
        }
        Vec::new()
    }

    /// The shards a query without a map position goes to, and how many of them were chosen for knowing every
    /// word as typed.
    fn route(&self, p: &Query) -> (Vec<usize>, usize) {
        if self.shards.len() == 1 {
            return (vec![0], 0);
        }
        let mut picked: Vec<usize> = Vec::new();
        let mut guessed = 0;
        let pick = |i: usize, picked: &mut Vec<usize>| {
            if !picked.contains(&i) && Some(i) != self.world {
                picked.push(i)
            }
        };
        // the countries of the places the query names
        for i in self.named(p) {
            pick(i, &mut picked);
        }
        // no centre and no place named: the largest shards that know every word as typed
        if picked.is_empty() {
            self.guess(p).into_iter().for_each(|i| pick(i, &mut picked));
            guessed = picked.len();
        }
        // regional deployments without a world shard (or regional bbox searches): when exact word routing finds
        // no shard, fall back to typo-tolerant search across the bounded candidate shards
        if picked.is_empty() && self.world.is_none() && p.typos {
            picked = self.fallback_shards(p);
        }
        if let Some(w) = self.world {
            picked.insert(0, w);
        }
        (picked, guessed)
    }

    pub fn search(&self, p: &Query) -> Vec<Hit> {
        self.search_traced(p).0
    }

    /// The countries of the places a query's words name, by the world shard: at most five, ranked by how many
    /// query words match a place there and its importance.
    fn named(&self, p: &Query) -> Vec<usize> {
        let mut out = Vec::new();
        let Some(w) = self.world else { return out };
        let g = &self.shards[w];
        let dict = g.dict();
        let mut by_cc: Vec<(u32, u32, u32)> = Vec::new(); // (cc_str_id, word_mask, best_rank)
        for (wi, word) in search::words_of(&p.q, 0).iter().enumerate().take(32) {
            if let Some(t) = dict.find(word) {
                for e in g.postings(t).take(24) {
                    let ent = g.ent(e);
                    if ent.kind == 0 && ent.adm != NONE {
                        let cc = g.adm(ent.adm).cc;
                        if let Some(slot) = by_cc.iter_mut().find(|x| x.0 == cc) {
                            slot.1 |= 1 << wi;
                            slot.2 = slot.2.min(e);
                        } else {
                            by_cc.push((cc, 1 << wi, e));
                        }
                    }
                }
            }
        }
        by_cc.sort_unstable_by(|a, b| b.1.count_ones().cmp(&a.1.count_ones()).then(a.2.cmp(&b.2)));
        for (cc, _, _) in by_cc {
            let Some(cc) = g.str(cc) else { continue };
            if let Some(i) = self.shards.iter().position(|s| s.meta.cc == cc) {
                if !out.contains(&i) && Some(i) != self.world {
                    out.push(i);
                    if out.len() >= 5 {
                        break;
                    }
                }
            }
        }
        out
    }

    /// The answers, and the shards that were asked for them.
    pub fn search_traced(&self, p: &Query) -> (Vec<Hit>, Vec<usize>) {
        if let (Some(lon), Some(lat), true) = (p.lon, p.lat, self.shards.len() > 1) {
            return self.search_view(p, lon, lat);
        }
        let (shards, guessed) = self.route(p);
        let (hits, mut asked) = self.ask(p, &shards, guessed);
        if hits.is_empty() && p.typos && self.shards.len() > 1 {
            let fallback = self.fallback_shards(p);
            let retry: Vec<usize> = fallback
                .into_iter()
                .filter(|&i| !asked.contains(&i) || (guessed > 0 && Some(i) != self.world))
                .collect();
            if !retry.is_empty() {
                let (more, more_asked) = self.ask(p, &retry, 0);
                for i in more_asked {
                    if !asked.contains(&i) {
                        asked.push(i);
                    }
                }
                return (more, asked);
            }
        }
        (hits, asked)
    }

    /// A search with the map's view: the shards nearest its centre first, more only when they have no answer
    /// with every word.
    ///
    /// 1. The world shard, the country under the centre of the map (and the next one when the view reaches
    ///    well into it), and the countries of the towns the world shard finds outside the view, unless the town
    ///    is all that was asked for.
    /// 2. When none of them has an answer with every word near enough: the other countries the view reaches.
    /// 3. When still none has every word: the countries of places named by the words, then the largest shards
    ///    that know every word as typed.
    ///
    /// Answers far outside a view zoomed in to a town or closer come after those inside it, unless they are
    /// much better: a village of the same name abroad does not push back the street one is looking at.
    fn search_view(&self, p: &Query, lon: f64, lat: f64) -> (Vec<Hit>, Vec<usize>) {
        let reach = view_km(lat, p.zoom).max(MIN_REACH_KM);
        let near = self.shards_near(lon, lat, reach);
        let mut asked: Vec<usize> = Vec::new();
        let mut hits: Vec<Hit> = Vec::new();
        let mut full = false;
        let ask = |i: usize, q: &Query, asked: &mut Vec<usize>, hits: &mut Vec<Hit>, full: &mut bool| {
            if asked.contains(&i) {
                return;
            }
            asked.push(i);
            self.asked[i].fetch_add(1, Relaxed);
            let (h, f) = search::search_memo(&self.shards[i], i as u16, q, Some(&self.memo));
            *full |= f && !h.is_empty();
            hits.extend(h);
        };
        let far = |h: &Hit| search::metres(lon, lat, h.x as f64 / UNIT, h.y as f64 / UNIT) / 1000.0 > reach;
        let digits = p.q.chars().any(|c| c.is_ascii_digit() || matches!(c, '０'..='９'));
        // the country under the centre first (and the next when the view reaches well into it): when one has an
        // answer near the view with every word as typed, the countries of towns the words name elsewhere are not
        // asked, and the world shard is asked without typos
        let mut typed = false;
        for (k, &(d, i)) in near.iter().enumerate() {
            if k == 0 || (k < STAGE1_NEAR && d <= reach * 0.5) {
                if asked.contains(&i) {
                    continue;
                }
                asked.push(i);
                self.asked[i].fetch_add(1, Relaxed);
                let (h, f, t) = search::search_typed(&self.shards[i], i as u16, p, Some(&self.memo));
                full |= f && !h.is_empty();
                typed |= t && !h.is_empty() && strong(&h, lon, lat, reach);
                hits.extend(h);
            }
        }
        // the world shard: towns and countries, and through them the countries the words name.
        // Skip when a near shard already answered a query containing digits (house number / postcode) as typed:
        // world.idx holds neither streets nor house numbers.
        let mut towns: Vec<usize> = Vec::new();
        if let Some(w) = self.world.filter(|_| !(typed && digits)) {
            let plain = Query { typos: false, ..p.clone() };
            let (h, f) = search::search_memo(&self.shards[w], w as u16, if typed { &plain } else { p }, Some(&self.memo));
            asked.insert(0, w);
            self.asked[w].fetch_add(1, Relaxed);
            if (!f || digits) && !typed {
                let g = &self.shards[w];
                for x in h.iter().take(5).filter(|x| far(x)) {
                    let e = g.ent(x.ent);
                    if e.kind != 0 || e.adm == NONE {
                        continue;
                    }
                    let Some(cc) = g.str(g.adm(e.adm).cc) else { continue };
                    if let Some(i) = self.shards.iter().position(|s| s.meta.cc == cc) {
                        if !towns.contains(&i) && towns.len() < 3 {
                            towns.push(i);
                        }
                    }
                }
            }
            full |= f && !h.is_empty() && !digits;
            hits.extend(h);
        }
        // ("Dorfstraße, Ludesch": the world shard has no answer with both words, its words still name a town)
        let from_named = towns.is_empty() && !typed && search::words_of(&p.q, 0).len() >= 2;
        if from_named {
            towns = self.named(p);
        }
        for (k, i) in towns.into_iter().enumerate() {
            if from_named && k >= 3 && full {
                break;
            }
            ask(i, p, &mut asked, &mut hits, &mut full);
        }
        if !full || !strong(&hits, lon, lat, reach) {
            for &(_, i) in near.iter().take(STAGE2_NEAR) {
                ask(i, p, &mut asked, &mut hits, &mut full);
            }
        }
        if !full && !from_named {
            for i in self.named(p) {
                ask(i, p, &mut asked, &mut hits, &mut full);
            }
        }
        if !full {
            let plain = Query { typos: false, ..p.clone() };
            for i in self.guess(p) {
                ask(i, &plain, &mut asked, &mut hits, &mut full);
            }
        }
        push_back_far(p, lon, lat, &mut hits);
        (self.merge(p, hits), asked)
    }

    /// The largest shards that know every word as typed (the last a beginning), at most six.
    /// Pre-filters through each shard's compact `WordBloom` so irrelevant shards never fault in their dictionaries.
    fn guess(&self, p: &Query) -> Vec<usize> {
        let bbox_shards = p.bbox.map(|b| self.shards_in_bbox(b));
        let mut known: Vec<(u64, usize)> = Vec::new();
        for (i, s) in self.shards.iter().enumerate() {
            if Some(i) == self.world {
                continue;
            }
            if let Some(ref allowed) = bbox_shards {
                if !allowed.contains(&i) {
                    continue;
                }
            }
            let words = search::words_of(&p.q, s.meta.langs);
            let n = words.len();
            let may_have = words.iter().enumerate().all(|(k, w)| {
                w.as_bytes()[0].is_ascii_digit()
                    || if k + 1 == n {
                        s.may_have_prefix(w)
                    } else {
                        s.may_have_word(w)
                    }
                    || (n >= 2
                        && crate::text::split_suffix(w, s.meta.langs).is_some_and(|(st, sf)| {
                            s.may_have_word(st) && if k + 1 == n { s.may_have_prefix(sf) } else { s.may_have_word(sf) }
                        }))
                    || crate::text::directional_alt(w, s.meta.langs).is_some_and(|alt| s.may_have_word(alt))
            });
            if !may_have {
                continue;
            }
            let dict = s.dict();
            let all = words.iter().enumerate().all(|(k, w)| {
                w.as_bytes()[0].is_ascii_digit()
                    || if k + 1 == n {
                        let (a, b) = dict.prefix_range(w);
                        b > a
                    } else {
                        dict.find(w).is_some()
                    }
                    || (n >= 2
                        && crate::text::split_suffix(w, s.meta.langs).is_some_and(|(st, sf)| {
                            dict.find(st).is_some()
                                && if k + 1 == n {
                                    let (a, b) = dict.prefix_range(sf);
                                    b > a
                                } else {
                                    dict.find(sf).is_some()
                                }
                        }))
                    || crate::text::directional_alt(w, s.meta.langs).is_some_and(|alt| dict.find(alt).is_some())
            });
            if all {
                known.push((s.meta.entries, i));
            }
        }
        known.sort_unstable_by(|a, b| b.cmp(a));
        known.iter().take(6).map(|&(_, i)| i).collect()
    }

    fn ask(&self, p: &Query, shards: &[usize], guessed: usize) -> (Vec<Hit>, Vec<usize>) {
        let mut hits: Vec<Hit> = Vec::new();
        // (shards chosen for knowing the words as typed are asked for the words as typed)
        let plain = Query { typos: false, ..p.clone() };
        for &i in shards {
            let exact = guessed > 0 && Some(i) != self.world;
            self.asked[i].fetch_add(1, Relaxed);
            hits.extend(search::search_memo(&self.shards[i], i as u16, if exact { &plain } else { p }, Some(&self.memo)).0);
        }
        // (a server with one shard and a map's view: far answers after near ones, as with many shards)
        if let (Some(lon), Some(lat)) = (p.lon, p.lat) {
            push_back_far(p, lon, lat, &mut hits);
        }
        (self.merge(p, hits), shards.to_vec())
    }

    /// The answers of several shards in one list, best first, each place once.
    fn merge(&self, p: &Query, mut hits: Vec<Hit>) -> Vec<Hit> {
        let t = std::time::Instant::now();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        // an entry of the world shard is also in its country's shard: once
        let mut out: Vec<Hit> = Vec::with_capacity(p.limit);
        // (OpenStreetMap type and id, shard, name's string number, point): names are compared by number within a
        // shard (each string is there once) and as text only between shards, and only when the points are near
        let mut seen: Vec<(u8, u64, u16, u32, i32, i32, u32)> = Vec::new();
        // (shard, street's name, number, point): the same address from two sources, or from two pieces of one
        // street, once
        let mut seen_num: Vec<(u16, u32, String, i32, i32)> = Vec::new();
        let (mut a, mut b) = (String::new(), String::new());
        for h in hits {
            let s = &self.shards[h.shard as usize];
            let e = s.ent(h.ent);
            if h.num != NONE {
                let n = s.num(&e, h.num).map(|n| n.0).unwrap_or_default();
                let near = |k: &(u16, u32, String, i32, i32)| search::metres(k.3 as f64 / UNIT, k.4 as f64 / UNIT, h.x as f64 / UNIT, h.y as f64 / UNIT) < 150.0;
                if seen_num.iter().any(|k| k.0 == h.shard && k.1 == e.name && k.2 == n && near(k)) {
                    continue;
                }
                seen_num.push((h.shard, e.name, n, h.x, h.y));
            }
            // (a street's town)
            let town = if e.kind == 1 && e.adm != NONE { s.adm(e.adm).city } else { NONE };
            let same = |k: &(u8, u64, u16, u32, i32, i32, u32), a: &mut String, b: &mut String| {
                if e.osm_id != 0 && k.0 == e.osm_type && k.1 == e.osm_id && h.num == NONE {
                    return true;
                }
                if h.num != NONE {
                    return false;
                }
                // one street, one answer: the pieces of a street with the same name in the same town, however far
                // apart (the best piece first)
                if e.kind == 1 && k.2 == h.shard && k.3 == e.name && k.6 != NONE && k.6 == town {
                    return true;
                }
                if search::metres(k.4 as f64 / UNIT, k.5 as f64 / UNIT, h.x as f64 / UNIT, h.y as f64 / UNIT) >= 400.0 {
                    return false;
                }
                if k.2 == h.shard {
                    return k.3 == e.name;
                }
                self.shards[k.2 as usize].strs().get(k.3, a) == s.strs().get(e.name, b)
            };
            if seen.iter().any(|k| same(k, &mut a, &mut b)) {
                continue;
            }
            if h.num == NONE {
                seen.push((e.osm_type, e.osm_id, h.shard, e.name, h.x, h.y, town));
            }
            out.push(h);
            if out.len() >= p.limit {
                break;
            }
        }
        stage::add(Stage::Merge, t);
        out
    }

    /// What is at a point: the nearest house numbers, streets, places and objects, nearest first.
    /// Uses stored simplified street polylines when present so long streets match anywhere along their length.
    pub fn reverse(&self, lon: f64, lat: f64, limit: usize, radius_km: f64) -> Vec<Hit> {
        self.reverse_filtered(lon, lat, limit, radius_km, None)
    }

    /// Reverse lookup with an optional Photon `Filter` applied inside the spatial search, so excluded layers
    /// (such as house numbers when `layer=street` is requested) never crowd out matching hits or waste work.
    pub fn reverse_filtered(&self, lon: f64, lat: f64, limit: usize, radius_km: f64, filter: Option<&Filter>) -> Vec<Hit> {
        // A street polyline runs along the full road corridor, so a tap near a house or POI beside the road often
        // lands slightly closer to the street centreline than to the building point. A small rank offset keeps
        // houses and objects right at the point ahead of their road while empty road taps still find the street.
        const STREET_BIAS_M: f64 = 20.0;
        const MAX_REVERSE_VISITED: usize = 25_000;
        let f = filter.filter(|f| !f.is_empty());
        let allow_houses = f.is_none_or(Filter::allows_house_number);
        let has_tag_filter = f.is_some_and(|f| !f.include.is_empty() || !f.exclude.is_empty());
        // Precompute per-layer acceptance once so inner grid cells never compare layer strings.
        let (allow_street_layer, allow_poi_layer, allow_place_atype) = match f.filter(|f| !f.layers.is_empty()) {
            None => (true, true, [true; 9]),
            Some(f) => {
                let mut at = [false; 9];
                for (idx, name) in ATYPE.iter().enumerate() {
                    at[idx] = f.layers.iter().any(|l| l == name);
                }
                (f.layers.iter().any(|l| l == "street"), f.layers.iter().any(|l| l == "house"), at)
            }
        };
        let max_d = radius_km * 1000.0;
        let mut found: Vec<(f64, f64, Hit)> = Vec::new();
        let mut seen_ent: std::collections::HashSet<(u16, u32)> = std::collections::HashSet::new();
        let mut pts: Vec<(i32, i32)> = Vec::new();
        let (mut kbuf, mut vbuf) = (String::new(), String::new());
        let cos_lat = lat.to_radians().cos().max(0.05);
        let seg_dist = |ax: f64, ay: f64, bx: f64, by: f64| -> (f64, i32, i32) {
            let kx = 111_320.0 * cos_lat;
            let ky = 110_540.0;
            let (dx, dy) = ((bx - ax) * kx, (by - ay) * ky);
            let len_sq = dx * dx + dy * dy;
            let t = if len_sq == 0.0 { 0.0 } else { (((lon - ax) * kx * dx + (lat - ay) * ky * dy) / len_sq).clamp(0.0, 1.0) };
            let (cx, cy) = (ax + t * (bx - ax), ay + t * (by - ay));
            let d = ((lon - cx) * kx).hypot((lat - cy) * ky);
            (d, (cx * UNIT).round() as i32, (cy * UNIT).round() as i32)
        };
        let (cx, cy) = (((lon * UNIT) as i32).div_euclid(CELL), ((lat * UNIT) as i32).div_euclid(CELL));
        let rings_x = ((radius_km / (1.113 * cos_lat)).ceil() as i32).clamp(0, 12);
        let rings_y = ((radius_km / 1.105).ceil() as i32).clamp(0, 6);
        let rings = rings_x.max(rings_y);
        'shards: for (i, s) in self.shards.iter().enumerate() {
            if Some(i) == self.world || !(-1..=1).any(|dx| (-1..=1).any(|dy| s.covers(lon + dx as f64 * 0.1, lat + dy as f64 * 0.1))) {
                continue;
            }
            if let Some(want_cc) = f.and_then(|f| f.country.as_deref()) {
                if !s.meta.cc.is_empty() && !want_cc.eq_ignore_ascii_case(&s.meta.cc) {
                    continue;
                }
            }
            // Lazy per-class cache (0=unknown, 1=rejected, 2=accepted) so osm_tag filters decompress each
            // distinct class at most once per shard instead of once per visited entry.
            let mut class_ok: Vec<u8> = if has_tag_filter { vec![0u8; s.n_classes()] } else { Vec::new() };
            let strs = s.strs();
            for r in 0..=rings {
                for dx in -r..=r {
                    if dx.abs() > rings_x {
                        continue;
                    }
                    for dy in -r..=r {
                        if dy.abs() > rings_y || (dx.abs() != r && dy.abs() != r) {
                            continue;
                        }
                        if seen_ent.len() >= MAX_REVERSE_VISITED {
                            break 'shards;
                        }
                        s.cell(cx + dx, cy + dy, |id| {
                            if seen_ent.len() >= MAX_REVERSE_VISITED {
                                return;
                            }
                            if !seen_ent.insert((i as u16, id)) {
                                return;
                            }
                            let e = s.ent(id);
                            let mut entry_ok = match e.kind {
                                1 => allow_street_layer,
                                0 => allow_place_atype[(e.rank & 15).min(8) as usize],
                                _ => allow_poi_layer,
                            };
                            let mut cc_ok: Option<bool> = None;
                            if let Some(want_cc) = f.and_then(|f| f.country.as_deref()) {
                                if entry_ok || (allow_houses && e.nnum > 0) {
                                    let cc = if e.adm != NONE { s.str(s.adm(e.adm).cc).unwrap_or_default() } else { s.meta.cc.clone() };
                                    let ok = want_cc.eq_ignore_ascii_case(&cc);
                                    cc_ok = Some(ok);
                                    if !ok {
                                        entry_ok = false;
                                    }
                                }
                            }
                            if entry_ok && has_tag_filter {
                                let cid = e.class as usize;
                                let mut cached = class_ok.get(cid).copied().unwrap_or(0);
                                if cached == 0 {
                                    let flt = f.unwrap();
                                    let class = s.class(e.class);
                                    let k = strs.get(class.key, &mut kbuf);
                                    let v = strs.get(class.value, &mut vbuf);
                                    let is = |p: &(Option<String>, Option<String>)| {
                                        p.0.as_deref().is_none_or(|x| x == k) && p.1.as_deref().is_none_or(|x| x == v)
                                    };
                                    let ok = (flt.include.is_empty() || flt.include.iter().any(is)) && !flt.exclude.iter().any(is);
                                    cached = if ok { 2 } else { 1 };
                                    if let Some(slot) = class_ok.get_mut(cid) {
                                        *slot = cached;
                                    }
                                }
                                entry_ok = cached == 2;
                            }
                            let want_nums = allow_houses && e.nnum > 0 && cc_ok.unwrap_or(true);
                            if !entry_ok && !want_nums {
                                return;
                            }
                            let (mut m, mut hx, mut hy) = (search::metres(lon, lat, e.lon(), e.lat()), e.x, e.y);
                            if e.kind == 1 {
                                s.geom(id, e.x, e.y, &mut pts, |line| {
                                    for seg in line.windows(2) {
                                        let (d, sx, sy) = seg_dist(
                                            seg[0].0 as f64 / UNIT,
                                            seg[0].1 as f64 / UNIT,
                                            seg[1].0 as f64 / UNIT,
                                            seg[1].1 as f64 / UNIT,
                                        );
                                        if d < m {
                                            (m, hx, hy) = (d, sx, sy);
                                        }
                                    }
                                });
                            }
                            if entry_ok && m <= max_d {
                                let rank = if e.kind == 1 { m + STREET_BIAS_M } else { m };
                                found.push((rank, m, Hit { shard: i as u16, ent: id, num: NONE, score: 0.0, x: hx, y: hy }));
                            }
                            // a street's houses lie around its line or point; keep up to `limit` (capped at 5)
                            // nearest houses on the street so top-N reverse answers do not drop adjacent houses
                            if want_nums && m < 3000.0 {
                                let keep = limit.clamp(1, 5);
                                let mut top = [(f64::INFINITY, 0u32, 0i32, 0i32); 5];
                                let mut ntop = 0usize;
                                s.nums(&e, |k, n| {
                                    let d = search::metres(lon, lat, n.x as f64 / UNIT, n.y as f64 / UNIT);
                                    if d <= max_d && (ntop < keep || d < top[ntop - 1].0) {
                                        let mut pos = ntop.min(keep - 1);
                                        if ntop < keep {
                                            ntop += 1;
                                        }
                                        while pos > 0 && d < top[pos - 1].0 {
                                            top[pos] = top[pos - 1];
                                            pos -= 1;
                                        }
                                        top[pos] = (d, k, n.x, n.y);
                                    }
                                    true
                                });
                                for &(d, k, x, y) in &top[..ntop] {
                                    found.push((d, d, Hit { shard: i as u16, ent: id, num: k, score: 0.0, x, y }));
                                }
                            }
                        });
                    }
                }
                // nothing in a farther ring can be nearer than what a full ring around the point has given
                let reach = (r as f64) * 700.0 * cos_lat;
                if found.iter().filter(|f| f.0 <= reach).count() >= limit {
                    break;
                }
            }
        }
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        found
            .into_iter()
            .take(limit)
            .map(|(_, m, mut h)| {
                h.score = m as f32;
                h
            })
            .collect()
    }

    /// Photon's answer: a GeoJSON FeatureCollection with Photon's properties. Written straight into one string,
    /// with the keys in the order the JSON tree of `photon_json_tree` gives them (sorted), so the bytes are the same.
    pub fn photon_json(&self, hits: &[Hit], lang: &str) -> String {
        let mut out = String::with_capacity(256 + hits.len() * 400);
        out.push_str("{\"features\":[");
        let mut buf = String::new();
        // (key, value): a string, or written as it is (numbers, the extent)
        let mut props: Vec<(&'static str, String, bool)> = Vec::with_capacity(16);
        for (n, h) in hits.iter().enumerate() {
            let s = &self.shards[h.shard as usize];
            let e = s.ent(h.ent);
            props.clear();
            let strs = s.strs();
            let mut put = |props: &mut Vec<(&'static str, String, bool)>, k: &'static str, id: u32| {
                if id != NONE {
                    let v = strs.get(id, &mut buf);
                    if !v.is_empty() {
                        props.push((k, v.to_string(), true));
                    }
                }
            };
            let name = match lang {
                "en" if e.name_en != NONE => e.name_en,
                "de" | "fr" | "it" => s.lang_name(h.ent, lang).unwrap_or(e.name),
                _ => e.name,
            };
            let class = s.class(e.class);
            if h.num != NONE {
                props.push(("osm_key", "place".into(), true));
                props.push(("osm_value", "house".into(), true));
                props.push(("type", "house".into(), true));
                put(&mut props, "street", name);
                if let Some(n) = s.num(&e, h.num).map(|n| n.0).filter(|n| !n.is_empty()) {
                    props.push(("housenumber", n, true));
                }
            } else {
                put(&mut props, "osm_key", class.key);
                put(&mut props, "osm_value", class.value);
                let t = match e.kind {
                    1 => "street",
                    0 => ATYPE[(e.rank & 15).min(8) as usize],
                    _ => "house",
                };
                props.push(("type", t.into(), true));
                put(&mut props, "name", name);
                put(&mut props, "street", e.street);
                put(&mut props, "housenumber", e.hnr);
            }
            put(&mut props, "postcode", e.postcode);
            if e.adm != NONE {
                let a = s.adm(e.adm);
                put(&mut props, "city", s.adm_lang(e.adm, 0, lang).unwrap_or(a.city));
                put(&mut props, "district", s.adm_lang(e.adm, 1, lang).unwrap_or(a.district));
                put(&mut props, "locality", s.adm_lang(e.adm, 4, lang).unwrap_or(a.locality));
                put(&mut props, "county", s.adm_lang(e.adm, 2, lang).unwrap_or(a.county));
                put(&mut props, "state", s.adm_lang(e.adm, 3, lang).unwrap_or(a.state));
                if let Some(cc) = s.str(a.cc) {
                    let names = s.meta.countries.get(&cc);
                    if let Some(c) = names.and_then(|n| n.get(lang).or(n.get("name"))).filter(|c| !c.is_empty()) {
                        props.push(("country", c.clone(), true));
                    }
                    if !cc.is_empty() {
                        props.push(("countrycode", cc.to_uppercase(), true));
                    }
                }
            }
            if e.osm_id > 0 && h.num == NONE {
                props.push(("osm_type", (e.osm_type as char).to_string(), true));
                props.push(("osm_id", e.osm_id.to_string(), false));
            }
            if let (Some(x), true) = (e.ext, h.num == NONE) {
                let mut v = String::from("[");
                for (k, &c) in x.iter().enumerate() {
                    if k > 0 {
                        v.push(',');
                    }
                    push_f64(&mut v, c as f64 / UNIT);
                }
                v.push(']');
                props.push(("extent", v, false));
            }
            // (a key put twice keeps its last value, as a map does)
            props.sort_by(|a, b| a.0.cmp(b.0));
            let mut i = 0;
            while i + 1 < props.len() {
                if props[i].0 == props[i + 1].0 {
                    props.remove(i);
                } else {
                    i += 1;
                }
            }
            if n > 0 {
                out.push(',');
            }
            out.push_str("{\"geometry\":{\"coordinates\":[");
            push_f64(&mut out, h.x as f64 / UNIT);
            out.push(',');
            push_f64(&mut out, h.y as f64 / UNIT);
            out.push_str("],\"type\":\"Point\"},\"properties\":{");
            for (k, (key, v, quoted)) in props.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                out.push('"');
                out.push_str(key);
                out.push_str("\":");
                if *quoted {
                    push_str_json(&mut out, v);
                } else {
                    out.push_str(v);
                }
            }
            out.push_str("},\"type\":\"Feature\"}");
        }
        out.push_str("],\"type\":\"FeatureCollection\"}");
        out
    }

    /// Photon's answer built as a JSON tree: the way `photon_json` was written before, kept as the tests' reference.
    pub fn photon_json_tree(&self, hits: &[Hit], lang: &str) -> String {
        let mut feats = Vec::with_capacity(hits.len());
        for h in hits {
            let s = &self.shards[h.shard as usize];
            let e = s.ent(h.ent);
            let mut pr = serde_json::Map::new();
            let mut put = |k: &str, v: Option<String>| {
                if let Some(v) = v.filter(|v| !v.is_empty()) {
                    pr.insert(k.into(), serde_json::Value::String(v));
                }
            };
            let name = match lang {
                "en" if e.name_en != NONE => s.str(e.name_en),
                "de" | "fr" | "it" => s.lang_name(h.ent, lang).and_then(|id| s.str(id)).or_else(|| s.str(e.name)),
                _ => s.str(e.name),
            };
            let class = s.class(e.class);
            if h.num != NONE {
                let n = s.num(&e, h.num).map(|n| n.0);
                put("osm_key", Some("place".into()));
                put("osm_value", Some("house".into()));
                put("type", Some("house".into()));
                put("street", name);
                put("housenumber", n);
            } else {
                put("osm_key", s.str(class.key));
                put("osm_value", s.str(class.value));
                put(
                    "type",
                    Some(
                        match e.kind {
                            1 => "street",
                            0 => ATYPE[(e.rank & 15).min(8) as usize],
                            _ => "house",
                        }
                        .to_string(),
                    ),
                );
                put("name", name);
                put("street", s.str(e.street));
                put("housenumber", s.str(e.hnr));
            }
            put("postcode", s.str(e.postcode));
            if e.adm != NONE {
                let a = s.adm(e.adm);
                put("city", s.str(s.adm_lang(e.adm, 0, lang).unwrap_or(a.city)));
                put("district", s.str(s.adm_lang(e.adm, 1, lang).unwrap_or(a.district)));
                put("locality", s.str(s.adm_lang(e.adm, 4, lang).unwrap_or(a.locality)));
                put("county", s.str(s.adm_lang(e.adm, 2, lang).unwrap_or(a.county)));
                put("state", s.str(s.adm_lang(e.adm, 3, lang).unwrap_or(a.state)));
                if let Some(cc) = s.str(a.cc) {
                    let names = s.meta.countries.get(&cc);
                    put("country", names.and_then(|n| n.get(lang).or(n.get("name"))).cloned());
                    put("countrycode", Some(cc.to_uppercase()));
                }
            }
            if e.osm_id > 0 && h.num == NONE {
                pr.insert("osm_type".into(), serde_json::Value::String((e.osm_type as char).to_string()));
                pr.insert("osm_id".into(), serde_json::Value::from(e.osm_id));
            }
            if let (Some(x), true) = (e.ext, h.num == NONE) {
                pr.insert("extent".into(), serde_json::json!(x.iter().map(|&v| v as f64 / UNIT).collect::<Vec<_>>()));
            }
            feats.push(serde_json::json!({
                "type": "Feature",
                "properties": pr,
                "geometry": { "type": "Point", "coordinates": [h.x as f64 / UNIT, h.y as f64 / UNIT] }
            }));
        }
        serde_json::json!({ "type": "FeatureCollection", "features": feats }).to_string()
    }
}

/// A number as serde_json writes it (shortest form that reads back the same).
fn push_f64(out: &mut String, v: f64) {
    // SAFETY: serde_json writes valid UTF-8
    serde_json::to_writer(unsafe { out.as_mut_vec() }, &v).expect("a number");
}

/// A string as serde_json writes it, quotes and escapes included.
fn push_str_json(out: &mut String, v: &str) {
    // SAFETY: as above
    serde_json::to_writer(unsafe { out.as_mut_vec() }, v).expect("a string");
}

/// Photon's filters: `osm_tag` (`key`, `key:value`, `:value`, each with `!` to leave out) and `layer`, and the
/// country of a structured search. An answer is kept when it has one of the tags asked for (if any), none of the
/// tags left out, one of the layers asked for (if any), and the country.
#[derive(Default, Debug)]
pub struct Filter {
    pub include: Vec<(Option<String>, Option<String>)>,
    pub exclude: Vec<(Option<String>, Option<String>)>,
    pub layers: Vec<String>,
    pub country: Option<String>,
}

impl Filter {
    /// From the values of Photon's parameters `osm_tag` and `layer`.
    pub fn parse(tags: &[&str], layers: &[&str]) -> Filter {
        let mut f = Filter::default();
        for t in tags {
            let (neg_key, t) = match t.strip_prefix('!') {
                Some(r) => (true, r),
                None => (false, *t),
            };
            let (k, v) = t.split_once(':').unwrap_or((t, ""));
            let (neg_val, v) = match v.strip_prefix('!') {
                Some(r) => (true, r),
                None => (false, v),
            };
            let some = |x: &str| (!x.is_empty()).then(|| x.to_string());
            let (k, v) = (some(k), some(v));
            if k.is_none() && v.is_none() {
                continue;
            }
            if neg_key {
                f.exclude.push((k, v));
            } else if neg_val {
                if k.is_some() {
                    f.include.push((k.clone(), None));
                }
                f.exclude.push((k, v));
            } else {
                f.include.push((k, v));
            }
        }
        f.layers = layers.iter().flat_map(|l| l.split(',')).map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        f
    }
    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty() && self.layers.is_empty() && self.country.is_none()
    }
    /// Whether house-number hits (`osm_key=place`, `osm_value=house`, `layer=house`) can pass this filter.
    pub fn allows_house_number(&self) -> bool {
        let is = |p: &(Option<String>, Option<String>)| {
            p.0.as_ref().is_none_or(|x| x == "place") && p.1.as_ref().is_none_or(|x| x == "house")
        };
        (self.include.is_empty() || self.include.iter().any(is))
            && !self.exclude.iter().any(is)
            && (self.layers.is_empty() || self.layers.iter().any(|l| l == "house"))
    }
}

impl World {
    /// The tag, type and country an answer is given as in Photon's JSON.
    pub fn hit_tags(&self, h: &Hit) -> (String, String, &'static str, String) {
        let s = &self.shards[h.shard as usize];
        let e = s.ent(h.ent);
        let cc = if e.adm != NONE { s.str(s.adm(e.adm).cc).unwrap_or_default() } else { s.meta.cc.clone() };
        if h.num != NONE {
            return ("place".into(), "house".into(), "house", cc);
        }
        let class = s.class(e.class);
        let t = match e.kind {
            1 => "street",
            0 => ATYPE[(e.rank & 15).min(8) as usize],
            _ => "house",
        };
        (s.str(class.key).unwrap_or_default(), s.str(class.value).unwrap_or_default(), t, cc)
    }

    /// Whether an answer passes Photon's filters.
    pub fn keeps(&self, f: &Filter, h: &Hit) -> bool {
        if f.is_empty() {
            return true;
        }
        let (k, v, t, cc) = self.hit_tags(h);
        let is = |p: &(Option<String>, Option<String>)| p.0.as_ref().is_none_or(|x| *x == k) && p.1.as_ref().is_none_or(|x| *x == v);
        (f.include.is_empty() || f.include.iter().any(is))
            && !f.exclude.iter().any(is)
            && (f.layers.is_empty() || f.layers.iter().any(|l| l == t))
            && f.country.as_ref().is_none_or(|c| c.eq_ignore_ascii_case(&cc))
    }
}
