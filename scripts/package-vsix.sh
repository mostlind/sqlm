#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: ./scripts/package-vsix.sh [options]

Packages the sqlm VS Code / Antigravity / Open VSX extension as a .vsix file.
By default, builds the release `sqlm` Rust binary and bundles it into a
platform-specific .vsix so syntax highlighting and the LSP work out of the box.

Options:
  --universal           Build a platform-independent .vsix without bundling the
                        sqlm binary (uses `sqlm` on PATH or `sqlm.serverPath`).
  --target <target>     Override vsce target (darwin-arm64, darwin-x64,
                        linux-x64, linux-arm64, win32-x64).
  --bin <path>          Bundle an existing sqlm binary instead of running cargo.
  --debug               Build/bundle target/debug/sqlm instead of release.
  -o, --out <path>      Output .vsix path (default: dist/sqlm-<target>.vsix or
                        dist/sqlm.vsix for --universal).
  --install [cli]       Install the packaged .vsix using an editor CLI
                        (e.g. antigravity, code, cursor, codium). If omitted,
                        auto-detects an installed CLI.
  -h, --help            Show this help message.

Examples:
  ./scripts/package-vsix.sh
  ./scripts/package-vsix.sh --universal
  ./scripts/package-vsix.sh --debug --install antigravity
  ./scripts/package-vsix.sh --bin target/release/sqlm -o dist/sqlm.vsix
EOF
}

UNIVERSAL=false
TARGET=""
BIN_PATH=""
PROFILE="release"
OUT_PATH=""
DO_INSTALL=false
INSTALL_CLI=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --universal)
      UNIVERSAL=true
      shift
      ;;
    --target)
      [[ $# -ge 2 ]] || { echo "error: --target requires a value" >&2; exit 1; }
      TARGET="$2"
      shift 2
      ;;
    --bin)
      [[ $# -ge 2 ]] || { echo "error: --bin requires a value" >&2; exit 1; }
      BIN_PATH="$2"
      shift 2
      ;;
    --debug)
      PROFILE="debug"
      shift
      ;;
    -o|--out)
      [[ $# -ge 2 ]] || { echo "error: $1 requires a value" >&2; exit 1; }
      OUT_PATH="$2"
      shift 2
      ;;
    --install)
      DO_INSTALL=true
      if [[ $# -ge 2 ]] && [[ "$2" != -* ]]; then
        INSTALL_CLI="$2"
        shift 2
      else
        shift
      fi
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument '$1'" >&2
      usage
      exit 1
      ;;
  esac
done

detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "${os}:${arch}" in
    Darwin:arm64) echo "darwin-arm64" ;;
    Darwin:x86_64) echo "darwin-x64" ;;
    Linux:x86_64) echo "linux-x64" ;;
    Linux:aarch64|Linux:arm64) echo "linux-arm64" ;;
    MINGW*:x86_64|MSYS*:x86_64|CYGWIN*:x86_64) echo "win32-x64" ;;
    *)
      echo "error: unsupported host platform ${os}/${arch}; pass --target or --universal" >&2
      exit 1
      ;;
  esac
}

ROOT="$(git rev-parse --show-toplevel)"
EXT_DIR="${ROOT}/editors/vscode"

if [[ "$UNIVERSAL" == false ]] && [[ -z "$TARGET" ]]; then
  TARGET="$(detect_target)"
fi

if [[ -z "$OUT_PATH" ]]; then
  if [[ "$UNIVERSAL" == true ]]; then
    OUT_PATH="${ROOT}/dist/sqlm.vsix"
  else
    OUT_PATH="${ROOT}/dist/sqlm-${TARGET}.vsix"
  fi
elif [[ "$OUT_PATH" != /* ]]; then
  OUT_PATH="$(pwd)/${OUT_PATH}"
fi

mkdir -p "$(dirname "$OUT_PATH")"

cleanup() {
  rm -rf "${EXT_DIR}/bin"
}
trap cleanup EXIT

# Ensure no stale bundled binary leaks into a universal or mismatched build
rm -rf "${EXT_DIR}/bin"

if [[ "$UNIVERSAL" == false ]]; then
  BIN_NAME="sqlm"
  if [[ "$TARGET" == win32-* ]]; then
    BIN_NAME="sqlm.exe"
  fi

  if [[ -z "$BIN_PATH" ]]; then
    if [[ "$PROFILE" == "release" ]]; then
      echo "Building release sqlm binary..."
      cargo build --release --manifest-path "${ROOT}/Cargo.toml" -p sqlm
      BIN_PATH="${ROOT}/target/release/${BIN_NAME}"
    else
      echo "Building debug sqlm binary..."
      cargo build --manifest-path "${ROOT}/Cargo.toml" -p sqlm
      BIN_PATH="${ROOT}/target/debug/${BIN_NAME}"
    fi
  elif [[ "$BIN_PATH" != /* ]]; then
    BIN_PATH="$(pwd)/${BIN_PATH}"
  fi

  if [[ ! -f "$BIN_PATH" ]]; then
    echo "error: sqlm binary not found at '${BIN_PATH}'" >&2
    exit 1
  fi

  mkdir -p "${EXT_DIR}/bin"
  cp "$BIN_PATH" "${EXT_DIR}/bin/${BIN_NAME}"
  chmod +x "${EXT_DIR}/bin/${BIN_NAME}" || true
fi

cd "$EXT_DIR"

if [[ ! -d node_modules ]] || [[ ! -x node_modules/.bin/vsce ]]; then
  echo "Installing VS Code extension dependencies..."
  npm ci
fi

echo "Compiling extension..."
npm run compile

VSCE_ARGS=(package -o "$OUT_PATH")
if [[ "$UNIVERSAL" == false ]]; then
  VSCE_ARGS+=(--target "$TARGET")
fi

echo "Packaging VSIX -> ${OUT_PATH}"
./node_modules/.bin/vsce "${VSCE_ARGS[@]}"

echo ""
echo "Built: ${OUT_PATH}"

resolve_editor_cli() {
  if [[ -n "$INSTALL_CLI" ]]; then
    if command -v "$INSTALL_CLI" >/dev/null 2>&1; then
      command -v "$INSTALL_CLI"
      return 0
    fi
    if [[ "$INSTALL_CLI" == "antigravity" ]] && [[ -x "/Applications/Antigravity.app/Contents/Resources/app/bin/antigravity" ]]; then
      echo "/Applications/Antigravity.app/Contents/Resources/app/bin/antigravity"
      return 0
    fi
    echo "error: editor CLI '${INSTALL_CLI}' not found" >&2
    return 1
  fi

  for candidate in antigravity /Applications/Antigravity.app/Contents/Resources/app/bin/antigravity code cursor codium; do
    if command -v "$candidate" >/dev/null 2>&1; then
      command -v "$candidate"
      return 0
    elif [[ -x "$candidate" ]]; then
      echo "$candidate"
      return 0
    fi
  done
  return 1
}

if [[ "$DO_INSTALL" == true ]]; then
  if EDITOR_BIN="$(resolve_editor_cli)"; then
    echo "Installing extension with ${EDITOR_BIN}..."
    "$EDITOR_BIN" --install-extension "$OUT_PATH" --force
  else
    echo "Could not find an editor CLI on PATH. Install manually via Extensions -> '...' -> Install from VSIX..." >&2
    exit 1
  fi
else
  echo "To install in Antigravity IDE / VS Code / Cursor:"
  echo "  Open Extensions (Cmd+Shift+X / Ctrl+Shift+X) -> '...' -> Install from VSIX..."
  echo "  Or run: antigravity --install-extension \"${OUT_PATH}\" --force"
fi
