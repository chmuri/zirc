# Pakowanie `zirc` dla macOS (szkielet Etapu 7C)

- **WebView:** systemowy **WKWebView** (WebKit / AppKit) podpięty za cechą `WebViewHost` w `crates/irc-ui/src/platform/macos_wkwebview.rs`.
- **TLS / Certyfikaty:** systemowy **macOS Keychain** (`Security.framework`) przez `rustls-platform-verifier` (zero statycznych `webpki-roots`).
- **Ścieżki danych:** `~/Library/Application Support/zirc` i `~/Library/Caches/zirc`.
- **Artefakty docelowe (Etap 7C):** uniwersalny bundle `zirc.app` (`aarch64-apple-darwin` + `x86_64-apple-darwin`), `Info.plist` z `irc`/`ircs`, obraz `.dmg`, podpisywanie `codesign --options runtime` i notarializacja `notarytool`.
