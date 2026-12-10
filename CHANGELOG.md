# Changelog

## 0.1.11 (2026-12-10)

Spatial candidate gathering for `bbox`-only forward searches and full-length street polyline coverage for `/reverse`. Thanks to @heldchen (Thomas, #23) and @devskale (#18, PR #22).

### Fixes and performance
- **Forward search with `bbox` without `lat`/`lon` (#23):** For common query words whose posting list exceeds `CAP_BYTES` (such as `Hauptstrasse` in Switzerland), `search::run` previously walked spatial grid cells only when both `lon` and `lat` were supplied, so a `bbox`-only query (`q=Hauptstrasse&bbox=7.29489,47.12259,7.29889,47.12659`) discarded the local street before the bounding-box check ran. Added `in_bbox()` to walk the grid cells inside the bounding box directly (falling back to `around()` at the map or box centre for large boxes > 256 cells, and scanning all cell entries on tiny boxes <= 9 cells if the posting set overflows), and filtered `World::route` place-name picks against `bbox` shards so out-of-box namesakes never starve in-box shards. Works immediately on existing `v3` shards without rebuilding.
- **Full-length street polylines for `/reverse` (#18, PR #22):** `tachyon build` previously kept only the first 16 line pieces per merged street in dump order (8 per dump entry, 32 points each), leaving long streets like Simmeringer Hauptstrasse in Vienna blind along parts of their length on `/reverse?layer=street`. The builder now retains up to 512 pieces per street (16 per dump entry, 64 simplified points each) and subsamples streets with more than 64 lines round-robin across 2D 4x4 sub-cell spatial buckets (protecting both east-west and north-south side arms and U-turns within a single cell, with deterministic bucket ordering). Backwards-compatible with existing `v3` shards (rebuild shards to populate the wider street geometry; adds ~0.36 % to `at.idx`).

### Before vs after (`v0.1.10` vs `v0.1.11`, release build)

Measured on the same machine and existing `v3` shards (3 alternating A/B runs median, 8 server workers on CPUs 0-7, 16 load clients on CPUs 8-15, `--answer-cache-mb 0`):

| Metric | `v0.1.10` | `v0.1.11` | Delta |
| --- | ---: | ---: | ---: |
| **CH+LI `q=Hauptstrasse` + `bbox` only (#23)** (Aegerten) | 0 hits (`X-Shards: ch`) | **1 hit (`902308771`, Hauptstrasse, Aegerten)** | **Fixed (#23)** |
| **Vienna long-street `/reverse` coverage (#18, PR #22, rebuilt `at.idx`)** | 242 blind points across 213 streets | **0 blind points** (2D 4x4 sub-cell bucketing) | **Fixed (#18)** |
| **AT forward accuracy** (`at-drawn-7`, 979 queries) | 952/979 (MRR 0.9825) | **952/979 (MRR 0.9825)** | 0 regressions |
| **AT forward throughput** (`at.idx`, 16 clients) | 24,516 req/s (p50 0.4 ms / p95 2.0 ms) | 24,442 req/s (p50 0.4 ms / p95 2.0 ms) | -0.30 % (unchanged) |

## 0.1.10 (2026-12-10)

Numeric postcode prefix autocomplete and dictionary-aware multi-shard routing for numeric-only queries. Thanks to @heldchen (Thomas, #21).

### Fixes and performance
- **Numeric postcode prefix autocomplete (#21):** When a query contains only numeric tokens (such as `949` or `800` while typing a postcode), `search_shard` already clears `nums` and searches the tokens against the shard dictionary, and now also sets `last_text = true` so the trailing numeric token enables prefix expansion (`dict.prefix_range`). Exact lookups (`9490`, `8001`) keep full-exact ranking, street + house number queries (`Mariahilfer Strasse 120`) are untouched, and the fix works immediately on existing `v3` shards without rebuilding.
- **Numeric-only multi-shard routing (#21):** In `World::guess`, digit tokens are only skipped when the query also contains text words (for house numbers). For numeric-only queries like `949` or `800`, `guess()` now checks each shard's `WordBloom` and dictionary prefix range so only shards that actually index matching postcodes/numbers are queried (`X-Shards: li` for `949` and `X-Shards: ch` for `800` instead of fanning out to both).

### Before vs after (`v0.1.9` vs `v0.1.10`, release build)

Measured on the same machine and existing `v3` shards (3 alternating A/B runs median, 8 server workers on CPUs 0-7, 16 load clients on CPUs 8-15, `--answer-cache-mb 0`, no shard rebuild):

| Metric | `v0.1.9` | `v0.1.10` | Delta |
| --- | ---: | ---: | ---: |
| **CH+LI `q=949` (`osm_tag=place:postcode`)** | 0 hits (`X-Shards: ch,li`) | **9 hits (`9490`-`9498`, `X-Shards: li`)** | **Fixed (#21), 1 shard** |
| **CH+LI `q=800` (`osm_tag=place:postcode`)** | 0 hits (`X-Shards: ch,li`) | **7 hits (`8001`-`8008`, `X-Shards: ch`)** | **Fixed (#21), 1 shard** |
| **CH+LI `q=9490` / `q=8001`** | 1 hit (`X-Shards: ch,li`) | **1 hit (`X-Shards: li` / `ch`)** | **Half shards queried** |
| **AT sealed accuracy** (`at-drawn-20261208`, 5,216 queries) | 4,952 Top-1 (MRR 0.9582) | **4,952 Top-1 (MRR 0.9582)** | 0 regressions |
| **AT forward throughput** (`at.idx`, 16 clients) | 24,519 req/s (p50 0.4 ms / p95 2.0 ms) | 24,447 req/s (p50 0.4 ms / p95 2.0 ms) | -0.29 % (unchanged) |

## 0.1.9 (2026-12-10)

Preserved `address_type` for non-place, non-street features (fixing postcode centres being classified as `type=house` instead of `type=other` and excluded by `layer=other`), Homebrew tap installation, and resumable planet downloads for the prebuilt shard workflow. Thanks to @heldchen (Thomas, #20).

### Fixes and packaging
- **Preserve POI `address_type` and `layer` classification (#20):** `Builder::add` now records `format::atype(&p.atype)` in the low 4 bits of `Ent::rank` for `Kind::Poi` entries (0 extra bytes in the shard format, defaulting to `0` = `house` when omitted) and `osm.rs` assigns matching `address_type` values (`other` for `place=postcode`, `natural=*`, `leisure=park|nature_reserve`; `locality` for `place=square`) on direct PBF builds. `World::reverse_filtered`, `World::photon_json`, `World::photon_json_tree`, and `World::hit_tags` now read `ATYPE[(e.rank & 15).min(8)]` uniformly for places and POIs, so `place:postcode` features (such as `9490` Vaduz, `8001` Zurich, `8200` Schaffhausen, `104 31` Athens) return `type=other`, match `layer=other`, and are excluded from `layer=house`. Fully backwards-compatible with existing `v3` shards (rebuild shards to pick up the stored `address_type` bits).
- **Homebrew tap:** Added `brew install marselnenaj/tap/tachyon` to `README.md`.
- **Prebuilt OCI shards workflow:** Switched `.github/workflows/shards.yml` from single-stream piping to resumable downloads (`curl -C -` with automatic retries) so transient TLS resets during full-planet builds never abort the build.

### Before vs after (`v0.1.8` vs `v0.1.9`, release build)

Measured on the same machine (3 alternating A/B runs median, 8 server workers on CPUs 0-7, `--answer-cache-mb 0`, `at.idx`):

| Metric | `v0.1.8` | `v0.1.9` | Delta |
| --- | ---: | ---: | ---: |
| **Postcode classification (#20)** (`104 31` Athens, rebuilt `gr.idx`) | `type=house`, excluded by `layer=other` | **`type=other`**, returned by `layer=other`, excluded by `layer=house` | **Fixed (#20)** |
| **`/api` forward throughput** (`at.idx`, 8 workers) | 23,126 req/s | **23,558 req/s** | +1.87 % |
| **`/reverse` unfiltered throughput** (`at.idx`, 8 workers) | 17,352 req/s | 17,309 req/s | -0.25 % (unchanged) |
| **`/reverse?layer=street` throughput** (`at.idx`, 8 workers) | 16,490 req/s | 16,474 req/s | -0.10 % (unchanged) |
| **`/reverse?layer=other` throughput** (`at.idx`, 8 workers) | 22,902 req/s | **23,267 req/s** | +1.59 % |
| **`/reverse?osm_tag=amenity` throughput** (`at.idx`, 8 workers) | 22,707 req/s | 22,501 req/s | -0.91 % (unchanged) |
| **AT reverse accuracy** (`at-reverse-8`, existing `at.idx`) | 329/434 (MRR 0.8218) | 329/434 (MRR 0.8218) | 0 regressions |

## 0.1.8 (2026-12-10)

In-search filtering for `/reverse` (fixing `layer` / `osm_tag` truncation and speeding up filtered reverse lookups by +47 % to +66 %), consistent decimal MB formatting across CLI commands, and `/reverse` radius unit docs. Thanks to @devskale (#17) and @rxolve (#16).

### Fixes and performance
- **In-search `/reverse` filtering (#17):** Added `World::reverse_filtered` and wired `GET /reverse` directly into it instead of pulling a fixed 200-candidate pool and post-filtering. Excluded layers (such as house numbers when `layer=street` or `osm_tag=amenity` is requested) no longer fill the candidate pool or trigger house-number scans, precomputed layer flags reject non-matching kinds before distance math, and a lazy per-class cache evaluates each distinct `osm_tag` class at most once per shard instead of once per visited entry. Works immediately on existing `v3` shards without rebuilding.
- **Consistent decimal `MB` output (#16):** `tachyon build` and `tachyon serve` now format byte sizes as decimal `MB` (`bytes as f64 / 1e6`, one decimal place) matching `tachyon info`, so all three commands report the same number and small shards show `0.5 MB` instead of `0 MB`.
- **Docs (#17):** Documented `radius` unit and bounds (`km`, default `1.0`, clamped `0.01`-`5.0`) in the `GET /reverse` endpoint table in `README.md`.

### Before vs after (`v0.1.7` vs `v0.1.8`, release build)

Measured on the same machine and existing `v3` shards (3 alternating A/B runs median, 8 server workers on CPUs 0-7, load generator on CPUs 8-15, `--answer-cache-mb 0`, no shard rebuild):

| Metric | `v0.1.7` | `v0.1.8` | Delta |
| --- | ---: | ---: | ---: |
| **Grillgasse 22, Wien (`layer=street`, `limit=50`, `radius=0.5`)** | 17 unique streets (357 us) | **50 unique streets** (**233 us**) | **Fixed (#17), -35 % latency** |
| **`/reverse?layer=street` throughput** (`at.idx`, 8 workers) | 25,861 req/s (p50 0.21 ms / p95 1.00 ms) | **38,113 req/s** (**p50 0.14 ms / p95 0.70 ms**) | **+47.38 %** |
| **`/reverse?osm_tag=amenity` throughput** (`at.idx`, 8 workers) | 27,696 req/s (p50 0.18 ms / p95 1.01 ms) | **45,916 req/s** (**p50 0.09 ms / p95 0.68 ms**) | **+65.79 %** |
| **`/reverse` unfiltered throughput** (`at.idx`, 8 workers) | 31,401 req/s (p50 0.14 ms / p95 0.97 ms) | 31,070 req/s (p50 0.14 ms / p95 0.99 ms) | -1.05 % (p50 unchanged) |
| **`/api` DE forward throughput** (`de.idx`, 8 workers) | 13,677 req/s (p50 0.21 ms / p95 2.21 ms) | 13,652 req/s (p50 0.21 ms / p95 2.22 ms) | -0.18 % (unchanged) |
| **AT / GR reverse accuracy** (`at-reverse-8`, `gr-reverse-8`) | 329/434 (AT), 328/440 (GR) | 329/434 (AT), 328/440 (GR) | 0 regressions |

## 0.1.7 (2026-12-10)

Per-house postcode preservation on multi-postcode streets, typo-tolerant routing for regional multi-shard deployments without a map position, and consensus voting for localized admin names. Thanks to @heldchen (Thomas, #14, #15).

### Fixes and data quality
- **Per-house postcode preservation (#14):** When a street spans multiple postcodes or merges an early segment carrying a minority/PO-box postcode (e.g. `Bahnhofstrasse 21, 8200 Schaffhausen` returning `8201` or `Bahnhofstrasse 17, 8001 Zurich` returning `8021`), `Builder::attach_houses` now assigns the majority house postcode to the main street and splits houses with a different explicit postcode into dedicated postcode pieces so every house returns its exact postcode from the dump (requires rebuilding shards; adds only +0.09 % entries on Germany).
- **Typo-tolerant routing on regional multi-shard deployments (#15):** When searching without `lat`/`lon` across multiple country shards without `world.idx` (e.g. `ch.idx` + `li.idx`, or any regional setup with up to 16 country shards) or with a regional `bbox`, fall back to typo-tolerant search across the bounded candidate shards whenever exact-word routing finds no hits. Exact queries keep their single-shard fast path (`X-Shards: ch`), and large planet deployments without a regional `bbox` never fan out. Works immediately on existing `v3` shards without rebuilding.
- **Consensus voting for localized admin names:** Replaced first-seen `or_insert` in `Builder` with per-`(adm, field, lang)` majority voting against the local name so a single mistagged border object in a Photon dump (e.g. a shop with `addr:city=Ismaning` inside `Unterfohring`) cannot poison the shared admin tuple for an entire town. Also keeps country names ahead of translated state/county names in `far` and trims 4-word builder-time dictionary compounds (already handled at query time since `v0.1.2`), shrinking rebuilt `de.idx` from 605 MB to 590 MB and trimming 246k noise words.

### Before vs after (`v0.1.6` vs `v0.1.7`, release build)

Measured on the same machine (3 alternating A/B runs median, 8 server workers on CPUs 0-7, load generator on CPUs 8-15, `--answer-cache-mb 0`):

| Metric | `v0.1.6` | `v0.1.7` | Delta |
| --- | ---: | ---: | ---: |
| **Swiss house postcodes (#14)** (rebuilt CH+LI) | `8201` (Schaffhausen), `8021` (Zurich) | **`8200`** (Schaffhausen), **`8001`** (Zurich) | **Fixed (#14)** |
| **Multi-shard typo without map position (#15)** (`ch+li`, `lausanme`) | Empty (`X-Shards` empty) | **`Lausanne`** (`X-Shards: ch,li`, exact `lausanne` stays `ch`) | **Fixed (#15)** |
| **DE sealed accuracy** (5,210 queries, existing shard) | 4,836 Top-1 (92.82 %), MRR 0.9386 | **4,836** Top-1 (**92.82 %**), MRR **0.9386** | 0 regressions |
| **DE sealed accuracy** (5,210 queries, rebuilt `de.idx`) | 4,836 Top-1 (old shard) | **4,834** Top-1 (rebuilt shard, 590 MB) | Level (`+0.000 [-0.001, +0.001]`) |
| **DE throughput** (`de.idx`, 8 workers) | 13,748 req/s (p50 0.21 ms / p95 2.21 ms) | 13,740 req/s (p50 0.21 ms / p95 2.21 ms) | -0.06 % (unchanged) |
| **AT throughput** (`at.idx`, 8 workers) | 28,982 req/s (p50 0.12 ms / p95 1.13 ms) | 28,991 req/s (p50 0.12 ms / p95 1.13 ms) | +0.03 % (unchanged) |
| **World throughput** (220 shards, DE load) | 8,504 req/s (p50 0.41 ms / p95 3.31 ms) | 8,504 req/s (p50 0.40 ms / p95 3.31 ms) | +0.00 % (unchanged) |

## 0.1.6 (2026-12-10)

English/translated place-name ranking fix, localized administrative fields (`city`, `district`, `county`, `state`, `locality`), and byte-reproducible PBF and Austrian address-register builds. Thanks to @weiserhase (Jan Keller, #8, #9, PR #11, PR #12) and @kamenxrider (#10).

### Search and multilingual output
- **Translated place-name ranking (#10):** Score exact translated place names (`name:en`, `name:de`, `name:fr`, `name:it`, such as `Rome`, `Athens`, `Venice`, `Naples`, `Warsaw`, `Brussels`, `Cologne`, `Vienna`, `Munich`, `Milan`, `Florence`, `Prague`) on par with primary local names instead of docking them behind small US/foreign namesakes. Works immediately on existing `v3` shards without rebuilding.
- **Localized administrative fields (#10):** Added optional backwards-compatible `Sec::AdmLangNames` section (section 32) to `v3` shards storing translated `city`, `district`, `county`, `state`, and `locality` names (`en`, `de`, `fr`, `it`) from both GraphHopper dumps and OSM PBF boundaries, indexed for cross-language search and returned when `?lang=` is requested (e.g. `Athens&lang=en` returns `state: "Attica"` and `county: "Regional Unit of Central Athens"`, while omitting `lang` preserves the local script). Older `v3` shards without section 32 continue to open seamlessly.

### Reproducible builds and hardening
- **Deterministic PBF builds (#8, PR #12 by @weiserhase):** Sort boundary relations by relation ID and hand parsed PBF place batches to the builder in block order so builds are byte-identical across runs and `--threads` counts.
- **Bounded sliding-window backpressure on PBF builds:** Gate worker block claims behind a `Condvar` sliding window (`max(threads * 2, 64)` blocks) with error/drop wakeups so out-of-order waiting batches stay memory-capped on large extracts without risking a channel deadlock.
- **Deterministic `--register-at` builds (#9, PR #11 by @weiserhase):** Sort register `most` and `above` street maps by street ID before numbering place tuples, plus a roundtrip regression test in `tests/roundtrip.rs` verifying byte-identical register builds.

### Before vs after (`v0.1.5` vs `v0.1.6`, release build)

Measured on the same machine and existing `v3` shards (3 alternating A/B runs median, 8 server workers on CPUs 0-7, load generator on CPUs 8-15, `--answer-cache-mb 0`, no shard rebuild):

| Metric | `v0.1.5` | `v0.1.6` | Delta |
| --- | ---: | ---: | ---: |
| **European cities in English** (220-shard planet) | Local US namesakes outranked `Rome`, `Athens`, `Venice`, `Naples`, etc. | **12 / 12 Top-1** (`Rome`, `Athens`, `Venice`, `Naples`, `Warsaw`, `Brussels`, `Cologne`, `Vienna`, `Munich`, `Milan`, `Florence`, `Prague`) | **Fixed (#10)** |
| **GR sealed accuracy** (4,575 queries) | 4,281 Top-1 (93.57 %), MRR 0.9524 | **4,296** Top-1 (**93.90 %**), MRR **0.9550** | **+15 Top-1 / +11 Top-3** (`latin letters` 332 -> 348/400, significant) |
| **JP sealed accuracy** (5,291 queries) | 4,904 Top-1 (92.69 %), MRR 0.9415 | **4,907** Top-1 (**92.74 %**), MRR **0.9418** | **+3 Top-1** (0 regressions) |
| **AT / DE sealed accuracy** (10,426 queries) | 4,871 / 4,836 Top-1 | 4,871 / 4,836 Top-1 | 0 regressions |
| **DE throughput** (`de.idx`, 8 workers) | 13,681 req/s (p50 0.21 ms / p95 2.20 ms) | 13,723 req/s (p50 0.21 ms / p95 2.20 ms) | +0.31 % (unchanged) |
| **AT throughput** (`at.idx`, 8 workers) | 28,658 req/s (p50 0.12 ms / p95 1.14 ms) | 28,599 req/s (p50 0.12 ms / p95 1.14 ms) | -0.21 % (unchanged) |
| **World throughput** (220 shards, DE load) | 8,340 req/s (p50 0.42 ms / p95 3.36 ms) | 8,323 req/s (p50 0.42 ms / p95 3.36 ms) | -0.20 % (unchanged) |

## 0.1.5 (2026-12-09)

- **macOS build fix:** Gate Linux-only `memmap2::Advice::PopulateRead` behind `#[cfg(target_os = "linux")]` in `Shard::warm` so `aarch64-apple-darwin` (Apple Silicon) builds cleanly alongside `linux-x86_64-musl` and `linux-aarch64-musl` with prebuilt tarballs + `SHA256SUMS` attached to GitHub Releases.

## 0.1.4 (2026-12-09)

HTTP server DoS hardening, optional `--cors-origin` support, multi-house reverse geocoding, and automated prebuilt release binaries.

### Security and HTTP server
- **Optional `--cors-origin <origin>`:** Supports `*` or a single origin (e.g. `https://example.com`), validates against CRLF/whitespace header injection at startup, handles `OPTIONS` preflight with `204 No Content`, and emits proper `Vary: Origin` / `Vary: Origin, Accept-Encoding` headers. Off by default so reverse proxies do not duplicate headers.
- **DoS and parameter hardening:** Caps query parameters (`MAX_PARAMS = 64`) and `osm_tag`/`layer` filters (`16` each) to block CPU amplification from huge query strings, enforces geographic coordinate bounds (`lat` in `[-90, 90]`, `lon` in `[-180, 180]`, valid `bbox`), bounds leading blank lines (`MAX_BLANK_LINES = 4`), adds a 100 ms write timeout on `503` connection-cap rejections, guards the active connection counter with RAII `ConnGuard` so panics cannot leak connection slots, and recovers cleanly from poisoned locks on `/health`, `/status`, and `/metrics`.

### Reverse geocoding and releases
- **Multi-house reverse lookup (`World::reverse`):** Keep up to `limit` (capped at 5) nearest house numbers per street using a fixed stack buffer instead of dropping all but one house per street, lifting house-level Top-3 recall in Austria from 77.3 % to 90.9 % and in Greece from 70.0 % to 90.0 % with zero heap allocation and no shard rebuild.
- **Prebuilt release binaries:** Added `.github/workflows/release.yml` to automatically attach static `linux-x86_64-musl`, `linux-aarch64-musl`, and `macos-arm64` tarballs plus `SHA256SUMS` to every GitHub release.

### Before vs after (`v0.1.3` vs `v0.1.4`, release build)

Measured on the same machine and existing `v3` shards (3 alternating A/B runs median, 8 server workers on CPUs 0-7, load generator on CPUs 8-15, `--answer-cache-mb 0`, no shard rebuild):

| Metric | `v0.1.3` | `v0.1.4` | Delta |
| --- | ---: | ---: | ---: |
| **AT reverse house Top-3** (`at-reverse-8`, 110 houses) | 85 / 110 (77.3 %), total MRR 0.8091 | **100 / 110 (90.9 %)**, total MRR **0.8218** | **+15 houses Top-3 (+13.6 pts)** |
| **GR reverse house Top-3** (`gr-reverse-8`, 110 houses) | 77 / 110 (70.0 %), total MRR 0.8087 | **99 / 110 (90.0 %)**, total MRR **0.8303** | **+22 houses Top-3 (+20.0 pts)** |
| **DE throughput** (`de.idx`, 8 workers) | 13,717 req/s (p50 0.21 ms / p95 2.20 ms) | 13,744 req/s (p50 0.21 ms / p95 2.19 ms) | +0.20 % (unchanged) |
| **AT throughput** (`at.idx`, 8 workers) | 28,593 req/s (p50 0.12 ms / p95 1.14 ms) | 28,648 req/s (p50 0.12 ms / p95 1.14 ms) | +0.19 % (unchanged) |
| **World throughput** (220 shards, DE load) | 8,457 req/s (p50 0.41 ms / p95 3.30 ms) | 8,469 req/s (p50 0.41 ms / p95 3.34 ms) | +0.14 % (unchanged) |

## 0.1.3 (2026-12-09)

Fix for abbreviated English street directionals (`N`/`S`/`E`/`W`, `NE`/`NW`/`SE`/`SW`) without requiring any shard rebuild (thanks to @Gerry9000, #7).

### Fixes
- **Directional guard in house-number parser (#7):** Keep single-letter cardinal directionals (`N`, `S`, `E`, `W`) in `Parsed.text` when followed by street words (`350 N State St Salt Lake City`, `Salt Lake City, 350 N State St`, `Salt Lake City 350 N State St`, `1200 E Main St`) instead of attaching them to the house number (`350n`), while preserving spaced European house-number suffixes (`Hauptstraße 12 e`, `Hauptstraße 12 e, Wien`, `Hauptstraße 12 e Wien`, `12 e, Wien`, `12 A Hauptstraße`, `Mariahilfer Straße 12 a, Wien`).
- **Query-time English directional expansion (#7):** Expand cardinal and intercardinal directionals (`n` <-> `north`, `s` <-> `south`, `e` <-> `east`, `w` <-> `west`, `ne` <-> `northeast`, `nw` <-> `northwest`, `se` <-> `southeast`, `sw` <-> `southwest`) in `expand_inner` and `World::guess` on English shards (`EN`), plus terminal prefix completion (`northw` -> `nw`). Works immediately on existing `v3` shards without rebuilding, keeps `'s` possessives (`St. James's Square`) separate from `south`, and preserves exact tie-breaking for literal letter streets (`Avenue N`).
- **Regression tests:** Added parser, directional alias, and roundtrip tests covering `350 N State St`, `Salt Lake City, 350 N State St`, `350 N. State St`, `350 State St N`, `N State St`, `350 NW Glisan St`, and `Avenue N`.

### Before vs after (`v0.1.2` vs `v0.1.3`, release build)

Measured on the same machine and existing `v3` shards (3 alternating A/B runs median, 8 server workers on CPUs 0-7, load generator on CPUs 8-15, `--answer-cache-mb 0`, no shard rebuild):

| Metric | `v0.1.2` | `v0.1.3` | Delta |
| --- | ---: | ---: | ---: |
| **US abbreviated directional checks** (`us.idx` / World) | Wrong direction / POI (`South State St`, `Sip N Dip`, `Northeast Glisan St`) | **Exact Top-1 parity** (`North State Street 350`, `Northwest Glisan Street`, `East Main Street 1200`, `Avenue N`) | **Fixed (#7)** |
| **US accuracy (`mixed-view-8`, `us`)** | 130 / 154 Top-1, MRR 0.8491 | 130 / 154 Top-1, MRR 0.8491 | 0 regressions |
| **DE throughput** (`de.idx`, 8 workers) | 13,705 req/s (p50 0.21 ms / p95 2.20 ms) | 13,695 req/s (p50 0.21 ms / p95 2.21 ms) | -0.07 % (unchanged) |
| **AT throughput** (`at.idx`, 8 workers) | 28,560 req/s (p50 0.12 ms / p95 1.14 ms) | 28,545 req/s (p50 0.12 ms / p95 1.14 ms) | -0.05 % (unchanged) |
| **World throughput** (220 shards, DE load) | 8,411 req/s (p50 0.41 ms / p95 3.34 ms) | 8,346 req/s (p50 0.41 ms / p95 3.37 ms) | -0.77 % |
| **US throughput** (`us.idx`, 8 workers) | 7,976 req/s (p50 0.60 ms / p95 3.27 ms) | 7,700 req/s (p50 0.68 ms / p95 3.27 ms) | -3.46 % (p95 unchanged) |

## 0.1.2 (2026-12-09)

Query-time compound suffix splitting for hyphenated street names typed without hyphens (no shard rebuild required), stronger first-letter typo recall on German/Austrian streets, and benchmark docs cleanup.

### Search and routing
- **Half-hyphenated street names without hyphens:** Split German and Dutch compound street tokens at query time when all resulting parts exist in the shard dictionary (e.g. `Franz Josefskai` -> `Franz-Josefs-Kai`, `Maria Theresienstraße` / `Maria Theresienstr` -> `Maria-Theresien-Straße`, `Kurt Schumacherstraße` -> `Kurt-Schumacher-Straße`, `Karl Marxallee` -> `Karl-Marx-Allee`, `Otto Suhrallee` -> `Otto-Suhr-Allee`, `Sankt Veitgasse` -> `St.-Veit-Gasse`). Works immediately on existing `v3` shards without rebuilding.
- **World shard routing:** `World::guess` recognizes split compound suffixes (including prefixes on the trailing word), routing queries like `Franz Josefskai Wien` and `Maria Theresienstraße Innsbruck` directly to the right country shard.
- **First-letter typo recovery on compounds:** When a typo scan still fails to find a full match, fall back to splitting unknown compound street words only on shards that know the remaining query words.
- **Builder:** Widen joined compound indexing for future shard builds from 2-3 words to 2-4 words (up to 40 characters).
- **Docs and bench scripts:** Cleaned remaining internal references and broken doc links in `docs/benchmark.md` and `bench/`.

### Before vs after (`v0.1.1` vs `v0.1.2`, release build)

Measured on the same machine and existing `v3` shards (3 alternating A/B runs median, 8 server workers on CPUs 0-7, load generator on CPUs 8-15, `--answer-cache-mb 0`, no shard rebuild):

| Metric | `v0.1.1` | `v0.1.2` | Delta |
| --- | ---: | ---: | ---: |
| **AT sealed accuracy** (5,216 queries) | 4,844 Top-1 (92.87 %), 4,972 Top-3, MRR 0.9414 | **4,871** Top-1 (**93.39 %**), **5,003** Top-3, MRR **0.9469** | **+27 Top-1 / +31 Top-3** (0 regressions, `typo/first` 93 -> 119/160) |
| **DE sealed accuracy** (5,210 queries) | 4,818 Top-1 (92.48 %), 4,919 Top-3, MRR 0.9349 | **4,836** Top-1 (**92.82 %**), **4,940** Top-3, MRR **0.9386** | **+18 Top-1 / +21 Top-3** (0 regressions, `typo/first` 93 -> 110/160) |
| **Half-hyphenated DACH street checks** (AT/DE/World) | 0 / 12 Top-1 | **12 / 12 Top-1** | **+12 / 12** |
| **DE throughput** (`de.idx`, 8 workers) | 13,887 req/s (p50 0.21 ms / p95 2.18 ms / p99 3.15 ms) | 13,739 req/s (p50 0.21 ms / p95 2.20 ms / p99 3.22 ms) | -1.1 % (p50 unchanged) |
| **AT throughput** (`at.idx`, 8 workers) | 29,435 req/s (p50 0.12 ms / p95 1.11 ms / p99 1.71 ms) | 28,529 req/s (p50 0.12 ms / p95 1.14 ms / p99 1.74 ms) | -3.1 % (p50 unchanged) |
| **World throughput** (220 shards, DE load) | 9,001 req/s (p50 0.39 ms / p95 3.10 ms / p99 5.35 ms) | 8,801 req/s (p50 0.40 ms / p95 3.16 ms / p99 5.74 ms) | -2.2 % |

## 0.1.1 (2026-12-09)

Security hardening, search/reverse fixes, and official multi-arch Docker support.

### Security
- **Reverse lookup DoS fix:** Deduplicate visited entries in `World::reverse` with a `HashSet` and cap visited entries per request (`25,000`), eliminating quadratic CPU exhaustion on large-radius reverse lookups near dense cities.
- **HTTP server hardening:** Keep `force_close` separate from `Connection: keep-alive` so requests with a `Content-Length` body can never smuggle a follow-up request, and enforce a 5-second total request-head deadline against slowloris clients.
- **Shard validation on open:** Validate all internal offset tables (`PostOff`, `AdmOff`, `AdmMemOff`, `ClsOff`, `StrBlocks`, `DictBlocks`, `GridOff`, `EntBlocks`, `GeomOff`) and word-metadata section lengths in `Shard::open` so malformed shards are rejected before going live.
- **Builder and PBF hardening:** Sanitize `country_code` before constructing shard filenames (`^[a-z0-9_]{1,16}$`), bound PBF header and decompressed blob sizes (`64 KB` / `64 MB`), cap in-flight dump parser batches, and prune stale multi-part shard files after rebuilds.
- **Zero-query-logging privacy:** Remove query words from `TACHYON_TRACE` output (keep word count, timings, and counts only).
- **Load generator hardening:** Enforce bounded line, header, trailer, and body limits with zero-allocation draining and proper chunk-extension parsing.

### Fixes and performance
- **Spaced house-number suffixes (thanks to @webworkerJoshua, #6):** Parse spaced single-letter suffixes (`"Mariahilfer Straße 12 a"` -> `"12a"`) without merging across commas, abbreviations (`"a. M."`), or standalone postcodes.
- **Geographic correctness:** Wrap longitude differences across +/-180 degrees in `metres()`, scale reverse-search longitude ring radius and early-exit reach by `cos(lat)` for high latitudes, check `bbox` on final matched house coordinates, widen PBF midpoint sums to `i64`, and index stored house cells in the grid for register-only streets.
- **Zero-allocation house scoring:** Remove per-candidate `String` allocations in `eq_norm_num` and `in_range`.
- **Container & Docker support (thanks to @Niek):** Minimal `FROM scratch` static musl `Dockerfile`, multi-arch `linux/amd64` and `linux/arm64` GHCR publishing (`ghcr.io/marselnenaj/tachyon`), and native POSIX `SIGTERM`/`SIGINT` handling in `tachyon serve` so containers stop immediately without `--init`.
- **Dependencies & CI:** Updated `serde` (`1.0.230`), `memmap2` (`0.9.12`), added RustSec `cargo audit`, CodeQL for Rust, Dependabot, Greptile reviews, and `SECURITY.md`.

## 0.1.0 (2026-12-09)

Initial public release of **Tachyon**, a self-hosted world geocoder written in Rust with a drop-in Photon HTTP API.

### Index and storage (`TACHYON\x03`)
- One read-only, memory-mapped shard file per country plus `world.idx` for globally known places (full planet: 220 shards + `world.idx`, 9.57 GiB on disk vs 98.3 GB for Photon 1.3.0; built in ~22 minutes from a Photon planet dump).
- Entries ordered by rank so top matches sit at the front of every posting list.
- 64-bit letter masks and letter-pair hashes with runtime-dispatched AVX2 + POPCNT typo scanning.
- Compact per-shard Bloom filter (`Sec::WordBloom`, ~1.25 bytes/word in level-0 warm data) so irrelevant countries are skipped in RAM without faulting dictionaries from disk under tight memory caps.
- Simplified street polylines (`Sec::GeomOff`, `Sec::GeomData`) with multi-cell grid indexing and 20 m street tie-break bias for `/reverse`.
- Multi-language display names (`Sec::LangNames` for `de`, `fr`, `it`), `locality` support, German phonetic codes, Latin transliteration for Greek and Cyrillic, half-width katakana folding, CJK character-pair search and Japanese block-address parsing.
- Sources: OpenStreetMap via streamed Photon JSON dumps, raw `.osm.pbf` extracts with built-in boundary resolution, and Austria's BEV address register (`--register-at`).

### HTTP API and serving
- Drop-in Photon-compatible `/api`, `/reverse`, `/structured`, `/status`, plus `/health` and Prometheus `/metrics` (`tachyon_*`).
- Search-as-you-type with prefixes, typos, compound splitting/joining, abbreviations, `osm_tag` and `layer` filters, `bbox`, and map-view bias (`lat`, `lon`, `zoom`).
- Bounded worker pool with overload-gated queue shedding, per-session superseding (`429` on stale keystrokes), background warm-up (`MADV_POPULATE_READ`), page-fault watchdog (`io_mode`), and zero-downtime live shard hot-swap.
- HTTP `Accept-Encoding: gzip` compression (-74.9 % response size), bounded HTTP header checks (`414`/`431`/`501`), and zero query logging.

### Benchmark summary
- **Planet load (8 GB RAM cap, 8 cores, open loop, answer cache off):** 1,000 req/s at 0.95 ms p50 / 7.20 ms p99 (1.35 cores, 181 MB own heap); sustained capacity 3,250 req/s (1.54 ms p50 / 10.18 ms p99, 0 errors) vs Photon 1.3.0 < 50 req/s; 2,000 req/s burst 100 % answered vs 2.5 %; 6,500 req/s burst (2x capacity) holds 1.86 ms p50 / 13.31 ms p99 on answered requests and recovers in 1 s.
- **Planet under 2 GB RAM cap (`memory.max = 2G`):** 625 req/s sustained with 0 errors and 0 OOMs (1.67 ms p50, 29.5 ms p95, 1.08 cores, 192 MB own heap).
- **Sealed search accuracy (20,292 queries across AT, DE, GR, JP):** Austria 92.9 % (+7.5 pts vs Photon), Germany 92.5 % (+8.1 pts), Greece 93.6 % (+3.4 pts, behind in none), Japan 92.7 % (+12.8 pts, behind in none), 9-country neighbours 92.6 % (+8.0 pts).
- **Reverse geocoding:** Austria 75.8 % vs Photon 56.9 % (+18.9 pts, 0.6 ms cold p50), Greece 74.5 % vs 60.2 % (+14.3 pts, 0.3 ms cold p50).
- **Five-engine regional comparison (8 GB cap, 8 cores, DE/BY):** Tachyon 92.5 % / >= 3,000 req/s vs Photon 1.3.0 84.4 % / 50-100 req/s, Nominatim 5.3.3 64.2 % / 200 req/s, Pelias 63.6 % / 200 req/s, Typesense 30.2 61.2 % / < 25 req/s.
