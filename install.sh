#!/usr/bin/env bash
set -euo pipefail

REPO="4lador/leantime-mcp"
BINARY_NAME="leantmcp"
INSTALL_DIR="${LEANTMCP_INSTALL_DIR:-${HOME}/.local/bin}"

PATH_MARKER_START="# >>> leantime-mcp PATH >>>"
PATH_MARKER_END="# <<< leantime-mcp PATH <<<"

RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[0;33m'; NC='\033[0m'

info()  { echo -e "${GREEN}→${NC} $*"; }
warn()  { echo -e "${YELLOW}!${NC} $*"; }
error() { echo -e "${RED}✗${NC} $*" >&2; exit 1; }

detect_os() {
  case "$(uname -s)" in
    Linux*)  echo "linux" ;;
    Darwin*) echo "darwin" ;;
    *)       error "Unsupported OS: $(uname -s)" ;;
  esac
}

detect_arch() {
  case "$(uname -m)" in
    x86_64|amd64) echo "x86_64" ;;
    aarch64|arm64) echo "aarch64" ;;
    *)             error "Unsupported architecture: $(uname -m)" ;;
  esac
}

get_latest_version() {
  curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
    | grep '"tag_name"' \
    | sed -E 's/.*"tag_name":[[:space:]]*"([^"]+)".*/\1/'
}

# Append an idempotent, marker-delimited PATH block to the shell rc files.
# Existing content is preserved byte for byte; a second run adds nothing.
persist_path() {
  local dir="$1"
  local line="export PATH=\"${dir}:\$PATH\""
  local files=("${HOME}/.profile" "${HOME}/.bashrc")
  [ -f "${HOME}/.zshrc" ] && files+=("${HOME}/.zshrc")

  local f
  for f in "${files[@]}"; do
    if [ -f "$f" ] && grep -qF "$PATH_MARKER_START" "$f"; then
      continue
    fi
    {
      if [ -s "$f" ] && [ -n "$(tail -c 1 "$f" 2>/dev/null)" ]; then
        printf '\n'
      fi
      printf '%s\n%s\n%s\n' "$PATH_MARKER_START" "$line" "$PATH_MARKER_END"
    } >> "$f"
  done
}

# Cover non-login shells (`sh -c`, containers) that never read ~/.profile:
# when a PATH directory is writable but does not already contain leantmcp,
# symlink the binary there. Never overwrites an existing entry.
symlink_into_path() {
  local install_dir="$1"
  local target="$2"
  local dir existing
  case ":${PATH}:" in
    *":${install_dir}:"*) return 0 ;;
  esac

  while IFS= read -r dir; do
    case "$dir" in
      /*) ;;
      *) continue ;;
    esac
    [ -d "$dir" ] || continue
    [ -w "$dir" ] || continue
    if [ -e "$dir/${BINARY_NAME}" ] || [ -L "$dir/${BINARY_NAME}" ]; then
      existing="$(readlink "$dir/${BINARY_NAME}" 2>/dev/null || true)"
      [ "$existing" = "$target" ] && return 0
      continue
    fi
    if ln -s "$target" "$dir/${BINARY_NAME}" 2>/dev/null; then
      info "Linked ${dir}/${BINARY_NAME} -> ${target}"
      return 0
    fi
  done <<EOF
$(printf '%s' "$PATH" | tr ':' '\n')
EOF
  return 1
}

main() {
  local os arch version url dest tmp_dest tmp_sha

  os=$(detect_os)
  arch=$(detect_arch)

  info "Detecting latest version..."
  version=$(get_latest_version)
  [ -z "$version" ] && error "Could not determine latest version"
  info "Latest version: ${version}"

  local artifact_name="${BINARY_NAME}-${os}-${arch}"
  url="https://github.com/${REPO}/releases/download/${version}/${artifact_name}"
  dest="${INSTALL_DIR}/${BINARY_NAME}"

  info "Downloading ${url}..."
  mkdir -p "$INSTALL_DIR"
  tmp_dest="${INSTALL_DIR}/.leantmcp.tmp"
  if ! curl -fsSL "$url" -o "$tmp_dest"; then
    rm -f "$tmp_dest"
    error "Download failed"
  fi

  # Integrity: verify the published SHA-256
  tmp_sha="${INSTALL_DIR}/.leantmcp.sha256.tmp"
  if ! curl -fsSL "${url}.sha256" -o "$tmp_sha"; then
    rm -f "$tmp_dest" "$tmp_sha"
    error "Could not download the checksum"
  fi
  local expected actual
  expected="$(awk '{print $1}' "$tmp_sha")"
  rm -f "$tmp_sha"
  [ -z "$expected" ] && { rm -f "$tmp_dest"; error "Checksum file is empty"; }
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$tmp_dest" | awk '{print $1}')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$tmp_dest" | awk '{print $1}')"
  else
    rm -f "$tmp_dest"; error "Neither sha256sum nor shasum available"
  fi
  [ "$actual" != "$expected" ] && {
    rm -f "$tmp_dest"
    error "Checksum mismatch (expected $expected, got $actual)"
  }

  mv -f "$tmp_dest" "$dest"
  chmod +x "$dest"

  info "Installed ${BINARY_NAME} ${version} to ${dest}"

  persist_path "${INSTALL_DIR}"
  if ! echo ":$PATH:" | grep -q ":${INSTALL_DIR}:"; then
    if symlink_into_path "${INSTALL_DIR}" "${dest}"; then
      :
    else
      warn "PATH updated in ~/.profile, ~/.bashrc (and ~/.zshrc if present)."
      warn "Open a new shell or run: source ~/.profile"
    fi
  fi

  info "Run '${BINARY_NAME} setup' to configure for opencode (default harness)"
  info "Other harnesses: '${BINARY_NAME} setup --help' — claude-code, claude-desktop, cursor, codex, hermes"
}

# Sourced by tests (tests/install_sh_test.sh) without downloading anything.
# BASH_SOURCE is unset under `set -u` when the script is piped into bash
# (`curl … | bash`) — treat that (like direct execution) as "run main".
if [[ -z "${BASH_SOURCE[0]:-}" || "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
