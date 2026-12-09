#!/usr/bin/env python3
"""Whether two binaries give the same answers: every keystroke of the dev view sets asked of both, byte for byte.

  python3 -I bench/same.py --old /path/ortolan-old --new /path/ortolan-new [--data DIR] [--clients 8] [--json out.json]

A step that claims to be exact must give, for the same request and the same index,
the same body and the same `X-Shards` as before. This starts both binaries on the same data, asks both every
request and counts the requests where status, body or `X-Shards` differ (`X-Search-Micros` is a time and always
differs). Accepted at zero.

The requests: every keystroke from the third character of every question of the sets (`--sets`, by default the
dev view sets of every country, seeds 7, 45 and 46), with the question's map view (`lat`, `lon`, `zoom`) and
`limit=10`, as a map sends them; every seventh question also with `lang=en` and `limit=3`, every eleventh without
its view; and a `/reverse` near the answer of every question. `--share` asks only a share of the questions (drawn
with a fixed seed).

`--perturb-new 'limit=9'` adds a parameter to every request sent to the new binary: a control that must show
differences. `--old-args` and `--new-args` are passed to `serve` (a memo's budget, a worker count).

Only the standard library. The servers are started and stopped by this script.
"""
import argparse, http.client, json, os, random, shlex, subprocess, sys, threading, time, urllib.parse, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
DEV = ["at-view-7", "at-view-45", "de-view-7", "de-view-45", "gr-view-7", "gr-view-45", "jp-view-7", "jp-view-46", "mixed-view-7", "mixed-view-45"]


def requests(sets, share, seed=5):
    rng = random.Random(seed)
    out = []
    n = 0
    for name in sets:
        s = json.load(open(f"{HERE}/queries/{name}.json"))
        for q in s["queries"]:
            if share < 1 and rng.random() >= share:
                continue
            n += 1
            view = {}
            if q.get("at") and n % 11:
                view = {"lat": f"{q['at'][1]:.4f}", "lon": f"{q['at'][0]:.4f}"}
                if q.get("zoom") is not None:
                    view["zoom"] = str(q["zoom"])
            extra = {"lang": "en", "limit": "3"} if n % 7 == 0 else {"limit": "10"}
            for k in range(3, len(q["q"]) + 1):
                out.append("/api?" + urllib.parse.urlencode({"q": q["q"][:k], **view, **extra}))
            if q.get("near"):
                lon, lat = q["near"][0] + rng.uniform(-0.001, 0.001), q["near"][1] + rng.uniform(-0.001, 0.001)
                out.append(f"/reverse?lon={lon:.5f}&lat={lat:.5f}&limit={1 + n % 3}")
    return out


def start(binary, data, port, args):
    cmd = [binary, "serve", "--data", data, "--listen", f"127.0.0.1:{port}"] + shlex.split(args or "")
    p = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    t = time.time()
    while time.time() - t < 120:
        if p.poll() is not None:
            sys.exit(f"{binary} stopped with {p.returncode}")
        try:
            if urllib.request.urlopen(f"http://127.0.0.1:{port}/api?q=wien&limit=1", timeout=10).status == 200:
                return p
        except OSError:
            time.sleep(0.05)
    p.kill()
    sys.exit(f"{binary} did not start")


class Conn:
    def __init__(self, port):
        self.port, self.c = port, None

    def get(self, path):
        for attempt in (0, 1):
            try:
                if self.c is None:
                    self.c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=60)
                self.c.request("GET", path)
                r = self.c.getresponse()
                return r.status, r.read(), r.getheader("X-Shards")
            except (http.client.HTTPException, OSError):
                self.c = None
                if attempt:
                    return None, b"", None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--old", required=True)
    ap.add_argument("--new", required=True)
    ap.add_argument("--data", default="./bench-data/world")
    ap.add_argument("--sets", default=",".join(DEV))
    ap.add_argument("--share", type=float, default=1.0)
    ap.add_argument("--clients", type=int, default=8)
    ap.add_argument("--old-args", default="")
    ap.add_argument("--new-args", default="")
    ap.add_argument("--perturb-new", default="", help="a parameter added to every request to the new binary (a control)")
    ap.add_argument("--twice", action="store_true", help="ask every request twice (an answer cache must give the same)")
    ap.add_argument("--json")
    a = ap.parse_args()
    paths = requests(a.sets.split(","), a.share)
    if a.twice:
        paths = paths + paths
    print(f"{len(paths)} requests, {a.clients} clients", flush=True)
    po = start(a.old, a.data, 8871, a.old_args)
    pn = start(a.new, a.data, 8872, a.new_args)
    nxt, lock = [0], threading.Lock()
    diffs, examples, counts = [0], [], {"asked": 0, "body": 0, "shards": 0, "status": 0, "failed": 0}
    t0 = time.time()

    def work():
        co, cn = Conn(8871), Conn(8872)
        while True:
            with lock:
                i = nxt[0]
                nxt[0] += 1
            if i >= len(paths):
                return
            p = paths[i]
            # (put first: a server reads the first of a repeated parameter)
            pn_path = p.replace("?", "?" + a.perturb_new + "&", 1) if a.perturb_new else p
            so, bo, xo = co.get(p)
            sn, bn, xn = cn.get(pn_path)
            with lock:
                counts["asked"] += 1
                if so is None or sn is None:
                    counts["failed"] += 1
                bad = []
                if so != sn:
                    bad.append("status")
                if bo != bn:
                    bad.append("body")
                if xo != xn:
                    bad.append("shards")
                for b in bad:
                    counts[b] += 1
                if bad:
                    diffs[0] += 1
                    if len(examples) < 20:
                        examples.append({"path": p, "what": bad, "old_shards": xo, "new_shards": xn, "old_bytes": len(bo), "new_bytes": len(bn)})

    threads = [threading.Thread(target=work) for _ in range(a.clients)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    took = time.time() - t0
    for p in (po, pn):
        p.terminate()
        p.wait()
    res = {"old": a.old, "new": a.new, "data": a.data, "sets": a.sets, "share": a.share, "old_args": a.old_args, "new_args": a.new_args,
           "perturb_new": a.perturb_new, "requests": len(paths), "different": diffs[0], **{k: v for k, v in counts.items()},
           "seconds": round(took, 1), "examples": examples}
    print(json.dumps({k: v for k, v in res.items() if k != "examples"}))
    for e in examples[:5]:
        print("  differs:", e["what"], e["path"][:120])
    if a.json:
        json.dump(res, open(a.json, "w"), indent=1, ensure_ascii=False)
    sys.exit(1 if diffs[0] else 0)


if __name__ == "__main__":
    main()
