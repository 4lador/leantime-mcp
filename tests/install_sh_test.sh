#!/usr/bin/env bash
# SPEC-021 — hermetic tests for install.sh PATH persistence + symlink fallback.
# Sources install.sh (main() is guarded) — no network access.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRIPT="${REPO_ROOT}/install.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "ok - $*"; }
assert_contains() { grep -qF -- "$2" "$1" || fail "$1 missing '$2'"; }

run_persist() {
  local home="$1"
  HOME="$home" bash -c 'source "$1"; persist_path "$HOME/.local/bin"' _ "$SCRIPT"
}

# 1. Fresh HOME: .profile and .bashrc get the marker block; .zshrc is not created.
H1="$TMP/home1"
mkdir -p "$H1"
run_persist "$H1"
for f in .profile .bashrc; do
  assert_contains "$H1/$f" '# >>> leantime-mcp PATH >>>'
  assert_contains "$H1/$f" 'export PATH="'"$H1"'/.local/bin:$PATH"'
  assert_contains "$H1/$f" '# <<< leantime-mcp PATH <<<'
done
[ ! -e "$H1/.zshrc" ] || fail ".zshrc must not be created"
pass "fresh HOME writes .profile and .bashrc"

# 2. Idempotence: a second run adds no duplicate block.
run_persist "$H1"
for f in .profile .bashrc; do
  n="$(grep -cF '# >>> leantime-mcp PATH >>>' "$H1/$f")"
  [ "$n" -eq 1 ] || fail "marker duplicated in $f ($n)"
done
pass "persist_path is idempotent"

# 3. Existing content preserved byte for byte (even without trailing newline).
H2="$TMP/home2"
mkdir -p "$H2"
printf 'alias ll="ls -l"\n# custom line without newline' > "$H2/.bashrc"
cp "$H2/.bashrc" "$TMP/bashrc.before"
run_persist "$H2"
head -c "$(wc -c < "$TMP/bashrc.before")" "$H2/.bashrc" | cmp -s - "$TMP/bashrc.before" \
  || fail "pre-existing .bashrc content was modified"
assert_contains "$H2/.bashrc" '# >>> leantime-mcp PATH >>>'
pass "existing content preserved"

# 4. Existing .zshrc gets the block.
H3="$TMP/home3"
mkdir -p "$H3"
printf 'setopt autocd\n' > "$H3/.zshrc"
run_persist "$H3"
assert_contains "$H3/.zshrc" '# >>> leantime-mcp PATH >>>'
assert_contains "$H3/.zshrc" 'setopt autocd'
pass ".zshrc updated when present"

# 5. A login shell finds a binary in ~/.local/bin after persist_path.
H4="$TMP/home4"
mkdir -p "$H4/.local/bin"
printf '#!/bin/sh\necho stub\n' > "$H4/.local/bin/leantmcp"
chmod +x "$H4/.local/bin/leantmcp"
run_persist "$H4"
found="$(HOME="$H4" bash -lc 'command -v leantmcp' 2>/dev/null || true)"
[ "$found" = "$H4/.local/bin/leantmcp" ] || fail "bash -lc did not find leantmcp (got '$found')"
pass "login shell resolves leantmcp after persist_path"

# 6. Symlink fallback: a writable PATH dir receives the link.
H5="$TMP/home5"
mkdir -p "$H5" "$TMP/bindir"
TARGET="$TMP/fake-leantmcp"
printf '#!/bin/sh\necho stub\n' > "$TARGET"
chmod +x "$TARGET"
HOME="$H5" PATH="$TMP/bindir:/usr/bin:/bin" bash -c \
  'source "$1"; symlink_into_path "$HOME/.local/bin" "$2"' _ "$SCRIPT" "$TARGET"
[ -L "$TMP/bindir/leantmcp" ] || fail "symlink not created in writable PATH dir"
[ "$(readlink "$TMP/bindir/leantmcp")" = "$TARGET" ] || fail "symlink points elsewhere"
pass "symlink created in writable PATH dir"

# 7. Existing foreign entry is never overwritten.
H6="$TMP/home6"
mkdir -p "$H6" "$TMP/bindir-occupied"
printf 'foreign\n' > "$TMP/bindir-occupied/leantmcp"
if HOME="$H6" PATH="$TMP/bindir-occupied:/usr/bin:/bin" bash -c \
  'source "$1"; symlink_into_path "$HOME/.local/bin" "$2"' _ "$SCRIPT" "$TARGET"; then
  fail "symlink_into_path should refuse when a foreign entry exists"
fi
[ "$(cat "$TMP/bindir-occupied/leantmcp")" = "foreign" ] || fail "foreign entry was overwritten"
pass "existing foreign entry untouched"

# 8. Non-writable PATH dirs are skipped (root bypasses permissions — skip as root).
if [ "$(id -u)" -ne 0 ]; then
  H7="$TMP/home7"
  mkdir -p "$H7" "$TMP/ro-bin"
  chmod 555 "$TMP/ro-bin"
  if HOME="$H7" PATH="$TMP/ro-bin:/usr/bin:/bin" bash -c \
    'source "$1"; symlink_into_path "$HOME/.local/bin" "$2"' _ "$SCRIPT" "$TARGET"; then
    fail "symlink_into_path should fail when no PATH dir is writable"
  fi
  chmod 755 "$TMP/ro-bin"
  pass "non-writable PATH dirs skipped"
fi

# 9. Piped execution (`curl … | bash`): BASH_SOURCE is unset under `set -u`
# when the script is read from stdin — main must still run (the bug fixed on
# main: "BASH_SOURCE[0]: unbound variable" before main).
H8="$TMP/home8"
mkdir -p "$H8"
STUBBIN="$TMP/stubbin"
mkdir -p "$STUBBIN"
FAKE_ARTIFACT="$TMP/fake-leantmcp"
printf '#!/bin/sh\necho stub-leantmcp\n' > "$FAKE_ARTIFACT"
if command -v sha256sum >/dev/null 2>&1; then
  FAKE_SHA="$(sha256sum "$FAKE_ARTIFACT" | awk '{print $1}')"
else
  FAKE_SHA="$(shasum -a 256 "$FAKE_ARTIFACT" | awk '{print $1}')"
fi
export FAKE_ARTIFACT FAKE_SHA
cat > "$STUBBIN/curl" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
case "$*" in
  *api.github.com*releases/latest*)
    printf '{"tag_name": "v9.9.9"}\n'
    exit 0
    ;;
esac
out=""
url=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    http*) url="$1"; shift ;;
    *) shift ;;
  esac
done
[ -n "$out" ] || exit 1
case "$url" in
  *.sha256) printf '%s  leantmcp\n' "$FAKE_SHA" > "$out" ;;
  *) cp "$FAKE_ARTIFACT" "$out" ;;
esac
STUB
chmod +x "$STUBBIN/curl"
INSTALL8="$H8/.local/bin"
if ! HOME="$H8" LEANTMCP_INSTALL_DIR="$INSTALL8" \
  PATH="$STUBBIN:$INSTALL8:/usr/bin:/bin" \
  bash -s < "$SCRIPT" > "$TMP/piped.log" 2>&1; then
  cat "$TMP/piped.log" >&2
  fail "install.sh failed when piped into bash (BASH_SOURCE unset under set -u)"
fi
[ -x "$INSTALL8/leantmcp" ] || fail "piped install did not install the binary"
assert_contains "$TMP/piped.log" 'Installed leantmcp v9.9.9'
pass "piped execution (curl | bash) runs main"

echo "=== install.sh tests: all passed ==="
