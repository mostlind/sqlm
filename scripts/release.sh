#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: ./scripts/release.sh <version | patch | minor | major> [--push] [--dry-run]

Bumps version numbers across all sqlm manifests, updates Cargo.lock,
creates a release commit and git tag (vX.Y.Z), and optionally pushes.

Examples:
  ./scripts/release.sh 0.1.4
  ./scripts/release.sh patch --push
  ./scripts/release.sh minor --dry-run
EOF
}

if [[ $# -lt 1 ]] || [[ "$1" == "-h" ]] || [[ "$1" == "--help" ]]; then
  usage
  exit 0
fi

RAW_VERSION="$1"
shift

PUSH=false
DRY_RUN=false
for arg in "$@"; do
  case "$arg" in
    --push) PUSH=true ;;
    --dry-run) DRY_RUN=true ;;
    -h|--help) usage; exit 0 ;;
    *) echo "error: unknown flag '$arg'" >&2; usage; exit 1 ;;
  esac
done

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"

CURRENT_VERSION="$(python3 -c '
import re, pathlib
m = re.search(r"(?m)^version = \"([^\"]+)\"", pathlib.Path("crates/sqlm/Cargo.toml").read_text())
assert m, "could not find version in crates/sqlm/Cargo.toml"
print(m.group(1))
')"

case "$RAW_VERSION" in
  patch|minor|major)
    IFS='.' read -r MAJ MIN PAT <<< "$CURRENT_VERSION"
    case "$RAW_VERSION" in
      patch) VERSION="${MAJ}.${MIN}.$((PAT + 1))" ;;
      minor) VERSION="${MAJ}.$((MIN + 1)).0" ;;
      major) VERSION="$((MAJ + 1)).0.0" ;;
    esac
    ;;
  *)
    VERSION="${RAW_VERSION#v}"
    ;;
esac

if ! [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "error: invalid semver version '$VERSION'" >&2
  exit 1
fi

TAG="v${VERSION}"

if git rev-parse -q --verify "refs/tags/${TAG}" >/dev/null; then
  echo "error: tag '${TAG}' already exists" >&2
  exit 1
fi

if [[ "$DRY_RUN" == false ]] && [[ -n "$(git status --porcelain)" ]]; then
  echo "error: working tree has uncommitted changes; commit or stash them first" >&2
  exit 1
fi

echo "Releasing sqlm: ${CURRENT_VERSION} -> ${VERSION} (${TAG})"

if [[ "$DRY_RUN" == true ]]; then
  echo "[dry-run] Would update:"
  echo "  - crates/sqlm/Cargo.toml"
  echo "  - Cargo.lock"
  echo "  - packages/pypi/pyproject.toml"
  echo "  - pyproject.toml"
  echo "  - editors/vscode/package.json"
  echo "  - editors/vscode/package-lock.json"
  echo "  - packages/npm/sqlm/package.json"
  echo "[dry-run] Would commit 'chore: release ${TAG}' and tag '${TAG}'"
  if [[ "$PUSH" == true ]]; then
    echo "[dry-run] Would push current branch and '${TAG}' to origin"
  fi
  exit 0
fi

python3 - "$VERSION" <<'PY'
import json
import pathlib
import re
import sys

ver = sys.argv[1]

# 1. TOML manifests
for path in ("crates/sqlm/Cargo.toml", "packages/pypi/pyproject.toml", "pyproject.toml"):
    p = pathlib.Path(path)
    text = p.read_text()
    updated, count = re.subn(r'(?m)^version = "[^"]+"', f'version = "{ver}"', text, count=1)
    assert count == 1, f"failed to update version in {path}"
    p.write_text(updated)

# 2. VS Code extension package.json & package-lock.json
vs_pkg = pathlib.Path("editors/vscode/package.json")
data = json.loads(vs_pkg.read_text())
data["version"] = ver
vs_pkg.write_text(json.dumps(data, indent=2) + "\n")

vs_lock = pathlib.Path("editors/vscode/package-lock.json")
lock_data = json.loads(vs_lock.read_text())
lock_data["version"] = ver
if "" in lock_data.get("packages", {}):
    lock_data["packages"][""]["version"] = ver
vs_lock.write_text(json.dumps(lock_data, indent=2) + "\n")

# 3. npm wrapper package.json (version + optionalDependencies)
npm_pkg = pathlib.Path("packages/npm/sqlm/package.json")
npm_data = json.loads(npm_pkg.read_text())
npm_data["version"] = ver
for k in list(npm_data.get("optionalDependencies", {}).keys()):
    npm_data["optionalDependencies"][k] = ver
npm_pkg.write_text(json.dumps(npm_data, indent=2) + "\n")
PY

# Refresh Cargo.lock for the new sqlm crate version
cargo check --offline -p sqlm >/dev/null

git add \
  crates/sqlm/Cargo.toml \
  Cargo.lock \
  packages/pypi/pyproject.toml \
  pyproject.toml \
  editors/vscode/package.json \
  editors/vscode/package-lock.json \
  packages/npm/sqlm/package.json

git commit -m "chore: release ${TAG}"
git tag "${TAG}"

echo "Created commit and tag ${TAG}."

if [[ "$PUSH" == true ]]; then
  BRANCH="$(git rev-parse --abbrev-ref HEAD)"
  git push origin "${BRANCH}" "${TAG}"
  echo "Pushed ${BRANCH} and ${TAG} to origin."
else
  echo "Run: git push origin $(git rev-parse --abbrev-ref HEAD) ${TAG}"
fi
