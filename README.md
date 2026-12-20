# zirc

[![GitHub Pages](https://img.shields.io/badge/website-chmuri.github.io%2Fzirc-5a7fff)](https://chmuri.github.io/zirc/)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-3ddc97)](LICENSE)
[![Debian 13](https://img.shields.io/badge/Debian-13%20(trixie)-d70a53)](debian/)
[![Ubuntu 26.04](https://img.shields.io/badge/Ubuntu-26.04%20LTS%20(resolute)-e95420)](docs/ubuntu-packaging.md)

**zirc** is a modern, lightweight, Slack-like **IRCv3** desktop client written in Rust — a spiritual successor to HexChat designed for everyday users and strict Linux distribution packaging.

- **Website & interactive preview:** <https://chmuri.github.io/zirc/>
- **Source code:** <https://github.com/chmuri/zirc>
- **License:** `GPL-3.0-or-later`

---

## Highlights

- **Modern 4-zone Slack-like UI** — server rail, collapsible channel/DM sidebar, virtualized chat timeline with message coalescing, deterministic offline SVG avatars, reply threads (`+draft/reply`), emoji reactions (`+draft/react`), typing indicators (`+typing`), and a collapsible member list.
- **Zero-Bloat Core** — `irc-proto`, `irc-format`, `irc-store`, `irc-core`, and `irc-testkit` have **zero external dependencies** (`std` only), `#![forbid(unsafe_code)]`, and no `tokio`.
- **Native System WebView (No Electron)** — powered by `dioxus-desktop` (`tao` + `wry`) using the OS WebView (`WebKitGTK` on Linux, `WebView2` on Windows, `WKWebView` on macOS). The Debian 13 binary package is only **381 KB**.
- **Security by Default** — `rustls 0.23` (`ring`) with **`rustls-platform-verifier`** (system OS certificate store, never `webpki-roots`), strict CSP (`default-src 'none'; connect-src 'none'`), zero `innerHTML` with untrusted IRC data, and redacted secrets in `Debug`.
- **Accessibility (WCAG 2.2 AA)** — 4 contrast-verified themes (**Modern Dark**, **Clean Light**, **Twilight**, **High Contrast**), full keyboard navigation (`Ctrl+K`, `Ctrl+F`, `Alt+↑/↓`, `Escape`), `dir="auto"` BiDi support, and system fonts only.
- **Debian-First Packaging** — DFSG-clean, offline builds (`--offline`), no vendoring, ready for `debcargo` / `dh-cargo` and `salsa.debian.org/rust-team/debcargo-conf`.

---

## Architecture

| Crate | External Deps | Responsibility |
| --- | --- | --- |
| `crates/irc-proto` | **0** | Zero-copy RFC 1459/2812 + IRCv3 parser/serializer, tag escaping, legacy charset fallback |
| `crates/irc-format` | **0** | mIRC/hex color parser, URL/nick/channel tokenizer, HTML escaping, nick hash, WCAG 2.2 palettes & SVG avatars |
| `crates/irc-store` | **0** | Custom config parser/writer, atomic saves (`write → fsync → rename`), XDG/OS paths, log rotation |
| `crates/irc-core` | **0** | Network/channel/user state machines, chunked scrollback ring buffer, BMH search, fuzzy quick-switcher (`Ctrl+K`) |
| `crates/irc-testkit` | **0** *(dev-only)* | Deterministic loopback mock IRCv3 server (`127.0.0.1:0`), burst/fault/XSS/UTF-8 test scenarios |
| `crates/irc-client` | `rustls`, `rustls-platform-verifier`, `rustls-pki-types` | Thread-based TCP/TLS engine (no `tokio`), CAP/SASL, Token Bucket flood control, reconnect with jitter, event batching |
| `crates/irc-ui` | `dioxus-desktop` | Desktop shell hosting embedded static assets behind `zirc://app/`, strict CSP, JS IPC bridge |

---

## Supported IRCv3 Extensions

`cap-notify`, `sasl` (`PLAIN`, `EXTERNAL`), `message-tags`, `msgid`, `server-time`, `echo-message`, `labeled-response`, `batch`, `chathistory`, `account-tag`, `account-notify`, `away-notify`, `extended-join`, `setname`, `+draft/reply`, `+draft/react`, `+typing`, `standard-replies`.

---

## Quick Start & Verification

```bash
git clone https://github.com/chmuri/zirc.git
cd zirc
./scripts/verify.sh
```

`./scripts/verify.sh` runs formatting (`cargo fmt --all -- --check`), strict Clippy (`-D warnings`), and the full offline test suite (`cargo test --workspace --offline`).

### Building the Debian / Ubuntu Package

With the required `librust-*-dev` packages installed (from Debian Sid/Testing or the `zirc-debian-rust` overlay):

```bash
dpkg-buildpackage -us -uc -b
lintian --info --display-info ../zirc_*.deb
```

- **Debian 13 (`trixie`):** verified build (`zirc_0.1.0-1_amd64.deb`, **381 KB**), `lintian`: **0 errors**.
- **Ubuntu 26.04 LTS (`resolute`):** verified `apt-get build-dep` and `.deb` build using `rustls-platform-verifier 0.6`.

---

## Keyboard Shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+K` | Fuzzy quick-switcher (networks, channels, DMs) |
| `Ctrl+F` | Search channel history |
| `Alt+↑` / `Alt+↓` | Previous / next channel |
| `Escape` | Close modal, thread drawer, or reply preview |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Zoom in / out / reset |

---

## Contributing & Packaging

- **Code, comments, commit messages, and public docs:** English.
- **Debian packaging:** `debian/` (`control`, `rules`, `copyright` DEP-5, `changelog`, `watch`, `zirc.manpages`).
- **Missing Rust crates for Debian/Ubuntu:** maintained as separate `librust-*-dev` `debcargo` packages intended for Merge Requests to `salsa.debian.org/rust-team/debcargo-conf`.

---

## License

Copyright © 2026 chmuri. Licensed under the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`). See [LICENSE](LICENSE) for full terms.
