#!/usr/bin/env bash
# Stage 0 audit script for Debian Sid / Debian Testing / Ubuntu.
# Intended to be run inside a clean debian:sid container or chroot:
#   podman run --rm -v "$PWD":/work -w /work debian:sid bash scripts/audit-debian-sid.sh

set -euo pipefail

echo "================================================================="
echo " zirc — Stage 0 Debian Sid / Ubuntu Environment & Archive Audit"
echo "================================================================="
echo "Date (UTC): $(date -u '+%Y-%m-%dT%H:%M:%SZ')"

if [[ -r /etc/os-release ]]; then
  echo "--- /etc/os-release ---"
  cat /etc/os-release
fi

echo ""
echo "--- Toolchain & Packaging Tools ---"
for cmd in rustc cargo debhelper dh debcargo lintian pkg-config dpkg-buildpackage rmadison apt-cache; do
  if command -v "$cmd" >/dev/null 2>&1; then
    ver="$("$cmd" --version 2>&1 | head -n 1 || true)"
    printf "  %-20s : INSTALLED (%s)\n" "$cmd" "$ver"
  else
    printf "  %-20s : NOT INSTALLED\n" "$cmd"
  fi
done

if command -v apt-cache >/dev/null 2>&1; then
  if [[ "${ZIRC_APT_UPDATE:-0}" == "1" ]]; then
    echo ""
    echo "--- Running apt-get update (ZIRC_APT_UPDATE=1) ---"
    apt-get update -qq
  fi

  check_pkg_group() {
    local title="$1"
    shift
    echo ""
    echo "--- APT Candidate Policy: $title ---"
    printf "  %-42s | %-28s\n" "Package" "Candidate"
    printf "  %-42s-+-%-28s\n" "------------------------------------------" "----------------------------"
    for pkg in "$@"; do
      local cand
      cand="$(apt-cache policy "$pkg" 2>/dev/null | awk '/Candidate:/ {print $2}')"
      printf "  %-42s | %-28s\n" "$pkg" "${cand:-NOT_AVAILABLE}"
    done
  }

  check_pkg_group "Build & Packaging Toolchain" \
    rustc cargo debhelper dh-cargo debcargo lintian pkg-config

  check_pkg_group "System C / GUI / Crypto Libraries" \
    libwebkit2gtk-4.1-dev libwebkitgtk-6.0-dev libgtk-3-dev libgtk-4-dev \
    libadwaita-1-dev libssl-dev libayatana-appindicator3-dev

  check_pkg_group "Rust TLS Crates (librust-*-dev)" \
    librust-rustls-dev librust-rustls-native-certs-dev \
    librust-rustls-platform-verifier-dev librust-rustls-pki-types-dev \
    librust-ring-dev librust-aws-lc-rs-dev librust-native-tls-dev

  check_pkg_group "Rust GUI Primary Candidate (Dioxus / wry / tao)" \
    librust-dioxus-dev librust-dioxus-desktop-dev librust-dioxus-core-dev \
    librust-wry-dev librust-tao-dev librust-webkit2gtk-dev librust-manganis-dev

  check_pkg_group "Rust GUI Fallback Candidates (GTK4+WebKit6 / Iced / egui / Slint)" \
    librust-gtk4-dev librust-webkit6-dev librust-webkit6-sys-dev \
    librust-javascriptcore6-dev librust-libadwaita-dev \
    librust-iced-dev librust-egui-dev librust-eframe-dev \
    librust-slint-dev librust-i-slint-core-dev librust-tokio-dev

  echo ""
  echo "--- Dependency Trees (apt-cache depends) for Selected Gate 0 Stack ---"
  for pkg in librust-rustls-dev librust-rustls-platform-verifier-dev librust-gtk4-dev librust-webkit6-dev; do
    if apt-cache show "$pkg" >/dev/null 2>&1; then
      echo ">>> $pkg"
      apt-cache depends "$pkg" | sed 's/^/  /'
    else
      echo ">>> $pkg : NOT AVAILABLE IN THIS APT ARCHIVE"
    fi
  done

  echo ""
  echo "--- Dry-Run Install Check (Recommended ADR-0001 Stack) ---"
  if command -v apt-get >/dev/null 2>&1; then
    apt-get install --dry-run \
      debhelper dh-cargo pkg-config rustc cargo \
      libgtk-4-dev libwebkitgtk-6.0-dev \
      librust-rustls-dev librust-rustls-platform-verifier-dev \
      librust-rustls-pki-types-dev librust-ring-dev \
      librust-gtk4-dev librust-webkit6-dev 2>&1 | tail -n 30 || true
  fi

  echo ""
  echo "--- Name Collision Check (APT) ---"
  cand_zirc="$(apt-cache policy zirc 2>/dev/null | awk '/Candidate:/ {print $2}')"
  echo "  APT package 'zirc': ${cand_zirc:-FREE (not in archive)}"
fi

if [[ -d /usr/share/cargo/registry ]]; then
  echo ""
  echo "--- Installed /usr/share/cargo/registry Crates (TLS & GUI) ---"
  ls -1 /usr/share/cargo/registry | grep -E '^(rustls|ring|gtk4|webkit6|native-tls)' || echo "  (none installed yet)"
fi

echo ""
echo "Audit finished. Update docs/debian-sid-audit.md with verified results."
