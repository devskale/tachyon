#!/usr/bin/env python3
"""A realistic load test: people typing into a map's search field, many at once, in an open loop.

  python3 -I bench/load.py --engine ortolan --cap 8G --phase cold,steps,burst
  python3 -I bench/load.py --engine photon --cap 12G --phase soak --soak-rate 500
  python3 -I bench/load.py --engine ortolan --cap 8G --phase update

Traffic. A session is one person typing one question of the view sets (`bench/queries/*-view-*.json`, seeds 7 and
45, Japan 7 and 46) into a map: every keystroke from the third character on (as Leaflet's Photon
control send them), 100 to 250 ms apart, each with the map's centre and zoom (`lat`, `lon`, `zoom`) and `limit=10`.
Sessions start at random (a Poisson process) and overlap. Their mix is that of a map of Europe: Austria 35 %,
Germany 30 %, other European countries 23 % (Greece, Great Britain, France, Italy, Spain, Poland, the Netherlands,
Sweden, Czechia, Switzerland, alike), the United States 6 %, Japan 4 %, the rest of the world 2 % (Brazil, Mexico,
Australia, India, South Africa). Questions by kind ("Apotheke" on the map) come with the sets. 3 % of all requests
are `/reverse` at a point near a question's answer, as a map asks when someone taps it.

Open loop. Every request has its time in a schedule and is sent then, whether earlier answers are in or not
(`ortolan load --schedule`). Time is measured from the scheduled time, so waiting for a busy server counts. The
generator holds at most 256 kept connections (like a proxy in front of a server); a request that waited 10 s
without being sent, or an answer that took longer, counts as failed. The same schedule (fixed seed per phase) is
sent to every engine.

Setup. The server runs in its own systemd scope with `MemoryMax` (the cap) and no swap, pinned to `--server-cpus`;
the generator to `--load-cpus`. Before a phase that starts the server, its files are evicted from the page cache
(after `sync`), so what it reads is charged to its own scope. Photon's heap is `-Xmx` = half the cap.

Phases (results in `bench/results/load/<engine>-<cap>-<phase>.json`, per second in `.csv`):

  cold     server started on an evicted cache, 200 a second for 240 s: time to a steady state, the first 60 s
  steps    50, 100, 200, 500, 1000, 2000, 5000 a second, each 30 s warm-up and 60 s measured, until the engine
           breaks (p99 over 1 s or more than 0.1 % failed); then halfway between the last good and the broken step, and
           halfway again, until a step holds
  burst    200 a second, 30 s at 2000, then 200 again: the tail during and how fast it recovers
  soak     --soak-rate for --soak-minutes: memory and latency over time
  update   200 a second while the data changes: Ortolan swaps to a fresh copy of the index by itself (the directory
           link is pointed at it); Photon, which has no update without Nominatim, is restarted
  restart  200 a second, the server stopped and started again at 60 s (both engines)
  update-one  200 a second; at 60 s one shard (Germany) is replaced by a copy with a new inode (Ortolan only)
  warm     no eviction: the server started, 60 s at 200 a second not measured; the phases after it (steps, burst)
           run on the same server. `--phase warm,steps` is the ladder of every performance step.

Options: `--burst-rate` (the burst's rate, by default 2000; a step's burst goes to
twice its measured capacity), `--jitter` (each session's centre moved inside its view and its zoom one step up or
down), `--popular S` (questions drawn with a Zipf weight of exponent S in place of evenly), `--session` (each
request carries its session's number as the parameter `session`, Ortolan only), `--from-set FILE` (sessions drawn
only from the questions of this set, e.g. a Bavarian subset made by engines/subset.py). These make new schedules
(`v2-` names, with a third column, the session; `--from-set` adds the set's name); the old schedules stay. Every window reports the share and latency of
each session's last keystroke. From Ortolan's `/metrics` every sample takes the stage counters, and a step reports
the CPU a request spent in each stage. Every sample also takes the scope's pressure stall counters (cpu.pressure
some, memory.pressure and io.pressure some and full) and the host's /proc/pressure/cpu some: per second in the
CSV (`psi_*`, microseconds stalled in that second), summed over a window in its resources (`psi`).

Other engines (bench/engines/): `typesense` (the binary, Germany; its index in memory: 2.6 to 3.5 GB resident),
`nominatim` and `pelias` (containers, Bavaria; run with `--from-set` and the Bavarian subset). They are sent the
same schedule with every path rewritten into the engine's own search URL (engines/native.py says how the map's
view is sent to each; `/reverse` becomes each engine's reverse, for Typesense a search near the point). The
rewritten schedule is written beside the original (`<schedule>.<engine>.tsv`), so the generator talks to the engine
directly. A container runs with `podman run --cgroups=disabled` from inside the scope, so it is held by the scope's
memory cap and CPUs; the samples sum resident memory and disk reads over every process of the scope (for
Nominatim, Postgres's shared buffers are counted once per process that touched them: read the scope's figures).
`--phase start` starts the server, asks one question, prints every process of the scope with its cgroup and CPUs,
and stops it.
"""
import argparse, bisect, glob, json, urllib.error, math, os, random, resource, signal, subprocess, sys, threading, time, urllib.parse, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "engines"))
sys.dont_write_bytecode = True  # (no __pycache__ in the repository)
import native  # noqa: E402  (bench/engines/native.py: Photon's paths as each engine's own)
# where things are; each can be set in the environment
ROOT = os.environ.get("LOAD_ROOT", "./bench-data")
WORK = os.environ.get("LOAD_WORK", f"{ROOT}/load")  # schedules, records of every request, logs (large: not for the repository)
LOADBIN = os.environ.get("LOAD_GENERATOR", f"{WORK}/bin/ortolan")  # the binary whose `load --schedule` sends
JAVA = os.environ.get("JAVA", "java")
JAR = os.environ.get("PHOTON_JAR", "./photon-1.3.0.jar")

# both are ready when they answer a search
ENGINES = {
    "ortolan": {"data": os.environ.get("ORTOLAN_DATA", f"{ROOT}/idx-world2"), "port": 8795, "ready": "/api?q=wien&limit=1"},
    "photon": {"data": os.environ.get("PHOTON_DATA", f"{ROOT}/photon/planet"), "port": 2395, "ready": "/api?q=wien&limit=1"},
    # (bench/engines/; their data under $LOAD_ROOT/engines/<engine>; ports 8900-8999)
    "typesense": {"data": os.environ.get("TYPESENSE_DATA", f"{ROOT}/engines/typesense/data"), "port": 8908,
                  "ready": native.search("typesense", "berlin", limit=1)},
    "nominatim": {"data": os.environ.get("NOMINATIM_DATA", f"{ROOT}/engines/nominatim/data"), "port": 8930,
                  "ready": native.search("nominatim", "münchen", limit=1)},
    "pelias": {"data": os.environ.get("PELIAS_DATA", f"{ROOT}/engines/pelias/data"), "port": 8950,
               "ready": native.search("pelias", "münchen", limit=1), "ready_body": b'"features":[{'},
}
# engines that are asked in their own words (the schedule's paths rewritten by engines/native.py)
NATIVE = ("typesense", "nominatim", "pelias")
# engines whose processes are containers: memory and reads summed over the scope's processes
CONTAINER = ("nominatim", "pelias")
TYPESENSE = os.environ.get("TYPESENSE_BIN", f"{ROOT}/engines/typesense/bin/typesense-server")

# (group, share of sessions, sets, the countries taken from them); within a group every country is alike
MIX = [
    ("at", 0.35, ["at-view-7", "at-view-45"], None),
    ("de", 0.30, ["de-view-7", "de-view-45"], None),
    ("eu", 0.23, ["gr-view-7", "gr-view-45", "mixed-view-7", "mixed-view-45"], ["gr", "gb", "fr", "it", "es", "pl", "nl", "se", "cz", "ch"]),
    ("us", 0.06, ["mixed-view-7", "mixed-view-45"], ["us"]),
    ("jp", 0.04, ["jp-view-7", "jp-view-46", "mixed-view-7", "mixed-view-45"], ["jp"]),
    ("world", 0.02, ["mixed-view-7", "mixed-view-45"], ["br", "mx", "au", "in", "za"]),
]
REVERSE_SHARE = 0.03
STEPS = [50, 100, 200, 500, 1000, 2000, 5000]


# ---------------------------------------------------------------- traffic

def pool():
    if OPTS.get("from_set"):
        # every session from this one set
        s = json.load(open(OPTS["from_set"]))
        qs = [q for q in s["queries"] if len(q["q"]) >= 3]
        return [("set", 1.0, [qs])]
    out = []
    for group, share, sets, ccs in MIX:
        by_cc = {}
        for name in sets:
            s = json.load(open(f"{HERE}/queries/{name}.json"))
            for q in s["queries"]:
                cc = q.get("cc", s.get("country"))
                if (ccs is None or cc in ccs) and len(q["q"]) >= 3:
                    by_cc.setdefault(cc, []).append(q)
        out.append((group, share, [by_cc[c] for c in sorted(by_cc)]))
    return out


def api_path(q, text, view=None):
    p = {"q": text, "limit": "10"}
    at, zoom = (view or (q.get("at"), q.get("zoom")))
    if at:
        p["lat"], p["lon"] = f"{at[1]:.4f}", f"{at[0]:.4f}"
        if zoom is not None:
            p["zoom"] = str(zoom)
    return "/api?" + urllib.parse.urlencode(p)


# options that change the traffic (set in main); any of them gives the schedules new names
OPTS = {"jitter": False, "popular": 0.0, "from_set": None}


def jittered(rng, q):
    """The session's view: the centre moved inside the window, the zoom one step up or down, or as drawn."""
    at, zoom = q.get("at"), q.get("zoom")
    if not OPTS["jitter"] or not at:
        return at, zoom
    z = zoom if zoom is not None else 10
    z = max(3, min(18, z + rng.choice((-1, 0, 1))))
    dx = 1280 * 360 / (256 * 2 ** z)
    dy = 800 * 360 / (256 * 2 ** z) * math.cos(math.radians(max(-80, min(80, at[1]))))
    return [at[0] + rng.uniform(-0.4, 0.4) * dx, at[1] + rng.uniform(-0.4, 0.4) * dy], z


ZIPF = {}


def zipf_pick(rng, qs):
    """A question drawn with weight 1 / rank^s (the rank a fixed shuffle of the list gives)."""
    key = id(qs)
    if key not in ZIPF:
        order = list(range(len(qs)))
        random.Random(len(qs)).shuffle(order)
        cum, acc = [], 0.0
        for r in range(len(qs)):
            acc += 1 / (r + 1) ** OPTS["popular"]
            cum.append(acc)
        ZIPF[key] = (order, cum)
    order, cum = ZIPF[key]
    return qs[order[min(len(qs) - 1, bisect.bisect_left(cum, rng.random() * cum[-1]))]]


def pick(rng, groups):
    r, acc = rng.random(), 0.0
    for group, share, ccs in groups:
        acc += share
        if r < acc:
            break
    qs = rng.choice(ccs)
    return group, (zipf_pick(rng, qs) if OPTS["popular"] else rng.choice(qs))


def make_schedule(path, rate_at, seconds, seed):
    """Sessions as a Poisson process whose rate follows rate_at(t) (requests a second); writes
    'microseconds<TAB>path<TAB>session', and beside it which requests are the last keystroke of their session."""
    if os.path.exists(path):
        return
    rng = random.Random(seed)
    groups = pool()
    mean_keys = sum(len(pick(random.Random(i), groups)[1]["q"]) - 2 for i in range(20000)) / 20000
    peak = max(rate_at(t) for t in range(int(seconds) + 1))
    events = []
    # searches: sessions started with thinning, so the session rate follows the request rate
    lam = peak * (1 - REVERSE_SHARE) / mean_keys
    t = -8.0
    session = 0
    while True:
        t += rng.expovariate(lam)
        if t >= seconds:
            break
        if rng.random() * peak > rate_at(max(0.0, t)):
            continue
        group, q = pick(rng, groups)
        view = jittered(rng, q)
        session += 1
        tk = t
        mine = []
        complete = True
        for k in range(3, len(q["q"]) + 1):
            if tk >= seconds:
                complete = False
                break
            if tk >= 0:
                mine.append([tk, api_path(q, q["q"][:k], view), group, session, 0])
            tk += rng.uniform(0.100, 0.250)
        # (the last keystroke of a session typed to its end inside the schedule)
        if mine and complete:
            mine[-1][4] = 1
        events.extend(mine)
    # taps on the map: /reverse near an answer
    t = 0.0
    lam = peak * REVERSE_SHARE
    while True:
        t += rng.expovariate(lam)
        if t >= seconds:
            break
        if rng.random() * peak > rate_at(t):
            continue
        group, q = pick(rng, groups)
        pt = q.get("near") or q.get("at")
        if not pt:
            continue
        lon, lat = pt[0] + rng.uniform(-0.002, 0.002), pt[1] + rng.uniform(-0.002, 0.002)
        session += 1
        events.append([t, f"/reverse?lon={lon:.5f}&lat={lat:.5f}&limit=1", "reverse", session, 0])
    events.sort(key=lambda e: e[0])
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path + ".tmp", "w") as f:
        for t, p, _, ses, _ in events:
            f.write(f"{int(t * 1e6)}\t{p}\t{ses}\n")
    with open(path + ".last", "w") as f:
        f.write("".join("1" if e[4] else "0" for e in events))
    os.replace(path + ".tmp", path)
    mix = {}
    for e in events:
        mix[e[2]] = mix.get(e[2], 0) + 1
    json.dump({"requests": len(events), "sessions": session, "mean_keystrokes_a_session": round(mean_keys, 1),
               "share": {g: round(n / len(events), 4) for g, n in sorted(mix.items())}, "options": OPTS},
              open(path + ".json", "w"))


# ---------------------------------------------------------------- the server

def evict(data):
    """Drops the data's pages from the page cache (own files, no root); returns the bytes still cached."""
    subprocess.run(["sync"])
    for d, _, files in os.walk(data):
        for f in files:
            try:
                fd = os.open(os.path.join(d, f), os.O_RDONLY)
            except OSError:
                continue
            try:
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
            finally:
                os.close(fd)
    return cached(data)


def cached(data):
    files = [os.path.join(d, f) for d, _, fs in os.walk(data) for f in fs]
    total = 0
    for i in range(0, len(files), 500):
        out = subprocess.run(["fincore", "--bytes", "--noheadings", "--raw", "--output", "RES"] + files[i:i + 500], capture_output=True, text=True).stdout
        total += sum(int(x) for x in out.split() if x.isdigit())
    return total


class Server:
    def __init__(self, engine, cap, a, data=None, log=None):
        self.engine, self.cap, self.a = engine, cap, a
        e = ENGINES[engine]
        self.port, self.data = e["port"], data or e["data"]
        self.ready_path = e["ready"]
        self.heap = heap_for(cap)
        self.log = log or f"{WORK}/logs/{engine}-{cap}-{time.strftime('%H%M%S')}.log"
        self.p = None

    def command(self):
        if self.engine == "typesense":
            return [TYPESENSE, f"--data-dir={self.data}", f"--api-key={native.TYPESENSE_KEY}", "--api-address=127.0.0.1", f"--api-port={self.port}",
                    "--peering-address=127.0.0.1", f"--peering-port={self.port + 1}"]
        if self.engine in ("nominatim", "pelias"):
            return [os.path.join(HERE, "engines", f"{self.engine}_run.sh"), "serve"]
        if self.engine == "ortolan":
            return [self.a.ortolan, "serve", "--data", self.data, "--listen", f"127.0.0.1:{self.port}"] + [t for x in self.a.serve_args.split() for t in (x.split("=", 1) if x.startswith("--") and "=" in x else [x])]
        return [JAVA, f"-Xmx{self.heap}", f"-Xms{self.heap}", "-jar", JAR, "serve", "-data-dir", self.data, "-listen-port", str(self.port)]

    def start(self):
        busy = subprocess.run(["sh", "-c", f"ss -ltn 'sport = :{self.port}' | tail -n +2"], capture_output=True, text=True).stdout.strip()
        if busy:
            sys.exit(f"port {self.port} is in use")
        unit = f"load-{self.engine}-{self.cap.lower()}-{os.getpid()}-{int(time.time())}"
        cmd = ["systemd-run", "--user", "--scope", "-q", "--unit", unit, "-p", f"MemoryMax={'infinity' if self.cap == 'nocap' else self.cap}",
               "-p", "MemorySwapMax=0", "taskset", "-c", self.a.server_cpus] + self.command()
        t = time.perf_counter()
        os.makedirs(os.path.dirname(self.log), exist_ok=True)
        # (the run scripts of the container engines take their folder: the parent of the data folder)
        env = dict(os.environ, API_PORT=str(self.port), NOM=os.path.dirname(self.data), PEL=os.path.dirname(self.data))
        self.p = subprocess.Popen(cmd, stdout=open(self.log, "a"), stderr=subprocess.STDOUT, start_new_session=True, env=env)
        want = ENGINES[self.engine].get("ready_body")
        while True:
            if self.p.poll() is not None:
                sys.exit(f"{self.engine} stopped with {self.p.returncode}, see {self.log}")
            try:
                r = urllib.request.urlopen(f"http://127.0.0.1:{self.port}{self.ready_path}", timeout=5)
                if r.status == 200 and (not want or want in r.read()):
                    break
            except OSError:
                pass
            if time.perf_counter() - t > 900:
                self.stop()
                sys.exit(f"{self.engine} did not answer within 900 s")
            time.sleep(0.01)
        self.started_in = round(time.perf_counter() - t, 3)
        self.cgroup = "/sys/fs/cgroup" + open(f"/proc/{self.p.pid}/cgroup").read().strip().split("::", 1)[1]
        return self.started_in

    def stop(self):
        if self.p and self.p.poll() is None:
            self.p.send_signal(signal.SIGTERM)
            try:
                self.p.wait(60)
            except subprocess.TimeoutExpired:
                self.p.kill()
                self.p.wait()

    def events(self):
        return read_kv(f"{self.cgroup}/memory.events")


def heap_for(cap):
    return {"8G": "4g", "12G": "6g"}.get(cap, "12g")


def read_kv(path):
    out = {}
    try:
        for line in open(path):
            k, v = line.split()[:2]
            out[k] = int(v)
    except (OSError, ValueError):
        pass
    return out


class Sampler(threading.Thread):
    """Once a second: the scope's memory and CPU, the process's resident memory, page faults and disk reads."""

    def __init__(self, server):
        super().__init__(daemon=True)
        self.s, self.rows, self.halt = server, [], threading.Event()

    def sample(self):
        s, pid = self.s, self.s.p.pid
        m = read_kv(f"{s.cgroup}/memory.stat")
        row = {"t": time.time(), "mem_current": read_kv_one(f"{s.cgroup}/memory.current"), "anon": m.get("anon"), "file": m.get("file"),
               "majflt": m.get("pgmajfault"), "cpu_usec": read_kv(f"{s.cgroup}/cpu.stat").get("usage_usec")}
        pids = scope_pids(s.cgroup) if s.engine in CONTAINER else [pid]
        st = [read_kv_status(p) for p in pids]
        tot = lambda k: sum(x.get(k) or 0 for x in st) if any(k in x for x in st) else None
        row.update(rss=tot("VmRSS"), rss_anon=tot("RssAnon"), rss_file=tot("RssFile"))
        rb = [read_kv_colon(f"/proc/{p}/io").get("read_bytes") for p in pids]
        row["read_bytes"] = sum(x for x in rb if x is not None) if any(x is not None for x in rb) else None
        for res in ("cpu", "memory", "io"):
            for kind, v in read_psi(f"{s.cgroup}/{res}.pressure").items():
                row[f"psi_{PSI_NAME[res]}_{kind}_total"] = v
        row["psi_cpu_host_total"] = read_psi("/proc/pressure/cpu").get("some")
        ev = read_kv(f"{s.cgroup}/memory.events")
        row["mem_max_events"], row["oom_kill"] = ev.get("max"), ev.get("oom_kill")
        if s.engine == "ortolan":
            try:
                try:
                    body = urllib.request.urlopen(f"http://127.0.0.1:{s.port}/health", timeout=1).read()
                except urllib.error.HTTPError as e:
                    # (503 while warming: the body still says how far)
                    body = e.read()
                h = json.loads(body)
                row["reloads"] = h.get("reloads")
                row["ready"] = h.get("ready")
                row["warmed_bytes"] = h.get("warmedBytes")
            except (OSError, ValueError):
                pass
            try:
                row.update(metrics(urllib.request.urlopen(f"http://127.0.0.1:{s.port}/metrics", timeout=1).read().decode()))
            except (OSError, ValueError):
                pass
        return row

    def run(self):
        while not self.halt.is_set():
            try:
                self.rows.append(self.sample())
            except Exception:
                pass
            self.halt.wait(1.0)

    def stop(self):
        self.halt.set()
        self.join()


PSI_NAME = {"cpu": "cpu", "memory": "mem", "io": "io"}
# the per-second columns: the counters' change in that second (microseconds stalled); cpu "full" is not kept
PSI_COLUMNS = ["psi_cpu_some", "psi_mem_some", "psi_mem_full", "psi_io_some", "psi_io_full", "psi_cpu_host"]


def read_psi(path):
    """{'some': total microseconds, 'full': ...} of a pressure file."""
    out = {}
    try:
        for line in open(path):
            kind, *fields = line.split()
            for f in fields:
                if f.startswith("total="):
                    out[kind] = int(f[6:])
    except (OSError, ValueError):
        pass
    return out


def scope_pids(cgroup):
    """Every process of the scope (a container's conmon and processes run in it with --cgroups=disabled)."""
    pids = []
    for f in glob.glob(f"{cgroup}/**/cgroup.procs", recursive=True) or [f"{cgroup}/cgroup.procs"]:
        try:
            pids += [int(x) for x in open(f).read().split()]
        except (OSError, ValueError):
            pass
    return pids


def metrics(text):
    """Tachyon/Ortolan counters that a step reads: requests, and seconds and calls per stage."""
    out = {}
    for line in text.splitlines():
        if line.startswith("#") or " " not in line:
            continue
        k, v = line.rsplit(" ", 1)
        if k in ("tachyon_requests_total", "ortolan_requests_total"):
            out["requests_total"] = float(v)
        elif k.startswith("tachyon_stage_seconds_total{") or k.startswith("ortolan_stage_seconds_total{"):
            out["stage_s_" + k.split('"')[1]] = float(v)
        elif k.startswith("tachyon_stage_calls_total{") or k.startswith("ortolan_stage_calls_total{"):
            out["stage_n_" + k.split('"')[1]] = float(v)
    return out


def read_kv_one(path):
    try:
        return int(open(path).read().split()[0])
    except (OSError, ValueError, IndexError):
        return None


def read_kv_status(pid):
    out = {}
    try:
        for line in open(f"/proc/{pid}/status"):
            k, _, v = line.partition(":")
            if k in ("VmRSS", "RssAnon", "RssFile"):
                out[k] = int(v.split()[0]) * 1024
    except OSError:
        pass
    return out


def read_kv_colon(path):
    out = {}
    try:
        for line in open(path):
            k, _, v = line.partition(":")
            out[k.strip()] = int(v)
    except (OSError, ValueError):
        pass
    return out


# ---------------------------------------------------------------- one run

def drive(server, sched, name, a, during=None):
    """Sends a schedule to the running server while sampling it. Returns (records, samples, generator info)."""
    out = f"{WORK}/records/{name}.tsv"
    os.makedirs(os.path.dirname(out), exist_ok=True)
    if server.engine in NATIVE:
        sched = native_schedule(sched, server.engine)
    sampler = Sampler(server)
    sampler.start()
    t0 = time.time()
    ru0 = resource.getrusage(resource.RUSAGE_CHILDREN)
    cmd = ["taskset", "-c", a.load_cpus, LOADBIN, "load", "--at", f"127.0.0.1:{server.port}", "--schedule", sched, "--out", out,
           "--connections", str(a.connections), "--give-up-ms", "10000"]
    if a.session and server.engine == "ortolan":
        cmd.append("--session")
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    if during:
        during(t0)
    stdout, stderr = p.communicate()
    sampler.stop()
    ru = resource.getrusage(resource.RUSAGE_CHILDREN)
    gen = {"summary": json.loads(stdout.strip().splitlines()[-1]) if stdout.strip() else None, "stderr": stderr.strip()[-500:],
           "cpu_seconds": round(ru.ru_utime + ru.ru_stime - ru0.ru_utime - ru0.ru_stime, 1)}
    try:
        last = open(sched + ".last").read()
    except OSError:
        last = ""
    recs = []
    for line in open(out):
        i, sch, rel, sent, done, status, nbytes = line.split("\t")
        i = int(i)
        recs.append((int(sch), int(rel), int(sent), int(done), int(status), int(nbytes), i < len(last) and last[i] == "1"))
    for row in sampler.rows:
        row["t"] = round(row["t"] - t0, 2)
    return recs, sampler.rows, gen


def native_schedule(sched, engine):
    """The schedule with every path in the engine's own words (engines/native.py), beside it; times, sessions and
    which request is a session's last keystroke stay as they are."""
    out = f"{sched}.{engine}.tsv"
    if not os.path.exists(out) or os.path.getmtime(out) < os.path.getmtime(sched):
        with open(sched) as f, open(out + ".tmp", "w") as g:
            for line in f:
                cols = line.rstrip("\n").split("\t")
                cols[1] = native.rewrite(engine, cols[1])
                g.write("\t".join(cols) + "\n")
        os.replace(out + ".tmp", out)
    if os.path.exists(sched + ".last"):
        with open(sched + ".last") as f, open(out + ".last", "w") as g:
            g.write(f.read())
    return out


def pct(xs, p):
    if not xs:
        return None
    return xs[min(len(xs) - 1, int(p / 100 * len(xs)))]


def window(recs, a, b):
    """Requests scheduled in [a, b) seconds: latency from the scheduled time over answered ones, failures apart."""
    sel = [r for r in recs if a * 1e6 <= r[0] < b * 1e6]
    ok = sorted((r[3] - r[0]) / 1000 for r in sel if r[4] == 200)
    service = sorted((r[3] - r[2]) / 1000 for r in sel if r[4] == 200)
    qwait = sorted((r[2] - r[1]) / 1000 for r in sel if r[4] == 200)
    lag = sorted((r[1] - r[0]) / 1000 for r in sel)
    n = len(sel)
    failed = sum(1 for r in sel if r[4] == 0)
    gave_up = sum(1 for r in sel if r[4] == 1)
    other = sum(1 for r in sel if r[4] not in (0, 1, 200))
    bad = failed + gave_up + other
    codes = {}
    for r in sel:
        if r[4] not in (0, 1, 200):
            codes[str(r[4])] = codes.get(str(r[4]), 0) + 1
    r2 = lambda v: None if v is None else round(v, 2)
    lastk = [r for r in sel if len(r) > 6 and r[6]]
    last_ok = sorted((r[3] - r[0]) / 1000 for r in lastk if r[4] == 200)
    return {"requests": n, "per_second": round(n / max(1e-9, b - a), 1), "answered": len(ok),
            "last_keystroke": {"sessions": len(lastk), "answered_share": round(len(last_ok) / len(lastk), 4) if lastk else None,
                               "p50": r2(pct(last_ok, 50)), "p95": r2(pct(last_ok, 95)), "p99": r2(pct(last_ok, 99))},
            "failed": failed, "gave_up": gave_up, "other_status": other, "status_codes": codes, "error_share": round(bad / n, 5) if n else None,
            "ms": {k: r2(pct(ok, p)) for k, p in (("p50", 50), ("p95", 95), ("p99", 99), ("p999", 99.9))} | {"max": r2(ok[-1] if ok else None)},
            "service_ms": {"p50": r2(pct(service, 50)), "p99": r2(pct(service, 99))},
            "queue_wait_ms": {"p50": r2(pct(qwait, 50)), "p99": r2(pct(qwait, 99)), "max": r2(qwait[-1] if qwait else None)},
            "dispatch_lag_ms": {"p99": r2(pct(lag, 99)), "max": r2(lag[-1] if lag else None)},
            "empty_share": round(sum(1 for r in sel if r[4] == 200 and r[5] < 100) / max(1, len(ok)), 4),
            "answer_bytes": round(sum(r[5] for r in sel if r[4] == 200) / max(1, len(ok)))}


def resources(rows, a, b):
    """The server's resources between seconds a and b of a run, from the samples."""
    sel = [r for r in rows if a <= r["t"] <= b]
    if len(sel) < 2:
        return {}
    f, l = sel[0], sel[-1]
    dt = l["t"] - f["t"]
    d = lambda k: (l.get(k) or 0) - (f.get(k) or 0)
    mb = lambda v: None if v is None else round(v / 2**20)
    stages = {}
    reqs = d("requests_total")
    if reqs > 0:
        cpu = d("cpu_usec") / 1e3
        stages["cpu_ms_per_request"] = round(cpu / reqs, 3)
        for k in l:
            if k.startswith("stage_s_"):
                stages[k[8:] + "_ms_per_request"] = round(d(k) * 1e3 / reqs, 4)
            elif k.startswith("stage_n_"):
                stages[k[8:] + "_calls_per_request"] = round(d(k) / reqs, 3)
        # (the memo's "seconds" count its hits, a nanosecond each)
        for m in ("memo_word", "memo_last"):
            if d(f"stage_n_{m}") > 0:
                stages[f"{m}_hit_share"] = round(d(f"stage_s_{m}") * 1e9 / d(f"stage_n_{m}"), 4)
    return {"cpu_cores": round(d("cpu_usec") / 1e6 / dt, 2), "major_faults_per_s": round(d("majflt") / dt, 1), "stages": stages,
            "disk_read_mb_s": round(d("read_bytes") / dt / 2**20, 1), "rss_mb_end": mb(l.get("rss")), "rss_mb_max": mb(max(r.get("rss") or 0 for r in sel)),
            "rss_anon_mb_end": mb(l.get("rss_anon")), "cgroup_mb_end": mb(l.get("mem_current")), "cgroup_anon_mb_end": mb(l.get("anon")),
            "cgroup_file_mb_end": mb(l.get("file")), "cap_hits": d("mem_max_events"), "oom_kills": l.get("oom_kill"),
            "psi": {c: d(f"{c}_total") for c in PSI_COLUMNS if l.get(f"{c}_total") is not None}}


def per_second(recs, rows, seconds):
    out = []
    by = {}
    for r in recs:
        by.setdefault(int(r[0] // 1_000_000), []).append(r)
    rows_by = {int(r["t"]): r for r in rows}
    prev = None
    last_psi = {}
    for s in range(int(seconds)):
        sel = by.get(s, [])
        ok = sorted((r[3] - r[0]) / 1000 for r in sel if r[4] == 200)
        row = {"s": s, "requests": len(sel), "failed": sum(1 for r in sel if r[4] != 200),
               "p50": round(pct(ok, 50), 1) if ok else "", "p95": round(pct(ok, 95), 1) if ok else "", "p99": round(pct(ok, 99), 1) if ok else "",
               "max": round(ok[-1], 1) if ok else ""}
        smp = rows_by.get(s)
        if smp:
            row.update(cgroup_mb=round((smp.get("mem_current") or 0) / 2**20), anon_mb=round((smp.get("anon") or 0) / 2**20),
                       rss_mb=round((smp.get("rss") or 0) / 2**20), majflt=smp.get("majflt"), read_mb=round((smp.get("read_bytes") or 0) / 2**20),
                       cpu_s=round((smp.get("cpu_usec") or 0) / 1e6, 1), reloads=smp.get("reloads", ""))
            for c in PSI_COLUMNS:
                v = smp.get(f"{c}_total")
                row[c] = "" if v is None or c not in last_psi else v - last_psi[c]
                if v is not None:
                    last_psi[c] = v
        out.append(row)
    return out


def write_csv(path, rows):
    if not rows:
        return
    keys = list(dict.fromkeys(k for r in rows for k in r))
    with open(path, "w") as f:
        f.write(",".join(keys) + "\n")
        for r in rows:
            f.write(",".join(str(r.get(k, "")) for k in keys) + "\n")


def stamp(a, server, extra=None):
    git = subprocess.run(["git", "-C", os.path.dirname(HERE), "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
    dl = subprocess.run(["pgrep", "-f", "fetch-photon-planet"], capture_output=True).returncode == 0
    s = {"date": time.strftime("%Y-%m-%d %H:%M"), "engine": server.engine, "cap": server.cap, "server_cpus": a.server_cpus, "load_cpus": a.load_cpus,
         "connections": a.connections, "git": git, "photon_download_running": dl, "data": server.data, "loadavg": os.getloadavg(),
         "binary": a.ortolan if server.engine == "ortolan" else JAR if server.engine == "photon" else ENGINE_BINARY.get(server.engine), "options": dict(OPTS, session=a.session, burst_rate=a.burst_rate)}
    if server.engine == "photon":
        s["heap"] = server.heap
    if extra:
        s.update(extra)
    return s


# what each other engine runs (bench/engines/README in the report; images pinned by digest in the run scripts)
ENGINE_BINARY = {"typesense": TYPESENSE + " (30.2)", "nominatim": "mediagis/nominatim:5.3 (Nominatim 5.3.3), engines/nominatim_run.sh",
                 "pelias": "pelias/* images, engines/pelias_run.sh"}


def save(a, name, result, csv=None):
    if a.tag:
        name = f"{name}-{a.tag}"
    os.makedirs(a.results, exist_ok=True)
    json.dump(result, open(f"{a.results}/{name}.json", "w"), indent=1)
    if csv:
        write_csv(f"{a.results}/{name}.csv", csv)
    print(f"-- {name} written", flush=True)


def sched_path(name):
    """New schedules (with sessions) are called v2-<name>, with the traffic options in the name."""
    tag = "v2-" + ("jitter-" if OPTS["jitter"] else "") + (f"zipf{OPTS['popular']:g}-" if OPTS["popular"] else "")
    if OPTS.get("from_set"):
        tag += "set-" + os.path.basename(OPTS["from_set"]).removesuffix(".json") + "-"
    return f"{WORK}/sched/{tag}{name}.tsv"


def broken(w):
    return w["ms"]["p99"] is None or w["ms"]["p99"] > 1000 or (w["error_share"] or 0) > 0.001


# ---------------------------------------------------------------- phases

def phase_cold(a, engine, cap):
    s = Server(engine, cap, a)
    left = evict(s.data)
    started = s.start()
    sp = sched_path("cold-200")
    make_schedule(sp, lambda t: 200, 240, seed=11)
    recs, rows, gen = drive(s, sp, f"{engine}-{cap}-cold", a)
    ev = s.events()
    s.stop()
    secs = per_second(recs, rows, 240)
    # steady: the first second from which the 10 s rolling p95 stays within 1.5 times that of the last 60 s
    final = window(recs, 180, 240)["ms"]["p95"] or 0
    roll = [window(recs, t, t + 10)["ms"]["p95"] or 1e9 for t in range(0, 231)]
    steady = next((t for t in range(len(roll)) if all(v <= max(1.5 * final, final + 2) for v in roll[t:])), None)
    ready = next((r["t"] for r in rows if r.get("ready")), None)
    res = {"setup": stamp(a, s, {"cached_bytes_at_start": left, "seconds_to_first_answer": started}), "generator": gen,
           "seconds_to_ready": ready, "first_10s_after_ready": window(recs, ready, ready + 10) if ready is not None else None,
           "first_10s": window(recs, 0, 10), "first_60s": window(recs, 0, 60), "60_to_120s": window(recs, 60, 120), "last_60s": window(recs, 180, 240),
           "seconds_to_steady": steady, "resources_first_60s": resources(rows, 0, 60), "resources_last_60s": resources(rows, 180, 240), "memory_events": ev}
    save(a, f"{engine}-{cap}-cold", res, secs)
    return res


def phase_steps(a, engine, cap, server=None):
    s = server or Server(engine, cap, a)
    if not server:
        left = evict(s.data)
        s.start()
    out = {"setup": stamp(a, s), "steps": []}
    rates = list(a.rates)
    last_good = None
    i = 0
    while i < len(rates):
        rate = rates[i]
        sp = sched_path(f"step-{rate}")
        make_schedule(sp, lambda t, r=rate: r, 90, seed=100 + rate)
        recs, rows, gen = drive(s, sp, f"{engine}-{cap}-step-{rate}", a)
        w = window(recs, 30, 90)
        step = {"rate": rate, **w, "resources": resources(rows, 30, 90), "generator": gen}
        out["steps"].append(step)
        print(f"   {engine} {cap} {rate}/s: p50 {w['ms']['p50']} p95 {w['ms']['p95']} p99 {w['ms']['p99']} max {w['ms']['max']} ms, errors {w['error_share']}, "
              f"cpu {step['resources'].get('cpu_cores')}", flush=True)
        save(a, f"{engine}-{cap}-steps", out | {"memory_events": s.events()})
        if s.p.poll() is not None:
            out["server_exited"] = s.p.returncode
            break
        if broken(w):
            out["broke_at"] = rate
            if last_good and rate not in a.refined:
                mid = (last_good + rate) // 2
                a.refined.add(rate)
                rates = rates[:i + 1] + [mid]
                i += 1
                continue
            break
        last_good = rate
        if s.p.poll() is not None:
            break
        i += 1
    out["memory_events"] = s.events()
    if s.p.poll() is not None:
        out["server_exited"] = s.p.returncode
    out["capacity_last_good"] = max((x["rate"] for x in out["steps"] if not broken(x)), default=None)
    save(a, f"{engine}-{cap}-steps", out)
    if not server:
        s.stop()
    return out


def phase_burst(a, engine, cap, server=None):
    s = server or Server(engine, cap, a)
    if not server:
        evict(s.data)
        s.start()
    sp = sched_path("burst" if a.burst_rate == 2000 else f"burst-{a.burst_rate}")
    make_schedule(sp, lambda t: a.burst_rate if 60 <= t < 90 else 200, 210, seed=21)
    recs, rows, gen = drive(s, sp, f"{engine}-{cap}-burst", a)
    secs = per_second(recs, rows, 210)
    base = window(recs, 30, 60)
    ok_p99 = max(100.0, 1.5 * (base["ms"]["p99"] or 0))
    rec = next((t for t in range(90, 200) if all(r["p99"] != "" and r["p99"] <= ok_p99 and r["failed"] == 0 for r in secs[t:t + 10])), None)
    res = {"setup": stamp(a, s), "generator": gen, "before": base, "burst": window(recs, 60, 90), "first_10s_after": window(recs, 90, 100),
           "10_to_30s_after": window(recs, 100, 120), "30_to_120s_after": window(recs, 120, 210),
           "recovered_s_after_burst": None if rec is None else rec - 90, "recovered_when": f"per second p99 under {ok_p99:.0f} ms and no failure for 10 s",
           "resources_burst": resources(rows, 60, 90), "resources_after": resources(rows, 90, 210), "memory_events": s.events()}
    save(a, f"{engine}-{cap}-burst", res, secs)
    if not server:
        s.stop()
    return res


def phase_soak(a, engine, cap):
    s = Server(engine, cap, a)
    evict(s.data)
    s.start()
    secs = a.soak_minutes * 60
    rate = a.soak_rate
    sp = sched_path(f"soak-{rate}-{a.soak_minutes}m")
    make_schedule(sp, lambda t: rate, secs, seed=31)
    recs, rows, gen = drive(s, sp, f"{engine}-{cap}-soak", a)
    ev = s.events()
    s.stop()
    minutes = []
    for m in range(a.soak_minutes):
        w = window(recs, m * 60, m * 60 + 60)
        r = resources(rows, m * 60, m * 60 + 60)
        minutes.append({"minute": m + 1, "requests": w["requests"], "errors": w["requests"] - w["answered"], "p50": w["ms"]["p50"], "p95": w["ms"]["p95"],
                        "p99": w["ms"]["p99"], "max": w["ms"]["max"], "cpu_cores": r.get("cpu_cores"), "rss_mb": r.get("rss_mb_end"),
                        "rss_anon_mb": r.get("rss_anon_mb_end"), "cgroup_mb": r.get("cgroup_mb_end"), "cgroup_anon_mb": r.get("cgroup_anon_mb_end"),
                        "major_faults_per_s": r.get("major_faults_per_s"), "disk_read_mb_s": r.get("disk_read_mb_s")})
    res = {"setup": stamp(a, s, {"rate": rate, "minutes": a.soak_minutes}), "generator": gen, "all": window(recs, 0, secs),
           "first_10min": window(recs, 0, 600), "last_10min": window(recs, secs - 600, secs), "memory_events": ev}
    save(a, f"{engine}-{cap}-soak", res, minutes)
    return res


def phase_update(a, engine, cap, restart=False, one=False):
    """200 a second for 240 s; at 60 s the data changes (Ortolan: the link to a fresh copy, or with `one` Germany's
    shard replaced by a copy with its own inode) or the server restarts."""
    live = f"{WORK}/live"
    data = ENGINES[engine]["data"]
    one_dir = f"{WORK}/live-one"
    if one:
        if engine != "ortolan":
            sys.exit("update-one is for Ortolan")
        # a directory of links to the shards; Germany's link is pointed at the copy at 60 s
        os.makedirs(one_dir, exist_ok=True)
        for f in os.listdir(one_dir):
            os.remove(os.path.join(one_dir, f))
        for f in sorted(os.listdir(data)):
            if f.endswith(".idx"):
                os.symlink(os.path.join(data, f), os.path.join(one_dir, f))
        evict(os.path.dirname(os.environ.get("UPDATE_COPY", f"{WORK}/idx-world2-copy/de.idx")))
        s = Server(engine, cap, a, data=one_dir)
    elif engine == "ortolan" and not restart:
        copy = f"{WORK}/idx-world2-copy"
        if not os.path.isdir(copy):
            sys.exit(f"make the copy first: cp -r {data} {copy}")
        if os.path.lexists(live):
            os.remove(live)
        os.symlink(data, live)
        evict(copy)
        s = Server(engine, cap, a, data=live)
    else:
        s = Server(engine, cap, a)
    evict(s.data if engine != "ortolan" or restart else data) if not one else evict(data)
    s.start()
    # a minute of warm-up at the same rate before the run itself
    sp0 = sched_path("cold-200")
    make_schedule(sp0, lambda t: 200, 240, seed=11)
    drive(s, sp0, f"{engine}-{cap}-update-warm", a)
    sp = sched_path("update-200")
    make_schedule(sp, lambda t: 200, 240, seed=41)
    marks = {}

    def change(t0):
        time.sleep(max(0, t0 + 60 - time.time()))
        marks["changed_at"] = round(time.time() - t0, 2)
        if restart or engine == "photon":
            s.stop()
            marks["stopped_at"] = round(time.time() - t0, 2)
            s.p = None
            marks["started_in"] = s.start()
            marks["answering_at"] = round(time.time() - t0, 2)
        elif one:
            tmp = f"{one_dir}/de.idx.new"
            os.symlink(os.environ.get("UPDATE_COPY", f"{WORK}/idx-world2-copy/de.idx"), tmp)
            os.replace(tmp, f"{one_dir}/de.idx")
        else:
            tmp = live + ".new"
            os.symlink(f"{WORK}/idx-world2-copy", tmp)
            os.replace(tmp, live)

    what = "restart" if restart else "update-one" if one else "update"
    recs, rows, gen = drive(s, sp, f"{engine}-{cap}-{what}", a, during=change)
    ev = s.events()
    s.stop()
    secs = per_second(recs, rows, 240)
    swapped = next((r["s"] for r in secs if r.get("reloads") not in ("", None, 0)), None)
    name = f"{engine}-{cap}-{what}"
    res = {"setup": stamp(a, s), "generator": gen, "marks": marks, "reload_seen_at_s": swapped, "before": window(recs, 0, 60),
           "change_to_end": window(recs, 60, 240), "all": window(recs, 0, 240), "memory_events": ev}
    if swapped is not None:
        res["10s_around_swap"] = window(recs, swapped - 5, swapped + 5)
        res["30s_after_swap"] = window(recs, swapped, swapped + 30)
    save(a, name, res, secs)
    return res


def phase_shake(a):
    """The generator alone: 5000 a second against Ortolan's /health, to see what it can send."""
    s = Server("ortolan", "nocap", a)
    s.start()
    sp = sched_path("shake-5000")
    if not os.path.exists(sp):
        with open(sp, "w") as f:
            for i in range(5000 * 30):
                f.write(f"{i * 200}\t/health\n")
    recs, rows, gen = drive(s, sp, "shake", a)
    s.stop()
    res = {"generator": gen, "window": window(recs, 0, 30)}
    print(json.dumps(res, indent=1))
    return res


def phase_start(a, engine, cap):
    """Starts the server in its scope, asks one question, shows where its processes run, stops it."""
    s = Server(engine, cap, a)
    started = s.start()
    body = urllib.request.urlopen(f"http://127.0.0.1:{s.port}{s.ready_path}", timeout=30).read()
    print(f"   {engine}: answered in {started} s; {len(body)} bytes for {s.ready_path[:80]}", flush=True)
    print(f"   scope {s.cgroup}: memory.max {read_kv_one(s.cgroup + '/memory.max') or open(s.cgroup + '/memory.max').read().strip()}, "
          f"swap.max {open(s.cgroup + '/memory.swap.max').read().strip()}", flush=True)
    for pid in scope_pids(s.cgroup):
        try:
            name = open(f"/proc/{pid}/comm").read().strip()
            cg = open(f"/proc/{pid}/cgroup").read().strip().split("::", 1)[1]
            cpus = sorted(os.sched_getaffinity(pid))
            rss = read_kv_status(pid).get("VmRSS")
        except OSError:
            continue
        span = f"{cpus[0]}-{cpus[-1]}" if cpus == list(range(cpus[0], cpus[-1] + 1)) else ",".join(map(str, cpus))
        print(f"   pid {pid} {name:16} cpus {span:8} rss {(rss or 0) >> 20} MB  {cg}", flush=True)
    s.stop()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--engine", choices=list(ENGINES))
    ap.add_argument("--cap", default="nocap", help="8G, 12G or nocap")
    ap.add_argument("--phase", default="cold,steps,burst")
    ap.add_argument("--rates", default=",".join(map(str, STEPS)))
    ap.add_argument("--soak-rate", type=int, default=500)
    ap.add_argument("--soak-minutes", type=int, default=60)
    ap.add_argument("--server-cpus", default="0-7")
    ap.add_argument("--load-cpus", default="16-23")
    ap.add_argument("--connections", type=int, default=256)
    ap.add_argument("--ortolan", default=f"{WORK}/bin/ortolan")
    ap.add_argument("--results", default=f"{HERE}/results/load")
    ap.add_argument("--serve-args", default="", help="more arguments for ortolan serve (--no-warm, --workers 8)")
    ap.add_argument("--tag", default="", help="added to the names of the result files (a run's number, a step)")
    ap.add_argument("--burst-rate", type=int, default=2000, help="requests a second during the burst")
    ap.add_argument("--jitter", action="store_true", help="each session's centre moved inside its view, zoom one step up or down")
    ap.add_argument("--popular", type=float, default=0.0, help="questions drawn with this Zipf exponent in place of evenly")
    ap.add_argument("--session", action="store_true", help="send each request's session as the parameter session (Ortolan only)")
    ap.add_argument("--from-set", help="draw every session from this set file only (e.g. a Bavarian subset); new schedule names")
    ap.add_argument("--evict", action="store_true", help="evict data from the page cache even before --phase warm so MemoryMax binds")
    a = ap.parse_args()
    a.rates = [int(x) for x in a.rates.split(",")]
    a.refined = set()
    OPTS["jitter"], OPTS["popular"] = a.jitter, a.popular
    OPTS["from_set"] = os.path.abspath(a.from_set) if a.from_set else None
    phases = a.phase.split(",")
    if phases[0] == "warm":
        # the ladder of a step: 60 s at 200 a second not measured, then steps and burst on this server
        s = Server(a.engine, a.cap, a)
        if a.evict:
            evict(s.data)
        s.start()
        sp = sched_path("warm-200")
        make_schedule(sp, lambda t: 200, 60, seed=12)
        print(f"== {a.engine} {a.cap} warm {time.strftime('%H:%M:%S')}", flush=True)
        drive(s, sp, f"{a.engine}-{a.cap}-warm", a)
        for ph in phases[1:]:
            print(f"== {a.engine} {a.cap} {ph} (warm server) {time.strftime('%H:%M:%S')}", flush=True)
            if ph == "steps":
                phase_steps(a, a.engine, a.cap, server=s)
            elif ph == "burst":
                r = phase_burst(a, a.engine, a.cap, server=s)
                print(f"   burst {r['burst']['ms']} errors {r['burst']['error_share']}; recovered after {r['recovered_s_after_burst']} s", flush=True)
            else:
                sys.exit(f"after warm: steps or burst, not {ph}")
        s.stop()
        return
    for ph in phases:
        print(f"== {a.engine} {a.cap} {ph} {time.strftime('%H:%M:%S')}", flush=True)
        if ph == "shake":
            phase_shake(a)
        elif ph == "start":
            phase_start(a, a.engine, a.cap)
        elif ph == "cold":
            r = phase_cold(a, a.engine, a.cap)
            print(f"   first 60 s: {r['first_60s']['ms']}, steady after {r['seconds_to_steady']} s, last 60 s {r['last_60s']['ms']}", flush=True)
        elif ph == "steps":
            phase_steps(a, a.engine, a.cap)
        elif ph == "burst":
            r = phase_burst(a, a.engine, a.cap)
            print(f"   burst {r['burst']['ms']} errors {r['burst']['error_share']}; recovered after {r['recovered_s_after_burst']} s", flush=True)
        elif ph == "csb":
            # cold, steps and burst on one server: started on an evicted cache
            s = Server(a.engine, a.cap, a)
            left = evict(s.data)
            started = s.start()
            sp = sched_path("cold-200")
            make_schedule(sp, lambda t: 200, 240, seed=11)
            recs, rows, gen = drive(s, sp, f"{a.engine}-{a.cap}-cold", a)
            secs = per_second(recs, rows, 240)
            final = window(recs, 180, 240)["ms"]["p95"] or 0
            roll = [window(recs, t, t + 10)["ms"]["p95"] or 1e9 for t in range(0, 231)]
            steady = next((t for t in range(len(roll)) if all(v <= max(1.5 * final, final + 2) for v in roll[t:])), None)
            ready = next((r["t"] for r in rows if r.get("ready")), None)
            res = {"setup": stamp(a, s, {"cached_bytes_at_start": left, "seconds_to_first_answer": started}), "generator": gen,
                   "seconds_to_ready": ready, "first_10s_after_ready": window(recs, ready, ready + 10) if ready is not None else None,
                   "first_10s": window(recs, 0, 10), "first_60s": window(recs, 0, 60), "60_to_120s": window(recs, 60, 120),
                   "last_60s": window(recs, 180, 240), "seconds_to_steady": steady, "resources_first_60s": resources(rows, 0, 60),
                   "resources_last_60s": resources(rows, 180, 240), "memory_events": s.events()}
            save(a, f"{a.engine}-{a.cap}-cold", res, secs)
            print(f"   cold: started in {started} s with {left >> 20} MB cached; first 60 s {res['first_60s']['ms']} errors {res['first_60s']['error_share']}; "
                  f"steady after {steady} s; last 60 s {res['last_60s']['ms']}", flush=True)
            phase_steps(a, a.engine, a.cap, server=s)
            if s.p.poll() is None:
                r = phase_burst(a, a.engine, a.cap, server=s)
                print(f"   burst {r['burst']['ms']} errors {r['burst']['error_share']}; recovered after {r['recovered_s_after_burst']} s", flush=True)
            s.stop()
        elif ph == "soak":
            r = phase_soak(a, a.engine, a.cap)
            print(f"   soak: first 10 min {r['first_10min']['ms']}, last 10 min {r['last_10min']['ms']}, errors {r['all']['error_share']}", flush=True)
        elif ph in ("update", "restart", "update-one"):
            r = phase_update(a, a.engine, a.cap, restart=ph == "restart", one=ph == "update-one")
            print(f"   {ph}: {r['marks']} reload at {r['reload_seen_at_s']} s; after the change {r['change_to_end']['ms']}, "
                  f"failed {r['change_to_end']['requests'] - r['change_to_end']['answered']}", flush=True)


if __name__ == "__main__":
    main()
