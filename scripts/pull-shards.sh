#!/bin/sh
# Pull prebuilt Tachyon v3 shards from GHCR using only curl (no ORAS or Docker needed).
# Verifies every file against its OCI SHA-256 digest and swaps atomically so running servers hot-reload cleanly.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/marselnenaj/tachyon/main/scripts/pull-shards.sh | sh -s -- at de ch
#   sh scripts/pull-shards.sh --dir /var/lib/geocoder/world --format v3 at de ch world
set -eu

REPO="marselnenaj/tachyon/shards"
OUT_DIR="shards"
FMT="v3"
FORCE=0

while [ $# -gt 0 ]; do
  case "$1" in
    -o|--out|--dir) OUT_DIR="$2"; shift 2 ;;
    --format)       FMT="$2"; shift 2 ;;
    --force)        FORCE=1; shift ;;
    -h|--help)
      echo "Usage: $0 [--dir shards] [--format v3] [--force] <cc|world|index>..."
      exit 0 ;;
    --) shift; break ;;
    -*) echo "Unknown option: $1" >&2; exit 2 ;;
    *)  break ;;
  esac
done

if [ $# -eq 0 ]; then
  echo "Usage: $0 [--dir shards] [--force] <cc|world|index>..." >&2
  echo "Example: $0 at de ch" >&2
  exit 2
fi

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{ print $1 }'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{ print $1 }'
  else
    echo "Neither sha256sum nor shasum found." >&2
    exit 1
  fi
}

mkdir -p "$OUT_DIR"

TOKEN=$(curl -fsSL "https://ghcr.io/token?service=ghcr.io&scope=repository:${REPO}:pull" \
  | sed -n 's/.*"token"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')
if [ -z "$TOKEN" ]; then
  echo "Failed to obtain anonymous GHCR pull token for ${REPO}." >&2
  exit 1
fi

for raw in "$@"; do
  cc=$(printf '%s' "$raw" | tr '[:upper:]' '[:lower:]')
  case "$cc" in
    world|index) ;;
    [a-z][a-z]) ;;
    *)
      echo "Invalid shard tag '${raw}' (expected 2-letter ISO code, 'world', or 'index')." >&2
      exit 1 ;;
  esac

  TAG="${FMT}-${cc}"
  MANIFEST=$(curl -fsSL \
    -H "Authorization: Bearer ${TOKEN}" \
    -H "Accept: application/vnd.oci.image.manifest.v1+json" \
    "https://ghcr.io/v2/${REPO}/manifests/${TAG}")

  # Extract (digest, title) pairs from the OCI manifest layers array
  LAYERS=$(printf '%s' "$MANIFEST" | tr '\n' ' ' | awk '
    {
      s = $0
      sub(/^.*"layers"[[:space:]]*:[[:space:]]*\[/, "", s)
      while (match(s, /\{[^{}]*"digest"[[:space:]]*:[[:space:]]*"sha256:[0-9a-f]+"[^{}]*"org\.opencontainers\.image\.title"[[:space:]]*:[[:space:]]*"[^"]+"[^{}]*\}/) ||
             match(s, /\{[^{}]*"org\.opencontainers\.image\.title"[[:space:]]*:[[:space:]]*"[^"]+"[^{}]*"digest"[[:space:]]*:[[:space:]]*"sha256:[0-9a-f]+"[^{}]*\}/)) {
        chunk = substr(s, RSTART, RLENGTH)
        s = substr(s, RSTART + RLENGTH)
        d = chunk; sub(/^.*"digest"[[:space:]]*:[[:space:]]*"sha256:/, "", d); sub(/".*$/, "", d)
        t = chunk; sub(/^.*"org\.opencontainers\.image\.title"[[:space:]]*:[[:space:]]*"/, "", t); sub(/".*$/, "", t)
        print d " " t
      }
    }
  ')

  # Fallback parser when annotations are nested in a sub-object {"annotations":{"org.opencontainers.image.title":...}}
  if [ -z "$LAYERS" ]; then
    LAYERS=$(printf '%s' "$MANIFEST" | tr -d '\n\r' | awk -F'"digest":"sha256:' '
      NR==1 {
        for (i = 2; i <= NF; i++) {
          d = $i; sub(/".*$/, "", d)
          t = $i
          if (index(t, "org.opencontainers.image.title")) {
            sub(/^.*"org\.opencontainers\.image\.title"[[:space:]]*:[[:space:]]*"/, "", t)
            sub(/".*$/, "", t)
            print d " " t
          }
        }
      }
    ')
  fi

  if [ -z "$LAYERS" ]; then
    echo "No downloadable layers found in manifest for ${TAG}." >&2
    exit 1
  fi

  printf '%s\n' "$LAYERS" | while IFS=' ' read -r digest title; do
    [ -n "$digest" ] && [ -n "$title" ] || continue
    case "$title" in
      */*|*..*)
        echo "Refusing unsafe filename in manifest: ${title}" >&2
        exit 1 ;;
    esac
    dest="${OUT_DIR}/${title}"
    if [ "$FORCE" -eq 0 ] && [ -f "$dest" ] && [ "$(sha256_of "$dest")" = "$digest" ]; then
      echo "${title}: up to date"
      continue
    fi
    tmp="${dest}.part.$$"
    echo "Downloading ${title} (${TAG})..."
    curl -fSL --progress-bar --retry 3 --retry-delay 5 \
      -H "Authorization: Bearer ${TOKEN}" \
      "https://ghcr.io/v2/${REPO}/blobs/sha256:${digest}" \
      -o "$tmp"
    got=$(sha256_of "$tmp")
    if [ "$got" != "$digest" ]; then
      rm -f "$tmp"
      echo "SHA-256 mismatch for ${title} (expected ${digest}, got ${got})." >&2
      exit 1
    fi
    mv -f "$tmp" "$dest"
  done
done

echo "Ready in ${OUT_DIR}/"
