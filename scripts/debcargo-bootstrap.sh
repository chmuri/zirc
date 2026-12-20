#!/usr/bin/env bash
# Generates an initial debcargo overlay directory skeleton for packaging the
# missing Dioxus Desktop 0.7.10 / Wry 0.53.5 / Tao 0.34.0 crates as separate
# librust-*-dev Debian packages (compatible with Debian 13 trixie, Sid, and Ubuntu 26.04).
#
# Usage:
#   ./scripts/debcargo-bootstrap.sh [TARGET_DIR]
#   (default TARGET_DIR: ../zirc-debian-rust)

set -euo pipefail

TARGET_DIR="${1:-../zirc-debian-rust}"
mkdir -p "$TARGET_DIR/src" "$TARGET_DIR/local-repo"

WAVE1=(
  "longest-increasing-subsequence:0.1.0"
  "warnings:0.2.1"
  "dlopen2:0.7.0"
  "keyboard-types:0.7"
  "gdkwayland-sys:0.18.0"
  "gtk:0.18"
)

WAVE2=(
  "tao:0.34.0"
  "muda:0.17.0"
  "global-hotkey:0.7.0"
  "tray-icon:0.21.0"
  "wry:0.53.5"
)

WAVE3=(
  "generational-box:0.7.10"
  "dioxus-core-types:0.7.10"
  "dioxus-signals:0.7.10"
  "subsecond-types:0.7.10"
  "subsecond:0.7.10"
  "dioxus-config-macros:0.7.10"
  "dioxus-rsx:0.7.10"
  "dioxus-core-macro:0.7.10"
  "dioxus-html-internal-macro:0.7.10"
  "dioxus-core:0.7.10"
  "dioxus-hooks:0.7.10"
  "dioxus-history:0.7.10"
  "dioxus-cli-config:0.7.10"
  "dioxus-asset-resolver:0.7.10"
  "lazy-js-bundle:0.7.10"
  "dioxus-interpreter-js:0.7.10"
  "dioxus-document:0.7.10"
  "dioxus-html:0.7.10"
  "dioxus-desktop:0.7.10"
  "dioxus:0.7.10"
)

write_stub() {
  local crate="$1"
  local ver="$2"
  local wave="$3"
  local dir="$TARGET_DIR/src/$crate/debian"
  mkdir -p "$dir/patches"
  if [[ ! -f "$dir/debcargo.toml" ]]; then
    cat >"$dir/debcargo.toml" <<EOF
overlay = "."
uploaders = ["zirc contributors <maintainers@example.org>"]
collapse_features = true

# Wave ${wave}: target upstream crate ${crate} ${ver}
# Verify exact C build-deps and feature flags inside debian:trixie / ubuntu:26.04 / debian:sid.
EOF
  fi
}

for entry in "${WAVE1[@]}"; do
  write_stub "${entry%%:*}" "${entry##*:}" "1"
done
for entry in "${WAVE2[@]}"; do
  write_stub "${entry%%:*}" "${entry##*:}" "2"
done
for entry in "${WAVE3[@]}"; do
  write_stub "${entry%%:*}" "${entry##*:}" "3"
done

cat >"$TARGET_DIR/README.md" <<'EOF'
# zirc-debian-rust — debcargo overlay for Dioxus Desktop 0.7.10

Separate `librust-*-dev` packaging workspace aligned with
`https://salsa.debian.org/rust-team/debcargo-conf`.

See `docs/debcargo-packaging-plan.md` in the main `zirc` repository for the
exact wave order (Wave 1 -> Wave 2 -> Wave 3), local APT repo instructions,
and upstream Salsa Merge Request workflow.
EOF

echo "Overlay skeleton created at: $TARGET_DIR"
echo "Total crates initialized: $(( ${#WAVE1[@]} + ${#WAVE2[@]} + ${#WAVE3[@]} )) (Wave1=${#WAVE1[@]}, Wave2=${#WAVE2[@]}, Wave3=${#WAVE3[@]})"
echo "Next step: inside debian:trixie / ubuntu:26.04 / debian:sid run debcargo package --config src/<crate>/debian/debcargo.toml <crate> <version>"
