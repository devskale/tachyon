# The benchmark

Two things are measured: whether an engine finds what was asked for, and how long it takes. Everything needed to
repeat it is in this folder.

## Scripts at a glance

| Script | What it does |
| --- | --- |
| `make_queries.py` | Draws random forward-search sets (addresses, streets, POIs, places, half-typed, typos, transliterations, kinds) from a Photon dump. |
| `make_reverse.py` | Draws reverse-geocoding point sets from a Photon dump. |
| `add_views.py` | Attaches realistic map views (`near`, `on the map`, `country`, `far`) to every question in a set. |
| `run.py` | Sends questions (and optional keystrokes) to one or more Photon-compatible HTTP engines, scores Top-1/Top-3/MRR and computes paired McNemar 95 % intervals. |
| `bench.sh` | Runs a single-country head-to-head (start time, quality, keystrokes, load ladder, memory) for Tachyon vs Photon. |
| `load.py` / `load_report.py` | Open-loop multi-session typing load test inside a cgroup `MemoryMax` scope (`cold`, `steps`, `burst`, `soak`, `update`, `restart`). |
| `same.py` | Byte-for-byte regression check comparing two Tachyon binaries on every keystroke of the dev view sets. |
| `conformance.py` | Compares Photon HTTP API parameters and response fields against Photon 1.3.0. |
| `compare.sh` / `final.sh` | Runs the regional five-engine comparison (Tachyon, Photon, Nominatim, Pelias, Typesense) and full sealed suites. |

## The questions

| Set | What | How it was made |
| --- | --- | --- |
| `queries/<cc>-drawn-<seed>.json` | 1,100 to 1,300 questions per country: addresses, streets, objects and places, with and without a map position, half-typed names, typos, names without their accents, kinds of object, names in Latin letters | drawn at random by `make_queries.py` from the data both engines index, with a seed |
| `queries/at-written.json` | 136 questions as people type them into a map of Austria | written by hand; Tachyon's ranking was tuned on it |
| `queries/at-holdout.json` | 33 more of the same kinds | written by hand after tuning, never tuned on |
| `queries/mixed-drawn-<seed>.json` | about 110 questions in each of 16 countries (United States, Great Britain, France, Italy, Spain, Japan, Poland, the Netherlands, Sweden, Czechia, Switzerland, Brazil, Mexico, Australia, India, South Africa), each with its `cc` | drawn by `make_queries.py` in one pass over the planet's dump |
| `queries/<cc>-view-<seed>.json`, `queries/mixed-view-<seed>.json`, `queries/at-written-view.json`, `queries/at-holdout-view.json` | the sets above, every question with the map view someone would have while typing it: near the answer, on the map at street zoom, the whole country, or a big city in another country | `add_views.py`, with the set's seed |

Drawn sets come in two seeds per country. I looked at the misses of one while building (seed 7) and report the
other (seed 45), which was drawn after the last change to the search and never looked into. A drawn question expects a point: an answer counts when it lies within the set's distance of it, and for
an address when it also names the house number.

Drawing questions from the data measures whether an engine finds what it has, typed the way people type. It does
not measure coverage, and the generator's idea of a typo or of half a name is cruder than a person's.

## Running it

One command starts both engines fresh, times them until their first answer, asks every question and every
keystroke, puts them under load with 1, 8, 32 and 128 clients, reads their memory and CPU, and stops them:

```sh
TACHYON=target/release/tachyon SHARDS=shards/de.idx \
PHOTON_JAR=photon-1.3.0.jar PHOTON_DATA=photon/de \
sh bench/bench.sh de bench/queries/de-drawn-45.json
```

It writes `results/de.json` (quality by kind of question with the mean reciprocal rank, times, load, memory,
answer size, the first 200 misses) and `results/de-setup.json` (start time, size on disk). `run.py` is the part
that asks and judges; it works against any server that speaks Photon's `/api` and can be used alone. The load
comes from `tachyon load`, a small generator in the binary that treats every engine alike.

To draw a new set:

```sh
zstd -dc photon-dump-germany-1.0-latest.jsonl.zst | python3 -I bench/make_queries.py --cc de --seed 99 --n 110 > de-drawn-99.json
```

The mixed sets, both seeds in one pass over the planet (sorted by country, so `grep` keeps Python's share small):

```sh
cc=us,gb,fr,it,es,jp,pl,nl,se,cz,ch,br,mx,au,in,za
zstd -dc photon-dump-planet-1.0-latest.jsonl.zst | LC_ALL=C grep -E "\"country_code\":\"($(echo $cc | tr , '|'))\"|NominatimDumpFile" \
  | python3 -I bench/make_queries.py --cc $cc --seed 7,45 --n 10 --out-dir bench/queries
```

And a map view for every question of a set (the view kinds and how they are drawn are at the top of the script):

```sh
python3 -I bench/add_views.py bench/queries/de-drawn-45.json > bench/queries/de-view-45.json
```

`run.py` sends a question's view as Photon's `lat`, `lon` and `zoom`, reports quality also by kind of view, asks only
some countries of a mixed set with `--cc`, and with `--keys-share 0.25` the keystrokes of a quarter of the questions
(drawn with a fixed seed), for slow runs such as a server under a memory cap. Tachyon names the shards it asked in
the `X-Shards` header; `run.py` reports how many a keystroke took.

## Under realistic load

`load.py` puts one engine at a time under the load of many people typing into a map at once: sessions of
keystrokes with the map's view, mixed like a map of Europe, sent in an open loop (each request at its scheduled
time, its latency counted from then) by `tachyon load --schedule`. The server runs in a systemd scope with a memory
cap and no swap, pinned to its own cores, its files evicted from the page cache first. Phases: a cold start, a
ladder of rates until the engine breaks, a burst, a soak, an update and a restart under load. The docstring at its
top says what each does.

```sh
cargo build --release && mkdir -p /mnt/data/load/bin && cp target/release/tachyon /mnt/data/load/bin/
LOAD_ROOT=/mnt/data TACHYON_DATA=/mnt/data/world \
  python3 -I bench/load.py --engine tachyon --cap 8G --phase csb      # cold start, steps and burst on one server
PHOTON_DATA=/mnt/data/photon/planet PHOTON_JAR=photon-1.3.0.jar JAVA=java LOAD_ROOT=/mnt/data \
  python3 -I bench/load.py --engine photon --cap 8G --phase csb --rates 10,25,50,100,200,500,1000
python3 -I bench/load.py --engine tachyon --cap 8G --phase soak --soak-rate 500
python3 -I bench/load.py --engine tachyon --cap 8G --phase update,restart
python3 -I bench/load_report.py        # the tables, from results/load/
```

Results are small JSON and CSV files in `results/load/` (`<engine>-<cap>-<phase>`). The schedules and the record
of every request stay in `$LOAD_ROOT/load/`: they are large.

## Other engines

`compare.sh ENGINE REGION` asks one engine the sealed questions of a region (answers recorded, counts only) and
puts it under the load ladder with sessions drawn from the region's dev set, in the same scope, cap and CPUs as
everything else. Engines: Tachyon and Photon, Typesense (Germany, from the same Photon dump), Nominatim and Pelias
(Bavaria: Germany did not fit on the disk beside the rest). How each is installed, imported and started, and how
a map's view is sent to it, is in `engines/` (`native.py` writes each engine's own search URL, so the load
generator asks it directly; `adapter.py` puts Photon's API in front of it for `run.py` only). `final.sh` runs the
whole measurement after the steps of 8 December, one heavy part at a time.

## The same answers

`same.py` starts two binaries on the same data and asks both every keystroke of the dev view sets (and a reverse
near every answer); it counts the requests whose status, body or `X-Shards` differ. A step that claims to be
exact must show zero:

```sh
python3 -I bench/same.py --old bin/tachyon-before --new target/release/tachyon --share 0.02
```

## Fairness

- Both engines run on the same machine, one after the other, each with its own process and defaults. Photon is
  1.3.0 with the database GraphHopper publishes for the country (or its own import of the same dump), started
  with `java -jar photon.jar serve` and no tuning.
- Answers are judged as the engines return them. No ranking layer sits in between.
- Tachyon's Austrian shard also holds the address register. Where that matters it is said.
- A public Photon server is never used for timing.

Results are in [docs/benchmark.md](../docs/benchmark.md) and as JSON in `results/`.
