#!/bin/sh
# The quick loop: Tachyon alone, quality only, the dev sets of every benchmark
# country, each against a server with that country's shard, judged beside Photon's recorded answers.
#   ORTOLAN=target/release/ortolan IDX=${LOAD_ROOT:-./bench-data}/idx-world2 PHOTON_REC=<dir> sh bench/quick.sh [seed] [out-dir]
# PHOTON_REC holds Photon's answers (run.py --record); without it Ortolan is judged alone.
set -eu
seed=${1:-8}
out=${2:-${TMPDIR:-/tmp}/quick}
mkdir -p "$out"
ORTOLAN=${ORTOLAN:-target/release/ortolan}
IDX=${IDX:-${LOAD_ROOT:-./bench-data}/idx-world2}
port=8890
for cc in at de gr jp; do
  set_=bench/queries/$cc-view-$seed.json
  [ -f "$set_" ] || continue
  "$ORTOLAN" serve --data "$IDX/$cc.idx" --listen 127.0.0.1:$port 2>/dev/null &
  pid=$!
  for i in $(seq 1 100); do curl -s -m 1 "http://127.0.0.1:$port/health" > /dev/null && break; sleep 0.05; done
  photon=""
  [ -n "${PHOTON_REC:-}" ] && [ -f "$PHOTON_REC/photon-$cc-view-$seed.jsonl" ] && photon="--engine photon=replay:$PHOTON_REC"
  python3 -I bench/run.py --set "$set_" --engine ortolan=http://127.0.0.1:$port $photon --passes 0 --json "$out/$cc.json" | grep -E '^==|^   [a-z]' | head -40
  kill $pid
  port=$((port + 1))
done
