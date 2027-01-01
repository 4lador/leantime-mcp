#!/usr/bin/env bash
# SPEC-023 — local e2e contract matrix (replays the CI matrix on your machine).
#
# For each pinned Leantime image: start the compose stack (dedicated project
# name), bootstrap Owner + Editor + Company Manager keys, run the smoke
# script, the exhaustive Owner e2e, the role e2e (strict on >= 3.19, tolerant
# on older images — pre-3.19 did not enforce page permissions on project
# methods) and the Bearer-token smoke when `auth:create-bearer-token` exists.
#
# Ephemeral test stack: each image gets its own compose project and is torn
# down with its volumes (`down -v`) — this stack is never shared and holds
# only test data.
#
# Usage:
#   bash scripts/e2e-matrix.sh                  # all images
#   E2E_IMAGES="3.19.1 latest" bash scripts/e2e-matrix.sh
set -euo pipefail
cd "$(dirname "$0")/.."

IMAGES="${E2E_IMAGES:-3.7.3 3.13.2 3.18.0 3.19.1 latest}"
LOCK="${TMPDIR:-/tmp}/leantime-mcp-e2e-matrix.lock"
mkdir -p "$(dirname "$LOCK")"
exec 9>"$LOCK"
if ! flock -n 9; then
  echo "✗ another e2e matrix run holds $LOCK" >&2
  exit 1
fi

echo "→ building release binary"
cargo build --release

# Resolve cargo's real target directory (CARGO_TARGET_DIR may redirect it —
# a stale ./target/release binary would silently be used otherwise).
TARGET_DIR="$(cargo metadata --no-deps --format-version 1 \
  | sed -E 's/.*"target_directory":"([^"]+)".*/\1/')"
BIN="${TARGET_DIR}/release/leantmcp"
if [ ! -x "$BIN" ]; then
  echo "✗ built binary not found at $BIN" >&2
  exit 1
fi
URL="http://localhost:8090"

for tag in $IMAGES; do
  image="leantime/leantime:${tag}"
  slug="${tag//./-}"
  project="leantime-mcp-e2e-${slug}"
  keydir="/tmp/opencode/leantime-mcp-e2e-${slug}"
  rm -rf "$keydir"
  mkdir -p "$keydir"

  echo ""
  echo "================================================================"
  echo "== Leantime ${tag} (${image}) — project ${project}"
  echo "================================================================"

  LEANTIME_IMAGE="$image" docker compose -p "$project" up -d

  LEANTIME_KEY_DIR="$keydir" COMPOSE_PROJECT_NAME="$project" \
    bash scripts/local-instance-bootstrap.sh > "$keydir/key" 2> "$keydir/bootstrap.log"
  OWNER_KEY="$(cat "$keydir/key")"

  echo "— smoke (Owner)"
  LEANTIME_URL="$URL" LEANTIME_API_KEY="$OWNER_KEY" bash tests/e2e/run.sh "$BIN"

  echo "— exhaustive e2e (Owner)"
  LEANTIME_URL="$URL" LEANTIME_API_KEY="$OWNER_KEY" LEANTIME_E2E=local \
    cargo test --test e2e_local -- --nocapture --test-threads=1

  strict=""
  case "$tag" in
    3.19*|latest) strict="1" ;;
  esac
  echo "— role e2e (Editor + Company Manager, strict='${strict}')"
  LEANTIME_URL="$URL" LEANTIME_E2E=roles LEANTIME_KEY_DIR="$keydir" \
    LEANTIME_E2E_STRICT_PERMS="$strict" \
    cargo test --test e2e_roles -- --nocapture --test-threads=1

  echo "— Bearer token smoke"
  token="$(docker compose -p "$project" exec -T leantime \
    php bin/leantime auth:create-bearer-token \
    --email=admin@leantime.local --name=e2e-bearer --quiet-output \
    2>/dev/null | tail -1 | tr -d '\r' || true)"
  if echo "$token" | grep -qE '^[A-Za-z0-9]{20,}$'; then
    LEANTIME_URL="$URL" LEANTIME_API_KEY="$token" bash tests/e2e/run.sh "$BIN"
  else
    echo "  ! bearer token mint unavailable on this version — skipped"
  fi

  docker compose -p "$project" down -v
done

echo ""
echo "✓ e2e matrix green for: ${IMAGES}"
