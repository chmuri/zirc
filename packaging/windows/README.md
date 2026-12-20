# Pakowanie `zirc` dla Windows (szkielet Etapu 7C)

- **WebView:** systemowy **Microsoft Edge WebView2** (obecny domyślnie w Windows 10/11) podpięty za cechą `WebViewHost` w `crates/irc-ui/src/platform/windows_webview2.rs`.
- **TLS / Certyfikaty:** systemowy **Windows Certificate Store** przez `rustls-platform-verifier` (zero statycznych `webpki-roots`).
- **Ścieżki danych:** `%APPDATA%\zirc` (konfiguracja) i `%LOCALAPPDATA%\zirc` (logi i cache).
- **Artefakty docelowe (Etap 7C):** `zirc.exe.manifest` (PerMonitorV2 DPI, UTF-8), instalator MSI (WiX) lub NSIS z rejestracją `irc://` i `ircs://`, podpisywanie Authenticode (`signtool`).
