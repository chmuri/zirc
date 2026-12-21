# Lokalny katalog emoji

- Dane: Unicode Emoji 15.1, plik `emoji-test.txt`, 2023-06-05.
- Pakiet źródłowy: Debian/Ubuntu `unicode-data` 15.1.0-1.
- Lokalna ścieżka źródłowa: `/usr/share/unicode/emoji/emoji-test.txt`.
- Licencja danych Unicode: Unicode Data Files and Software License; zobacz licencję pakietu/systemową dokumentację Unicode.
- Wybrane rekordy: wyłącznie status `fully-qualified`.
- Format: TSV `alias<TAB>sequence<TAB>category<TAB>tags<TAB>nsfw`.
- Nie pobieraj danych podczas build/test. Aktualizację wykonaj wyłącznie offline, przypinając ścieżkę źródłową i wersję w tym pliku oraz regenerując TSV deterministycznie.
- Część kropek nazwy jest zamieniona na `_`; nazwa katalogu to stabilny alias, nie claim pełnej nazwy CLDR.
- Fonty/konta emoji zależą od systemowego fonta; renderer musi zachować Unicode i tekstowy fallback.
