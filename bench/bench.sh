#!/bin/sh
# One country, both engines, everything measured, with one command:
#
#   TACHYON=target/release/tachyon SHARDS=shards/de.idx \
#   PHOTON_JAR=photon-1.3.0.jar PHOTON_DATA=photon/de \
#   sh bench/bench.sh de bench/queries/de-drawn-45.json
#
# SHARDS is a shard or a directory of shards, PHOTON_DATA the directory that holds Photon's photon_data.
# Optional: JAVA (default java), BASELINE_URL and BASELINE_PID for a third engine that is already running,
# CLIENTS (default 1,8,32,128), LOAD_SECONDS (default 3 per step).
#
# Each engine is started fresh, timed until its first answer, asked every question and every keystroke, put
# under load, measured and stopped again. Results: bench/results/<cc>.json and bench/results/<cc>-setup.json.
set -eu
cc=$1; shift
here=$(cd "$(dirname "$0")" && pwd)
out="$here/results"; mkdir -p "$out"
TACHYON=${TACHYON:-${ORTOLAN:-target/release/tachyon}}
op=${TACHYON_PORT:-${ORTOLAN_PORT:-8791}}; pp=${PHOTON_PORT:-2391}
sets=""; for s in "$@"; do sets="$sets --set $s"; done

o=$(python3 "$here/start.py" --url "http://127.0.0.1:$op/api?q=a" -- nice -n 5 "$TACHYON" serve --data "$SHARDS" --listen "127.0.0.1:$op")
p=$(python3 "$here/start.py" --url "http://127.0.0.1:$pp/api?q=a" -- nice -n 5 "${JAVA:-java}" -jar "$PHOTON_JAR" serve -data-dir "$PHOTON_DATA" -listen-port "$pp")
opid=$(echo "$o" | sed 's/.*"pid": \([0-9]*\).*/\1/'); ppid=$(echo "$p" | sed 's/.*"pid": \([0-9]*\).*/\1/')
# (nice hands over to the server itself: the process id stays)
trap 'kill "$opid" "$ppid" 2>/dev/null || true' EXIT
printf '{"ortolan": {"start": %s, "disk_bytes": %s}, "photon": {"start": %s, "disk_bytes": %s}}\n' \
  "$o" "$(du -sbL "$SHARDS" | cut -f1)" "$p" "$(du -sb "$PHOTON_DATA" | cut -f1)" > "$out/$cc-setup.json"

extra=""
if [ -n "${BASELINE_URL:-}" ]; then extra="--engine baseline=$BASELINE_URL"; [ -n "${BASELINE_PID:-}" ] && extra="$extra --pid baseline=$BASELINE_PID"; fi
python3 "$here/run.py" $sets --engine "ortolan=http://127.0.0.1:$op" --engine "photon=http://127.0.0.1:$pp" $extra \
  --pid "ortolan=$opid" --pid "photon=$ppid" --keys --passes 3 \
  --load "$TACHYON" --clients "${CLIENTS:-1,8,32,128}" --seconds "${LOAD_SECONDS:-3}" --json "$out/$cc.json"
cat "$out/$cc-setup.json"
