#!/usr/bin/env bash
# Debian Sid package validation helper (dpkg-buildpackage + lintian).
# Run inside a Debian Sid environment with Build-Depends installed, or inspect layout locally.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

echo "[1/3] Validating required debian/ files..."
REQUIRED_FILES=(
  "debian/control"
  "debian/rules"
  "debian/copyright"
  "debian/changelog"
  "debian/watch"
  "debian/source/format"
)
for f in "${REQUIRED_FILES[@]}"; do
  if [[ ! -f "$f" ]]; then
    echo "ERROR: Missing required Debian packaging file: $f" >&2
    exit 1
  fi
done
echo "  OK: All required debian/ files present."

echo "[2/3] Validating desktop/AppStream/SVG XML assets..."
if command -v python3 >/dev/null 2>&1; then
  python3 -c "
import xml.etree.ElementTree as ET
ET.parse('packaging/linux/org.zirc.Zirc.metainfo.xml')
ET.parse('packaging/icons/org.zirc.Zirc.svg')
print('  OK: AppStream XML and SVG icon are well-formed XML.')
"
fi
if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate packaging/linux/org.zirc.Zirc.desktop
  echo "  OK: .desktop file validated."
fi

echo "[3/3] Checking dpkg-buildpackage & lintian availability..."
if ! command -v dpkg-buildpackage >/dev/null 2>&1 || ! command -v dh >/dev/null 2>&1 || ! command -v lintian >/dev/null 2>&1; then
  echo "NOTICE: Full Debian build tools (debhelper/dh, dpkg-buildpackage, lintian) are not all installed on this host."
  echo "To run a full offline Debian Sid build + lintian check, execute inside a debian:sid container:"
  echo "  podman run --rm -v \"\$PWD\":/work -w /work debian:sid bash -c 'dpkg-buildpackage -us -uc -b && lintian --info --display-info --pedantic ../zirc_*.changes'"
  exit 0
fi

if [[ "${ZIRC_RUN_DPKG_BUILD:-0}" == "1" ]]; then
  echo "Running dpkg-buildpackage -us -uc -b (offline cargo build)..."
  dpkg-buildpackage -us -uc -b
  echo "Running lintian --info --display-info --pedantic..."
  lintian --info --display-info --pedantic ../zirc_*.changes
else
  echo "Host has Debian tools. Set ZIRC_RUN_DPKG_BUILD=1 inside a clean debian:sid buildroot to invoke dpkg-buildpackage."
fi
