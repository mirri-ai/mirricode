#!/bin/bash
# Local clean desktop packaging (DMG / installer for the current platform).
#
# Produces a fresh `--profile dist` `mirri` (SPA embedded) and ships it inside
# Mirri Code Desktop. Unlike `./build.sh`, this script does not run tests; run
# `./build.sh` first when you want the full quality gate.
#
# Ship path (no incremental dist reuse):
#   wipe rust/target/dist → build:backend → electron-builder dist
#   → optional install of the same bytes to ~/.mirri-code/bin/mirri
#
# Flags:
#   --no-install-cli   do not copy the staged backend into MIRRICODE_HOME/bin
#   --skip-pnpm-install  skip `pnpm install` (use when the workspace is ready)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "${ROOT}"
# Ship builds must land in the repo's rust/target (not a redirected CARGO_TARGET_DIR).
export CARGO_TARGET_DIR="${ROOT}/rust/target"

INSTALL_CLI=1
SKIP_PNPM_INSTALL=0
for arg in "$@"; do
  case "${arg}" in
    --no-install-cli) INSTALL_CLI=0 ;;
    --skip-pnpm-install) SKIP_PNPM_INSTALL=1 ;;
    -h|--help)
      sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "unknown argument: ${arg}" >&2
      exit 2
      ;;
  esac
done

PLATFORM_ARCH="$(node -e "process.stdout.write(process.platform + '-' + process.arch)")"
EXE_NAME=mirri
if [ "$(uname -s)" = "MINGW"* ] || [ "$(uname -s)" = "MSYS"* ] || [ "${OS-}" = "Windows_NT" ]; then
  EXE_NAME=mirri.exe
fi

DIST_BIN="rust/target/dist/${EXE_NAME}"
STAGE_BIN="apps/mirri-desktop/build/backend/${PLATFORM_ARCH}/${EXE_NAME}"

echo "=========================================="
echo "  Mirri Code Desktop — clean package"
echo "  (platform: ${PLATFORM_ARCH})"
echo "=========================================="
echo ""

echo "=== Step 1: Remove prior ship artifacts (dist profile + desktop outputs) ==="
echo "    CARGO_TARGET_DIR=${CARGO_TARGET_DIR}"
rm -rf "${CARGO_TARGET_DIR}/dist"
(cd rust && cargo clean --profile dist -p mirri-cli 2>/dev/null) || true
rm -rf apps/mirri-desktop/build/backend
rm -rf apps/mirri-desktop/resources-stage
rm -rf apps/mirri-desktop/dist-app
rm -rf apps/mirri-desktop/out
echo "✓ Removed rust/target/dist and desktop package staging"
echo ""

if [ "${SKIP_PNPM_INSTALL}" -eq 0 ]; then
  echo "=== Step 2: Install dependencies ==="
  pnpm install
  echo ""
else
  echo "=== Step 2: Skipped pnpm install (--skip-pnpm-install) ==="
  echo ""
fi

echo "=== Step 3: Build embedded backend (SPA → stage-web → cargo --profile dist) ==="
pnpm -C apps/mirri-desktop run build:backend
echo ""

if [ ! -f "${DIST_BIN}" ]; then
  echo "✗ Expected dist binary at ${DIST_BIN}" >&2
  exit 1
fi
if [ ! -f "${STAGE_BIN}" ]; then
  echo "✗ Expected staged backend at ${STAGE_BIN}" >&2
  exit 1
fi
if ! cmp -s "${DIST_BIN}" "${STAGE_BIN}"; then
  echo "✗ Staged backend differs from rust/target/dist (packaging chain broken)" >&2
  exit 1
fi
echo "✓ dist and build/backend binaries match"
shasum -a 256 "${DIST_BIN}"
echo ""

echo "=== Step 4: Build desktop installer (electron-builder) ==="
pnpm --filter @mirri-ai/mirri-desktop run dist
echo ""

APP_BIN=""
while IFS= read -r candidate; do
  APP_BIN="${candidate}"
done < <(find apps/mirri-desktop/dist-app -type f -path "*/Resources/bin/*/${EXE_NAME}" 2>/dev/null | head -1)

if [ -z "${APP_BIN}" ] || [ ! -f "${APP_BIN}" ]; then
  echo "⚠ Could not locate bundled mirri under dist-app; skip .app verification" >&2
  echo "  Artifacts: apps/mirri-desktop/dist-app/"
else
  if ! cmp -s "${STAGE_BIN}" "${APP_BIN}"; then
    echo "✗ App bundle backend differs from staged binary" >&2
    exit 1
  fi
  echo "✓ App bundle backend matches staged binary"
  echo "  ${APP_BIN}"
fi
echo ""
echo "Desktop artifacts: apps/mirri-desktop/dist-app/"
echo ""

if [ "${INSTALL_CLI}" -eq 1 ]; then
  echo "=== Step 5: Install CLI from staged backend (same bytes as the .app) ==="
  ./rust/scripts/replace-local-cli.sh --skip-build
  home_dir="${MIRRICODE_HOME:-${HOME}/.mirri-code}"
  cli_bin="${home_dir}/bin/mirri"
  if [ ! -x "${cli_bin}" ]; then
    echo "✗ CLI not installed at ${cli_bin}" >&2
    exit 1
  fi
  cli_version="$("${cli_bin}" --version 2>&1)" || true
  echo "✓ CLI installed (${cli_version}) — bytes may differ from staging after macOS ad-hoc re-sign"
  echo ""
else
  echo "=== Step 5: Skipped CLI install (--no-install-cli) ==="
  echo ""
fi

echo "=========================================="
echo "  Packaging finished ✅"
echo "  Finished at: $(date '+%Y-%m-%d %H:%M:%S')"
echo "=========================================="