#!/usr/bin/env python3
"""Ask engines that speak Photon's API the same questions and compare them.

  python3 bench/run.py --set bench/queries/at.json --engine ortolan=http://127.0.0.1:8789 \
      --engine photon=http://127.0.0.1:2322 [--keys] [--passes 3] [--pid ortolan=1234] [--json out.json] [--show]

Quality: a question counts as found when one of the first answers matches what the set expects: words that must
be in the answer's name and address (`want`, all of them, or `any`, one of them), the house number the answer
must have (`number`), a point the answer must be near (`near`: lon, lat, kilometres), or several of these. Reported as found first and found in the first three.

Time: every question once cold, then `--passes` times warm, one after the other over one kept connection, measured
at the client. With --keys also every keystroke of every question from the third character on, which is what a
search field sends while someone types (--keys-share: of a share of the questions, drawn with a fixed seed).

A question with `at` is asked with the map's centre (`lon`, `lat`) and, when it has one, its `zoom`, as Photon takes
them. Quality is also reported by the kind of view (`view`, see add_views.py). --cc asks only one country's questions
of a set that holds several.

Memory: with --pid, the resident memory of each engine's process after its run (from /proc).

Sets and hygiene. Every miss is kept for dev sets. A sealed report set is run
with --sealed: the result holds counts per group and, per engine, which questions it found first and in the first
three (by their index, no text), so that two engines can be compared question by question; no miss, no answer
text is stored or printed. With two engines or more the result has the paired difference per group with a 95 %
interval (McNemar on the questions both were asked): "ahead" when the interval excludes zero.

--record DIR stores every engine's answers per set (one line per question); an engine given as
name=replay:DIR judges the answers stored there again without asking (Photon does not change between Ortolan's
steps). Sealed sets are never recorded into the repository.

--reverse: the set is a reverse set (make_reverse.py): each question is a point asked at `/reverse`, judged by what
it expects (house number and street, street, object, town).

Only the standard library. Engines are asked one question at a time: this is never a load test.
"""
import argparse, http.client, json, math, os, random, subprocess, sys, tempfile, time, unicodedata, urllib.parse


def fold(t):
    out = []
    for c in unicodedata.normalize("NFD", str(t).lower()):
        if ord(c) < 0x900 and unicodedata.category(c) == "Mn":
            continue
        if c == "ß":
            out.append("ss")
        elif c.isalnum() or unicodedata.category(c).startswith("M"):
            out.append(c)
        else:
            out.append(" ")
    words = "".join(out).split()
    # "Str." and "Straße" are the same word, joined or apart
    words = ["strasse" if w == "str" else (w[:-3] + "strasse" if w.endswith("str") and len(w) > 5 else w) for w in words]
    return " ".join(words)


def km(a, b):
    lat = math.radians((a[1] + b[1]) / 2)
    return math.hypot((a[0] - b[0]) * 111.32 * math.cos(lat), (a[1] - b[1]) * 110.54)


def answer_text(f):
    p = f.get("properties", {})
    keys = ("name", "street", "housenumber", "postcode", "city", "district", "locality", "county", "state", "country")
    return fold(" ".join(str(p[k]) for k in keys if p.get(k)))


def matches(q, f):
    text = answer_text(f)
    joined = text.replace(" ", "")
    has = lambda w: fold(w) in text or fold(w).replace(" ", "") in joined
    if "want" in q and not all(has(w) for w in q["want"]):
        return False
    if "number" in q:
        # the answer's own house number, compared without spaces and punctuation (any of a list: in Japan the house
        # or block and house; also semicolon-joined numbers like Nominatim's "3;4;5")
        norm = lambda v: "".join(c for c in unicodedata.normalize("NFKC", str(v)).lower() if c.isalnum())
        nums = q["number"] if isinstance(q["number"], list) else [q["number"]]
        want_nums = {norm(n) for n in nums}
        got_raw = str(f.get("properties", {}).get("housenumber", ""))
        got_parts = [norm(got_raw)] + [norm(part) for part in got_raw.split(";") if part.strip()]
        if not any(g in want_nums for g in got_parts):
            return False
    if "any" in q and not any(has(w) for w in q["any"]):
        return False
    if "kind" in q and f.get("properties", {}).get("osm_value") not in q["kind"]:
        return False
    if "near" in q:
        # the point drawn, or any other object the same question describes (`alts`)
        c = f.get("geometry", {}).get("coordinates")
        if not c or all(km(c, p) > q["near"][2] for p in [q["near"][:2]] + q.get("alts", [])):
            return False
    return True


class Engine:
    def __init__(self, name, base):
        self.name = name
        self.replay = None
        self.record = None
        if base.startswith("replay:"):
            self.replay = base[len("replay:"):]
            base = "http://replay"
        u = urllib.parse.urlparse(base)
        self.host, self.port, self.path = u.hostname, u.port or 80, u.path.rstrip("/")
        self.conn = None
        self.bytes = self.asked = 0
        self.shards = []

    def ask(self, text, q, limit=10, lang=None, endpoint="api"):
        if endpoint == "reverse":
            params = {"lon": f"{q['point'][0]:.6f}", "lat": f"{q['point'][1]:.6f}", "limit": str(q.get("limit", 1))}
            if q.get("radius"):
                params["radius"] = str(q["radius"])
        else:
            params = {"q": text, "limit": str(limit)}
            params.update(view_params(q))
        if lang:
            params["lang"] = lang
        url = f"{self.path}/{endpoint}?{urllib.parse.urlencode(params)}"
        for attempt in (0, 1):
            try:
                if self.conn is None:
                    self.conn = http.client.HTTPConnection(self.host, self.port, timeout=30)
                t = time.perf_counter()
                self.conn.request("GET", url)
                r = self.conn.getresponse()
                body = r.read()
                ms = (time.perf_counter() - t) * 1000
                self.bytes += len(body)
                self.asked += 1
                # (Ortolan says which shards it asked; Photon says nothing)
                n = r.getheader("X-Shards")
                if n is not None:
                    self.shards.append(len(n.split(",")))
                if r.status != 200:
                    return [], ms
                return json.loads(body).get("features", []), ms
            except (http.client.HTTPException, OSError):
                self.conn = None
                if attempt:
                    return [], float("nan")


# how the view is sent: "zoom" (centre and zoom, as Photon takes them), "worker" (rounded viewport proxy:
# the view's box rounded to 0.1 degrees, its middle with three decimals, no zoom); BBOX: a filter sent along
VIEW_AS = "zoom"
BBOX = None


def slim(f):
    """What judging needs of an answer: its properties and its point."""
    return {"properties": f.get("properties", {}), "geometry": {"coordinates": f.get("geometry", {}).get("coordinates")}}


class Recorder:
    """Answers per question of one set, stored as JSON lines or read back (`--record`, `replay:`)."""

    def __init__(self, e, set_name, mode):
        path = f"{e.replay or e.record}/{e.name}-{set_name}.jsonl"
        self.mode = mode
        if mode == "read":
            self.rows = [json.loads(l) for l in open(path)]
        else:
            os.makedirs(os.path.dirname(path), exist_ok=True)
            self.f = open(path, "w")

    def put(self, feats):
        self.f.write(json.dumps([slim(f) for f in feats], ensure_ascii=False) + "\n")

    def get(self, i):
        return self.rows[i]


def view_params(q):
    p = {}
    if q.get("at"):
        if VIEW_AS == "worker" and q.get("bounds"):
            w, s, e, n = (round(v, 1) for v in q["bounds"])
            p["lat"], p["lon"] = f"{(s + n) / 2:.3f}", f"{(w + e) / 2:.3f}"
        else:
            p["lon"], p["lat"] = f"{q['at'][0]:.4f}", f"{q['at'][1]:.4f}"
            if q.get("zoom") is not None:
                p["zoom"] = str(q["zoom"])
    if BBOX:
        p["bbox"] = BBOX
    return p


def pct(xs, p):
    s = sorted(x for x in xs if x == x)
    return s[min(len(s) - 1, int(p / 100 * len(s)))] if s else float("nan")


def cpu_seconds(pid):
    try:
        f = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
        return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")
    except (OSError, IndexError, ValueError):
        return None


def under_load(binary, e, pid, paths, clients, seconds):
    """`clients` connections ask the keystrokes for `seconds`; the engine's CPU time is read around it."""
    before = cpu_seconds(pid) if pid else None
    out = subprocess.run([binary, "load", "--at", f"{e.host}:{e.port}", "--paths", paths, "--clients", str(clients), "--seconds", str(seconds)],
                         capture_output=True, text=True)
    r = json.loads(out.stdout)
    after = cpu_seconds(pid) if pid else None
    if before is not None and after is not None and r["requests"]:
        r["cpu_ms_per_request"] = round((after - before) * 1000 / r["requests"], 3)
    return r


def rss(pid):
    out = {}
    try:
        for line in open(f"/proc/{pid}/status"):
            k, _, v = line.partition(":")
            if k in ("VmRSS", "RssAnon", "RssFile", "VmHWM"):
                out[k] = round(int(v.split()[0]) / 1024, 1)
    except OSError:
        pass
    try:
        # page faults that had to read from the disk, since the start
        out["majflt"] = int(open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()[9])
    except (OSError, IndexError, ValueError):
        pass
    return out


def paired(ra, rb, z=1.96):
    """McNemar per group on the questions both engines were asked: the difference in the share found first, with
    a 95 % interval. "ahead" or "behind" when the interval excludes zero, else "level"."""
    groups = {}
    for k in ra.keys() & rb.keys():
        for g in ("all", ra[k][2]):
            x = groups.setdefault(g, [0, 0, 0, 0])
            x[0] += 1
            x[1] += ra[k][0]
            x[2] += rb[k][0]
    out = {}
    for g, (n, a1, b1, _) in groups.items():
        b = sum(1 for k in ra.keys() & rb.keys() if (g == "all" or ra[k][2] == g) and ra[k][0] and not rb[k][0])
        c = sum(1 for k in ra.keys() & rb.keys() if (g == "all" or ra[k][2] == g) and rb[k][0] and not ra[k][0])
        d = (b - c) / n
        se = math.sqrt(max(0.0, b + c - (b - c) ** 2 / n)) / n
        lo, hi = d - z * se, d + z * se
        out[g] = {"n": n, "a": a1, "b": b1, "a_only": b, "b_only": c, "diff": round(d, 4), "lo": round(lo, 4), "hi": round(hi, 4),
                  "verdict": "ahead" if lo > 0 else "behind" if hi < 0 else "level"}
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--set", required=True, action="append")
    ap.add_argument("--engine", required=True, action="append", help="name=http://host:port")
    ap.add_argument("--pid", action="append", default=[], help="name=pid, for its memory after the run")
    ap.add_argument("--passes", type=int, default=3)
    ap.add_argument("--keys", action="store_true")
    ap.add_argument("--lang")
    ap.add_argument("--show", action="store_true")
    ap.add_argument("--misses", type=int, default=0, help="print this many misses per engine")
    ap.add_argument("--load", help="the ortolan binary: also ask the keystrokes with several clients at once")
    ap.add_argument("--clients", default="1,8,32,128")
    ap.add_argument("--seconds", type=float, default=3)
    ap.add_argument("--json")
    ap.add_argument("--cc", help="only the questions of these countries (comma separated) of a set that has several")
    ap.add_argument("--shuffle", type=int, help="ask the questions in an order shuffled with this seed (a set is grouped by country)")
    ap.add_argument("--view-as", choices=("zoom", "worker"), default="zoom", help="send the view as centre and zoom, or as a rounded viewport proxy")
    ap.add_argument("--bbox", help="west,south,east,north sent along with every question (a filter)")
    ap.add_argument("--all-misses", action="store_true", help="keep every miss in the JSON, not the first 200")
    ap.add_argument("--keys-share", type=float, default=1.0, help="ask the keystrokes of this share of the questions, drawn with a seed")
    ap.add_argument("--sealed", action="store_true", help="a sealed report set: counts and per-question right or wrong by index, no text")
    ap.add_argument("--record", help="store every engine's answers per set in this directory (never for sealed sets in the repository)")
    ap.add_argument("--reverse", action="store_true", help="the set is a reverse set: points asked at /reverse")
    a = ap.parse_args()
    if a.sealed and (a.show or a.misses):
        sys.exit("a sealed set is never shown")
    if a.sealed:
        a.keys = False
    queries = []
    for path in a.set:
        s = json.load(open(path))
        for i, q in enumerate(s["queries"]):
            q["set"] = s.get("name", path)
            q["idx"] = i
            if a.cc and q.get("cc", s.get("country")) not in a.cc.split(","):
                continue
            queries.append(q)
    global VIEW_AS, BBOX
    VIEW_AS, BBOX = a.view_as, a.bbox
    if a.shuffle is not None:
        random.Random(a.shuffle).shuffle(queries)
    pids = dict(x.split("=", 1) for x in a.pid)
    report = {}
    paired_right = {}
    for spec in a.engine:
        name, base = spec.split("=", 1)
        e = Engine(name, base)
        e.record = a.record
        groups, views, sets, countries, misses, cold = {}, {}, {}, {}, [], []
        recs = {}
        right = {}
        for q in queries:
            rk = q["set"]
            if (e.replay or e.record) and rk not in recs:
                recs[rk] = Recorder(e, rk, "read" if e.replay else "write")
            if e.replay:
                feats, ms = recs[rk].get(q["idx"]), float("nan")
            else:
                feats, ms = e.ask(q.get("q", ""), q, lang=a.lang, endpoint="reverse" if a.reverse else "api")
                if e.record:
                    recs[rk].put(feats)
            cold.append(ms)
            at = next((i for i, f in enumerate(feats) if matches(q, f)), -1)
            right[(q["set"], q["idx"])] = (at == 0, 0 <= at < 3, q["g"])
            subs = [q["g"] + "/" + q["sub"]] if q.get("sub") else []
            for key, into in [(q["g"], groups), (q.get("view"), views), (q["set"], sets), (q.get("cc"), countries)] + [(k, groups) for k in subs]:
                if key is None:
                    continue
                g = into.setdefault(key, {"n": 0, "top1": 0, "top3": 0, "rr": 0.0})
                g["n"] += 1
                g["top1"] += at == 0
                g["top3"] += 0 <= at < 3
                g["rr"] += 1 / (at + 1) if at >= 0 else 0
            if at != 0 and not a.sealed:
                misses.append({"g": q["g"], "view": q.get("view"), "cc": q.get("cc"), "q": q.get("q", q.get("point")), "at": q.get("at"), "zoom": q.get("zoom"),
                               "rank": at + 1, "got": [answer_text(f) for f in feats[:2]]})
            if a.show:
                print(name, json.dumps(q["q"], ensure_ascii=False), "->", " | ".join(answer_text(f) for f in feats[:3]))
        total = {k: sum(g[k] for name_, g in groups.items() if "/" not in name_) for k in ("n", "top1", "top3", "rr")}
        total["mrr"] = round(total.pop("rr") / total["n"], 4)
        for g in list(groups.values()) + list(views.values()) + list(sets.values()) + list(countries.values()):
            g["mrr"] = round(g.pop("rr") / g["n"], 4)
        warm = [] if (e.replay or a.sealed or a.reverse) else [e.ask(q["q"], q, lang=a.lang)[1] for _ in range(a.passes) for q in queries]
        lat = {"cold": {"p50": pct(cold, 50), "p95": pct(cold, 95), "p99": pct(cold, 99)},
               "warm": {"p50": pct(warm, 50), "p95": pct(warm, 95), "p99": pct(warm, 99)}}
        typed = []
        if a.keys:
            keys = []
            e.shards = []
            pick = random.Random(7)
            for q in queries:
                if a.keys_share < 1 and pick.random() >= a.keys_share:
                    continue
                found = None
                for k in range(3, len(q["q"]) + 1):
                    feats, ms = e.ask(q["q"][:k], q, lang=a.lang)
                    keys.append(ms)
                    if found is None and any(matches(q, f) for f in feats[:3]):
                        found = k
                # how much of the question had to be typed until the answer was among the first three
                typed.append(found / len(q["q"]) if found else None)
            lat["keystrokes"] = {"n": len(keys), "p50": pct(keys, 50), "p95": pct(keys, 95), "p99": pct(keys, 99), "max": max(keys)}
            got = [t for t in typed if t is not None]
            lat["typed_until_found"] = {"found": len(got), "of": len(typed), "median_share": round(pct(got, 50), 3)}
            if e.shards:
                lat["shards_per_keystroke"] = {"mean": round(sum(e.shards) / len(e.shards), 2), "p95": pct(e.shards, 95), "max": max(e.shards)}
        load = []
        if a.load:
            with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as f:
                for q in queries:
                    for k in range(3, len(q["q"]) + 1):
                        p = {"q": q["q"][:k], "limit": "10"}
                        p.update(view_params(q))
                        f.write(f"{e.path}/api?{urllib.parse.urlencode(p)}\n")
            for c in [int(x) for x in a.clients.split(",")]:
                load.append(under_load(a.load, e, pids.get(name), f.name, c, a.seconds))
            os.unlink(f.name)
        mem = rss(pids[name]) if name in pids else {}
        report[name] = {"quality": {"all": total, "groups": groups, "views": views, "sets": sets, "countries": countries}, "latency_ms": lat, "under_load": load, "memory_mb": mem,
                        "answer_bytes": round(e.bytes / max(1, e.asked)), "misses": misses if (a.all_misses or not a.sealed) else []}
        # which questions it found, by index: what the paired comparison needs (and all a sealed set keeps)
        keys = sorted(right)
        report[name]["right"] = {"order": "set, index", "first": "".join("1" if right[k][0] else "0" for k in keys),
                                 "three": "".join("1" if right[k][1] else "0" for k in keys)}
        paired_right[name] = right
        print(f"\n== {name}: found first {total['top1']}/{total['n']}, in the first three {total['top3']}/{total['n']}, MRR {total['mrr']}")
        for k, g in list(groups.items()) + [(f"view {v}", g) for v, g in views.items()] + ([(f"set {v}", g) for v, g in sets.items()] if len(sets) > 1 else []):
            print(f"   {k:12} first {g['top1']:4}/{g['n']:<4} first three {g['top3']:4}/{g['n']}")
        f = lambda x: f"{x:.1f}"
        line = f"   ms: cold p50 {f(lat['cold']['p50'])} p95 {f(lat['cold']['p95'])}; warm p50 {f(lat['warm']['p50'])} p95 {f(lat['warm']['p95'])} p99 {f(lat['warm']['p99'])}"
        if a.keys:
            k = lat["keystrokes"]
            line += f"; per keystroke ({k['n']}) p50 {f(k['p50'])} p95 {f(k['p95'])} p99 {f(k['p99'])} max {f(k['max'])}"
        print(line)
        if mem:
            print(f"   memory: {mem}")
        if typed:
            print(f"   typed until found: {lat['typed_until_found']}")
        if "shards_per_keystroke" in lat:
            print(f"   shards asked per keystroke: {lat['shards_per_keystroke']}")
        for r in load:
            print(f"   {r['clients']:3} clients: {r['per_second']:.0f} a second, p50 {r['ms']['p50']:.1f} p95 {r['ms']['p95']:.1f} p99 {r['ms']['p99']:.1f} max {r['ms']['max']:.1f} ms, "
                  f"{r.get('cpu_ms_per_request', '-')} ms CPU each, {r['errors']} errors, {r['answer_bytes']} bytes an answer")
        for m in misses[: a.misses]:
            print(f"   miss {m['g']}: {m['q']!r} -> #{m['rank'] or 'none'} ({' | '.join(m['got']) or 'nothing'})")
    names = list(paired_right)
    if len(names) >= 2:
        report["paired"] = {}
        for i in range(len(names)):
            for j in range(i + 1, len(names)):
                pr = paired(paired_right[names[i]], paired_right[names[j]])
                report["paired"][f"{names[i]} vs {names[j]}"] = pr
                print(f"\n== paired, {names[i]} against {names[j]} (difference in found first, 95 % interval)")
                for g, r in pr.items():
                    print(f"   {g:16} {r['a']:5} against {r['b']:5} of {r['n']:5}: {r['diff']:+.3f} [{r['lo']:+.3f}, {r['hi']:+.3f}] {r['verdict']}")
    if a.json:
        json.dump(report, open(a.json, "w"), ensure_ascii=False, indent=1)


if __name__ == "__main__":
    main()
