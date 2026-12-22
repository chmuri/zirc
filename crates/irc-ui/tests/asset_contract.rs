//! Static asset contract checks for `irc-ui` (offline, pure `std`).
//!
//! Verifies that every file under `assets/` is registered in `ASSET_TABLE`,
//! that classes used by HTML/JS have matching CSS rules, that the CSP `<meta>`
//! tag matches `CSP_HEADER`, and that no asset touches WebView storage.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use irc_ui::CSP_HEADER;
use irc_ui::assets::all_assets;

/// Classes that may be composed dynamically in JS or represent shell state.
///
/// They are allowed to be absent from the literal scan, but each one must
/// still resolve to an actual CSS selector.
const DYNAMIC_OR_SHELL_CLASSES: &[&str] = &[
    "sidebar-collapsed",
    "context-collapsed",
    "sidebar-open",
    "context-open",
    "is-active",
    "is-unread",
    "is-mention",
    "is-away",
    "is-online",
    "is-offline",
    "is-grouped",
    "is-date",
    "is-connected",
    "is-connecting",
    "is-disconnected",
    "is-error",
    "is-over-limit",
    "is-warn",
    "is-info",
    "is-dragging",
];

fn assets_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets")
}

fn read_asset(rel: &str) -> String {
    let path = assets_dir().join(rel);
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()))
}

/// Recursively collects files with forward-slash relative paths, sorted by path.
fn collect_files(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("failed to read directory {}: {err}", dir.display()));
    for entry in entries {
        let entry =
            entry.unwrap_or_else(|err| panic!("failed to read entry in {}: {err}", dir.display()));
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, root, out);
        } else {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel = rel
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel, path));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
}

fn list_assets() -> Vec<(String, PathBuf)> {
    let root = assets_dir();
    let mut files = Vec::new();
    collect_files(&root, &root, &mut files);
    files
}

fn list_js_assets() -> Vec<(String, String)> {
    list_assets()
        .into_iter()
        .filter(|(rel, _)| rel.ends_with(".js"))
        .map(|(rel, path)| {
            let content = fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
            (rel, content)
        })
        .collect()
}

fn is_plausible_class_token(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with('-')
        && !token.ends_with('-')
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn push_class_string(value: &str, out: &mut BTreeSet<String>) {
    for token in value.split_whitespace() {
        if is_plausible_class_token(token) {
            out.insert(token.to_owned());
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal JS lexer (identifier / string / template / punctuation tokens)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum JsToken {
    Ident(String),
    Str(String),
    Template(String),
    Punct(char),
}

fn skip_quoted(chars: &[char], i: &mut usize, quote: char) {
    *i += 1;
    while *i < chars.len() {
        let ch = chars[*i];
        if ch == '\\' && *i + 1 < chars.len() {
            *i += 2;
            continue;
        }
        if ch == quote {
            *i += 1;
            break;
        }
        *i += 1;
    }
}

fn skip_template_expression(chars: &[char], i: &mut usize) {
    let mut depth = 1usize;
    while *i < chars.len() && depth > 0 {
        let ch = chars[*i];
        if ch == '/' && *i + 1 < chars.len() && chars[*i + 1] == '/' {
            *i += 2;
            while *i < chars.len() && chars[*i] != '\n' {
                *i += 1;
            }
            continue;
        }
        if ch == '/' && *i + 1 < chars.len() && chars[*i + 1] == '*' {
            *i += 2;
            while *i + 1 < chars.len() && !(chars[*i] == '*' && chars[*i + 1] == '/') {
                *i += 1;
            }
            if *i + 1 < chars.len() {
                *i += 2;
            } else {
                *i = chars.len();
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            skip_quoted(chars, i, ch);
            continue;
        }
        if ch == '`' {
            skip_template_literal(chars, i);
            continue;
        }
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
        }
        *i += 1;
    }
}

fn skip_template_literal(chars: &[char], i: &mut usize) {
    // `*i` points at the opening backtick.
    *i += 1;
    while *i < chars.len() {
        let ch = chars[*i];
        if ch == '\\' && *i + 1 < chars.len() {
            *i += 2;
            continue;
        }
        if ch == '`' {
            *i += 1;
            break;
        }
        if ch == '$' && *i + 1 < chars.len() && chars[*i + 1] == '{' {
            *i += 2;
            skip_template_expression(chars, i);
            continue;
        }
        *i += 1;
    }
}

/// Lexes JS into tokens. Template expressions are skipped and replaced with a
/// space in the template's static text; class composition is dynamic there.
fn lex_js(src: &str) -> Vec<JsToken> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut tokens = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            if i + 1 < chars.len() {
                i += 2;
            } else {
                i = chars.len();
            }
            continue;
        }
        if c == '"' || c == '\'' {
            i += 1;
            let mut text = String::new();
            while i < chars.len() {
                let ch = chars[i];
                if ch == '\\' && i + 1 < chars.len() {
                    text.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                if ch == c {
                    i += 1;
                    break;
                }
                text.push(ch);
                i += 1;
            }
            tokens.push(JsToken::Str(text));
            continue;
        }
        if c == '`' {
            i += 1;
            let mut text = String::new();
            while i < chars.len() {
                let ch = chars[i];
                if ch == '\\' && i + 1 < chars.len() {
                    text.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                if ch == '`' {
                    i += 1;
                    break;
                }
                if ch == '$' && i + 1 < chars.len() && chars[i + 1] == '{' {
                    text.push(' ');
                    i += 2;
                    skip_template_expression(&chars, &mut i);
                    continue;
                }
                text.push(ch);
                i += 1;
            }
            tokens.push(JsToken::Template(text));
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' || c == '$' {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            tokens.push(JsToken::Ident(ident));
            continue;
        }
        tokens.push(JsToken::Punct(c));
        i += 1;
    }
    tokens
}

fn token_ident(token: Option<&JsToken>, expected: &str) -> bool {
    matches!(token, Some(JsToken::Ident(value)) if value == expected)
}

fn token_punct(token: Option<&JsToken>, expected: char) -> bool {
    matches!(token, Some(JsToken::Punct(value)) if *value == expected)
}

fn token_string(token: Option<&JsToken>) -> Option<&str> {
    match token {
        Some(JsToken::Str(value) | JsToken::Template(value)) => Some(value),
        _ => None,
    }
}

/// Collects literals that are direct operands of the expression starting at
/// `start` until a depth-0 terminator. Nested expressions (e.g. `|| "info"`)
/// are intentionally not treated as class names.
fn collect_expression_classes(
    tokens: &[JsToken],
    start: usize,
    stop_at_comma: bool,
    out: &mut BTreeSet<String>,
) {
    let mut depth = 0usize;
    let mut j = start;
    while j < tokens.len() {
        let token = &tokens[j];
        if depth == 0 {
            if token_punct(Some(token), ';') {
                break;
            }
            if token_punct(Some(token), ')') || (stop_at_comma && token_punct(Some(token), ',')) {
                break;
            }
            if let Some(value) = token_string(Some(token)) {
                push_class_string(value, out);
            }
        }
        match token {
            JsToken::Punct('(' | '[' | '{') => depth += 1,
            JsToken::Punct(')' | ']' | '}') => depth = depth.saturating_sub(1),
            _ => {}
        }
        j += 1;
    }
}

fn extract_js_classes(src: &str) -> BTreeSet<String> {
    let tokens = lex_js(src);
    let mut out = BTreeSet::new();
    for i in 0..tokens.len() {
        // `x.className = ...;`
        if token_ident(tokens.get(i), "className")
            && token_punct(tokens.get(i + 1), '=')
            && !token_punct(tokens.get(i + 2), '=')
        {
            collect_expression_classes(&tokens, i + 2, false, &mut out);
            continue;
        }

        // `element.classList.add("...")`, also remove/toggle/contains.
        if token_ident(tokens.get(i), "classList")
            && token_punct(tokens.get(i + 1), '.')
            && token_punct(tokens.get(i + 3), '(')
        {
            let is_known_method = matches!(
                tokens.get(i + 2),
                Some(JsToken::Ident(method))
                    if matches!(method.as_str(), "add" | "remove" | "toggle" | "contains")
            );
            if is_known_method {
                if let Some(value) = token_string(tokens.get(i + 4)) {
                    push_class_string(value, &mut out);
                }
                continue;
            }
        }

        // `el("tag", "class-a class-b", ...)`
        if token_ident(tokens.get(i), "el")
            && token_punct(tokens.get(i + 1), '(')
            && matches!(tokens.get(i + 2), Some(JsToken::Str(_)))
            && token_punct(tokens.get(i + 3), ',')
        {
            collect_expression_classes(&tokens, i + 4, true, &mut out);
            continue;
        }

        // `node.setAttribute("class", ...)`
        if token_ident(tokens.get(i), "setAttribute")
            && token_punct(tokens.get(i + 1), '(')
            && matches!(tokens.get(i + 2), Some(JsToken::Str(value)) if value == "class")
            && token_punct(tokens.get(i + 3), ',')
        {
            collect_expression_classes(&tokens, i + 4, false, &mut out);
        }
    }
    out
}

/// Reads explicit dynamic-class declarations from `// contract: ...` comments.
fn extract_contract_classes(src: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in src.lines() {
        if let Some((_, rest)) = line.split_once("// contract:") {
            push_class_string(rest.trim(), &mut out);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// HTML / CSS extraction
// ---------------------------------------------------------------------------

fn extract_html_classes(html: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for quote in ['"', '\''] {
        let needle = format!("class={quote}");
        let mut rest = html;
        while let Some(pos) = rest.find(&needle) {
            let after = &rest[pos + needle.len()..];
            let Some(end) = after.find(quote) else {
                break;
            };
            push_class_string(&after[..end], &mut out);
            rest = &after[end + 1..];
        }
    }
    out
}

fn strip_css_comments(css: &str) -> String {
    let chars: Vec<char> = css.chars().collect();
    let mut out = String::with_capacity(css.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            if i + 1 < chars.len() {
                i += 2;
            } else {
                i = chars.len();
            }
            out.push(' ');
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn collect_selector_classes(selector: &str, out: &mut BTreeSet<String>) {
    let chars: Vec<char> = selector.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '.' {
            let start = i + 1;
            let mut end = start;
            while end < chars.len()
                && (chars[end].is_ascii_alphanumeric() || chars[end] == '_' || chars[end] == '-')
            {
                end += 1;
            }
            if end > start && !chars[start].is_ascii_digit() {
                out.insert(chars[start..end].iter().collect());
            }
            i = end;
        } else {
            i += 1;
        }
    }
}

/// Extracts class selectors `.foo` only from CSS selector preludes.
fn extract_css_classes(css: &str) -> BTreeSet<String> {
    let stripped = strip_css_comments(css);
    let mut out = BTreeSet::new();
    let mut segment = String::new();
    for ch in stripped.chars() {
        match ch {
            '{' => {
                collect_selector_classes(&segment, &mut out);
                segment.clear();
            }
            '}' | ';' => segment.clear(),
            _ => segment.push(ch),
        }
    }
    out
}

fn read_all_css_classes() -> BTreeSet<String> {
    let mut classes = BTreeSet::new();
    for (rel, path) in list_assets() {
        if !rel.ends_with(".css") {
            continue;
        }
        let content = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        classes.extend(extract_css_classes(&content));
    }
    classes
}

// ---------------------------------------------------------------------------
// CSP meta extraction
// ---------------------------------------------------------------------------

fn parse_tag_attributes(tag: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = tag.chars().collect();
    let mut attrs = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || matches!(chars[i], '<' | '/' | '>')) {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() && !matches!(chars[i], '=' | '>' | '/') {
            i += 1;
        }
        if i == start {
            i += 1;
            continue;
        }
        let name: String = chars[start..i].iter().collect();
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < chars.len() && chars[i] == '=' {
            i += 1;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i < chars.len() && (chars[i] == '"' || chars[i] == '\'') {
                let quote = chars[i];
                i += 1;
                while i < chars.len() && chars[i] != quote {
                    value.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() {
                    i += 1;
                }
            } else {
                while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '>' {
                    value.push(chars[i]);
                    i += 1;
                }
            }
        }
        attrs.push((name.to_ascii_lowercase(), value));
    }
    attrs
}

fn extract_csp_meta_content(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(offset) = lower[search_from..].find("<meta") {
        let start = search_from + offset;
        let end = html[start..].find('>').map(|rel| start + rel)?;
        let tag = &html[start..end];
        let attrs = parse_tag_attributes(tag);
        let is_csp = attrs.iter().any(|(name, value)| {
            name == "http-equiv" && value.eq_ignore_ascii_case("Content-Security-Policy")
        });
        if is_csp {
            return attrs
                .into_iter()
                .find(|(name, _)| name == "content")
                .map(|(_, value)| value);
        }
        search_from = end + 1;
    }
    None
}

fn normalize_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------
// i18n dictionary / usage extraction
// ---------------------------------------------------------------------------

/// Dynamic key families allowed to be composed at runtime.
///
/// Every prefix must exist in both dictionaries and every dynamic `t(...)`
/// call must either start with one of these prefixes or reference a variable
/// assigned from one of them.
const DYNAMIC_I18N_PREFIXES: &[(&str, &str)] = &[
    (
        "notice.",
        "app.js noticeTranslation() composes notice.<notice_code>.<title|body> from Rust notice codes",
    ),
    (
        "status.",
        "layout.js STATUS_META passes status.<state> keys through t(meta.key)",
    ),
    (
        "chat.mode.",
        "app.js modeDescription() composes chat.mode.<mode-letter> from channel modes",
    ),
    (
        "commands.help.",
        "app.js parseHelpLine() composes commands.help.<slash-command> from /help output",
    ),
    (
        "layout.members.group.",
        "layout.js groupLabel()/groupRole() compose layout.members.group.<rank>.{label,role} from RANK_GROUPS",
    ),
    (
        "onboarding.preset.",
        "onboarding.js composes onboarding.preset.<preset.id> from the PRESETS table",
    ),
];

/// Dictionary keys kept for upcoming UI work and not referenced yet.
///
/// Keep this list minimal and remove entries once they are wired up.
const FUTURE_I18N_KEYS: &[(&str, &str)] = &[
    (
        "common.close",
        "reserved generic dismiss label for dialogs (current UI uses common.close_esc)",
    ),
    (
        "join.announce.joining",
        "reserved in-flight /join status announcement",
    ),
];

fn starts_with_chars(chars: &[char], at: usize, needle: &str) -> bool {
    for (offset, expected) in needle.chars().enumerate() {
        if chars.get(at + offset) != Some(&expected) {
            return false;
        }
    }
    true
}

fn parse_quoted_string(chars: &[char], cursor: &mut usize) -> Option<String> {
    let quote = *chars.get(*cursor)?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    *cursor += 1;
    let mut out = String::new();
    while *cursor < chars.len() {
        let ch = chars[*cursor];
        if ch == '\\' {
            let escaped = *chars.get(*cursor + 1)?;
            match escaped {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
            *cursor += 2;
            continue;
        }
        if ch == quote {
            *cursor += 1;
            return Some(out);
        }
        out.push(ch);
        *cursor += 1;
    }
    None
}

/// Extracts keys from `window.zircI18nDictionaries.<locale> = { ... };`.
fn parse_i18n_dictionary(rel: &str) -> BTreeMap<String, usize> {
    let source = read_asset(rel);
    let locale = if rel.ends_with("pl.js") { "pl" } else { "en" };
    let marker = format!("window.zircI18nDictionaries.{locale} = {{");
    let mut keys = BTreeMap::new();
    let mut in_body = false;
    for (idx, line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if !in_body {
            if trimmed.starts_with(&marker) {
                in_body = true;
            }
            continue;
        }
        if trimmed == "};" {
            break;
        }
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let chars: Vec<char> = trimmed.chars().collect();
        let mut cursor = 0usize;
        let Some(key) = parse_quoted_string(&chars, &mut cursor) else {
            panic!("{rel}:{line_no}: expected quoted dictionary key, got {trimmed:?}");
        };
        while cursor < chars.len() && chars[cursor].is_whitespace() {
            cursor += 1;
        }
        assert!(
            matches!(chars.get(cursor), Some(':')),
            "{rel}:{line_no}: missing ':' after dictionary key {key:?}"
        );
        if let Some(previous) = keys.insert(key.clone(), line_no) {
            panic!("{rel}:{line_no}: duplicate key {key:?} (first defined at line {previous})");
        }
    }
    assert!(in_body, "{rel}: missing `{marker}` dictionary header");
    assert!(!keys.is_empty(), "{rel}: dictionary contains no keys");
    keys
}

fn extract_html_i18n_keys(html: &str) -> Vec<(String, String, usize)> {
    let chars: Vec<char> = html.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    while i < chars.len() {
        if chars[i] == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if chars[i] == '<' && starts_with_chars(&chars, i, "<!--") {
            i += 4;
            while i < chars.len() && !starts_with_chars(&chars, i, "-->") {
                if chars[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i = if i < chars.len() { i + 3 } else { chars.len() };
            continue;
        }
        if starts_with_chars(&chars, i, "data-i18n") {
            let prev_ok = i == 0
                || !(chars[i - 1].is_ascii_alphanumeric() || matches!(chars[i - 1], '_' | '-'));
            let name_start = i;
            let mut j = i + "data-i18n".len();
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-'))
            {
                j += 1;
            }
            if prev_ok {
                let attr: String = chars[name_start..j].iter().collect();
                let mut k = j;
                while k < chars.len() && chars[k].is_whitespace() {
                    k += 1;
                }
                if k < chars.len() && chars[k] == '=' {
                    k += 1;
                    while k < chars.len() && chars[k].is_whitespace() {
                        k += 1;
                    }
                    let value = if k < chars.len() && (chars[k] == '"' || chars[k] == '\'') {
                        let quote = chars[k];
                        k += 1;
                        let value_start = k;
                        while k < chars.len() && chars[k] != quote {
                            k += 1;
                        }
                        let value: String = chars[value_start..k].iter().collect();
                        if k < chars.len() {
                            k += 1;
                        }
                        value
                    } else {
                        let value_start = k;
                        while k < chars.len() && !chars[k].is_whitespace() && chars[k] != '>' {
                            k += 1;
                        }
                        chars[value_start..k].iter().collect()
                    };
                    if !attr.ends_with("-skip") && !value.is_empty() {
                        out.push((attr, value, line));
                    }
                    line += chars[name_start..k]
                        .iter()
                        .filter(|&&ch| ch == '\n')
                        .count();
                    i = k;
                    continue;
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum I18nTokenKind {
    Ident(String),
    Str(String),
    Template { text: String, dynamic: bool },
    Punct(char),
}

#[derive(Debug, Clone)]
struct I18nToken {
    kind: I18nTokenKind,
    line: usize,
}

fn can_start_regex(prev: Option<&I18nTokenKind>) -> bool {
    match prev {
        None => true,
        Some(I18nTokenKind::Punct(ch)) => matches!(
            ch,
            '(' | '['
                | '{'
                | ','
                | ';'
                | ':'
                | '='
                | '!'
                | '?'
                | '&'
                | '|'
                | '+'
                | '-'
                | '*'
                | '%'
                | '<'
                | '>'
                | '~'
                | '^'
        ),
        Some(I18nTokenKind::Ident(word)) => matches!(
            word.as_str(),
            "return"
                | "typeof"
                | "case"
                | "in"
                | "of"
                | "delete"
                | "void"
                | "throw"
                | "new"
                | "else"
                | "do"
                | "instanceof"
                | "yield"
                | "await"
        ),
        _ => false,
    }
}

/// Lexes JS with line numbers, skipping comments and regex literals.
fn lex_i18n_js(src: &str) -> Vec<I18nToken> {
    let chars: Vec<char> = src.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut prev_kind: Option<I18nTokenKind> = None;
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i < chars.len() {
                if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    i += 2;
                    break;
                }
                if chars[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            continue;
        }
        if c == '/' && can_start_regex(prev_kind.as_ref()) {
            i += 1;
            let mut in_class = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch == '\\' && i + 1 < chars.len() {
                    i += 2;
                    continue;
                }
                if ch == '[' {
                    in_class = true;
                    i += 1;
                    continue;
                }
                if ch == ']' {
                    in_class = false;
                    i += 1;
                    continue;
                }
                if ch == '/' && !in_class {
                    i += 1;
                    break;
                }
                if ch == '\n' {
                    line += 1;
                    i += 1;
                    break;
                }
                i += 1;
            }
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            continue;
        }
        if c == '"' || c == '\'' {
            let start_line = line;
            let mut cursor = i;
            let value = parse_quoted_string(&chars, &mut cursor).unwrap_or_default();
            line += chars[i..cursor].iter().filter(|&&ch| ch == '\n').count();
            i = cursor;
            let kind = I18nTokenKind::Str(value);
            prev_kind = Some(kind.clone());
            tokens.push(I18nToken {
                kind,
                line: start_line,
            });
            continue;
        }
        if c == '`' {
            let start_line = line;
            i += 1;
            let mut text = String::new();
            let mut dynamic = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch == '\\' && i + 1 < chars.len() {
                    let escaped = chars[i + 1];
                    match escaped {
                        'n' => text.push('\n'),
                        'r' => text.push('\r'),
                        't' => text.push('\t'),
                        other => text.push(other),
                    }
                    i += 2;
                    continue;
                }
                if ch == '`' {
                    i += 1;
                    break;
                }
                if ch == '$' && i + 1 < chars.len() && chars[i + 1] == '{' {
                    dynamic = true;
                    // Flush the static template part before lexing the expression,
                    // so `t("key")` calls inside `${...}` are still collected.
                    let kind = I18nTokenKind::Template {
                        text: std::mem::take(&mut text),
                        dynamic: true,
                    };
                    tokens.push(I18nToken {
                        kind,
                        line: start_line,
                    });
                    let before = i;
                    i += 2;
                    let expr_start = i;
                    skip_template_expression(&chars, &mut i);
                    let expr_end = i.saturating_sub(1).max(expr_start);
                    let expr: String = chars[expr_start..expr_end].iter().collect();
                    let line_offset = line - 1;
                    let mut inner = lex_i18n_js(&expr);
                    for token in &mut inner {
                        token.line += line_offset;
                    }
                    tokens.extend(inner);
                    line += chars[before..i].iter().filter(|&&c| c == '\n').count();
                    continue;
                }
                if ch == '\n' {
                    line += 1;
                }
                text.push(ch);
                i += 1;
            }
            let kind = I18nTokenKind::Template { text, dynamic };
            prev_kind = Some(kind.clone());
            tokens.push(I18nToken {
                kind,
                line: start_line,
            });
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' || c == '$' {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            let kind = I18nTokenKind::Ident(ident);
            prev_kind = Some(kind.clone());
            tokens.push(I18nToken { kind, line });
            continue;
        }
        let kind = I18nTokenKind::Punct(c);
        prev_kind = Some(kind.clone());
        tokens.push(I18nToken { kind, line });
        i += 1;
    }
    tokens
}

struct I18nScanResult {
    static_keys: Vec<(String, usize)>,
    dynamic_errors: Vec<(usize, String)>,
}

fn has_dynamic_prefix(value: &str) -> bool {
    DYNAMIC_I18N_PREFIXES
        .iter()
        .any(|(prefix, _)| value.starts_with(prefix))
}

/// Rough shape check for flat `section.key` identifiers resolved through local helpers.
fn is_plausible_i18n_key(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || value.ends_with('.') || !value.contains('.') {
        return false;
    }
    value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
}

#[derive(Debug, Clone)]
struct LocalFunction {
    name: String,
    params: Vec<String>,
    body_start: usize,
    body_end: usize,
}

struct FunctionKeyData {
    param_values: Vec<BTreeSet<String>>,
    returned: BTreeSet<String>,
}

fn parse_local_functions(tokens: &[I18nToken]) -> Vec<LocalFunction> {
    let mut functions = Vec::new();
    for i in 0..tokens.len() {
        if !matches!(&tokens[i].kind, I18nTokenKind::Ident(word) if word == "function") {
            continue;
        }
        let Some(I18nToken {
            kind: I18nTokenKind::Ident(name),
            ..
        }) = tokens.get(i + 1)
        else {
            continue;
        };
        if !matches!(
            tokens.get(i + 2).map(|token| &token.kind),
            Some(I18nTokenKind::Punct('('))
        ) {
            continue;
        }
        let mut params = Vec::new();
        let mut j = i + 3;
        while j < tokens.len() {
            match &tokens[j].kind {
                I18nTokenKind::Ident(param) => params.push(param.clone()),
                I18nTokenKind::Punct(')') => {
                    j += 1;
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        if !matches!(
            tokens.get(j).map(|token| &token.kind),
            Some(I18nTokenKind::Punct('{'))
        ) {
            continue;
        }
        let body_start = j + 1;
        let mut depth = 1usize;
        let mut k = body_start;
        while k < tokens.len() && depth > 0 {
            match tokens[k].kind {
                I18nTokenKind::Punct('{') => depth += 1,
                I18nTokenKind::Punct('}') => depth -= 1,
                _ => {}
            }
            k += 1;
        }
        functions.push(LocalFunction {
            name: name.clone(),
            params,
            body_start,
            body_end: k.saturating_sub(1),
        });
    }
    functions
}

fn collect_call_args(tokens: &[I18nToken], open_paren: usize) -> Vec<Vec<usize>> {
    let mut args = Vec::new();
    let mut current = Vec::new();
    let mut depth = 0usize;
    let mut j = open_paren + 1;
    while j < tokens.len() {
        match &tokens[j].kind {
            I18nTokenKind::Punct('(' | '[' | '{') => {
                depth += 1;
                current.push(j);
            }
            I18nTokenKind::Punct(')' | ']' | '}') => {
                if depth == 0 && matches!(tokens[j].kind, I18nTokenKind::Punct(')')) {
                    if !current.is_empty() {
                        args.push(current);
                    }
                    break;
                }
                depth = depth.saturating_sub(1);
                current.push(j);
            }
            I18nTokenKind::Punct(',') if depth == 0 => {
                args.push(std::mem::take(&mut current));
            }
            _ => current.push(j),
        }
        j += 1;
    }
    args
}

fn single_literal_key(tokens: &[I18nToken], arg: &[usize]) -> Option<String> {
    if arg.len() != 1 {
        return None;
    }
    let key = match &tokens[arg[0]].kind {
        I18nTokenKind::Str(value) => value.clone(),
        I18nTokenKind::Template {
            text,
            dynamic: false,
        } => text.clone(),
        _ => return None,
    };
    is_plausible_i18n_key(&key).then_some(key)
}

fn analyze_local_functions(
    tokens: &[I18nToken],
) -> (Vec<LocalFunction>, BTreeMap<String, FunctionKeyData>) {
    let functions = parse_local_functions(tokens);
    let mut ident_positions: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, token) in tokens.iter().enumerate() {
        if let I18nTokenKind::Ident(name) = &token.kind {
            ident_positions.entry(name.clone()).or_default().push(idx);
        }
    }
    let mut data = BTreeMap::new();
    for function in &functions {
        let mut param_values: Vec<BTreeSet<String>> = vec![BTreeSet::new(); function.params.len()];
        if let Some(positions) = ident_positions.get(&function.name) {
            for &pos in positions {
                if pos > 0
                    && matches!(&tokens[pos - 1].kind, I18nTokenKind::Ident(word) if word == "function")
                {
                    continue;
                }
                if !matches!(
                    tokens.get(pos + 1).map(|token| &token.kind),
                    Some(I18nTokenKind::Punct('('))
                ) {
                    continue;
                }
                let args = collect_call_args(tokens, pos + 1);
                for (idx, arg) in args.iter().enumerate() {
                    if idx >= param_values.len() {
                        break;
                    }
                    if let Some(key) = single_literal_key(tokens, arg) {
                        param_values[idx].insert(key);
                    }
                }
            }
        }
        let mut returned = BTreeSet::new();
        let mut k = function.body_start;
        while k < function.body_end {
            if matches!(&tokens[k].kind, I18nTokenKind::Ident(word) if word == "return") {
                let mut j = k + 1;
                while j < function.body_end {
                    match &tokens[j].kind {
                        I18nTokenKind::Str(value) if is_plausible_i18n_key(value) => {
                            returned.insert(value.clone());
                        }
                        I18nTokenKind::Template {
                            text,
                            dynamic: false,
                        } if is_plausible_i18n_key(text) => {
                            returned.insert(text.clone());
                        }
                        I18nTokenKind::Punct(';' | '}') => break,
                        _ => {}
                    }
                    j += 1;
                }
            }
            k += 1;
        }
        data.insert(
            function.name.clone(),
            FunctionKeyData {
                param_values,
                returned,
            },
        );
    }
    (functions, data)
}

fn enclosing_function(functions: &[LocalFunction], token_index: usize) -> Option<&LocalFunction> {
    functions
        .iter()
        .filter(|function| token_index > function.body_start && token_index < function.body_end)
        .min_by_key(|function| function.body_end - function.body_start)
}

fn scan_js_i18n(rel: &str, src: &str) -> I18nScanResult {
    let tokens = lex_i18n_js(src);
    let (functions, function_data) = analyze_local_functions(&tokens);
    let mut prefix_vars = BTreeSet::new();
    for i in 0..tokens.len() {
        let is_decl = matches!(
            tokens.get(i).map(|token| &token.kind),
            Some(I18nTokenKind::Ident(word))
                if matches!(word.as_str(), "const" | "let" | "var")
        );
        if !is_decl {
            continue;
        }
        let Some(I18nToken {
            kind: I18nTokenKind::Ident(name),
            ..
        }) = tokens.get(i + 1)
        else {
            continue;
        };
        if !matches!(
            tokens.get(i + 2).map(|token| &token.kind),
            Some(I18nTokenKind::Punct('='))
        ) {
            continue;
        }
        let value = match tokens.get(i + 3).map(|token| &token.kind) {
            Some(I18nTokenKind::Str(value) | I18nTokenKind::Template { text: value, .. }) => {
                Some(value.as_str())
            }
            _ => None,
        };
        if value.is_some_and(has_dynamic_prefix) {
            prefix_vars.insert(name.clone());
        }
    }

    let mut static_keys = Vec::new();
    let mut dynamic_errors = Vec::new();
    for i in 0..tokens.len() {
        let Some(I18nToken {
            kind: I18nTokenKind::Ident(name),
            line,
        }) = tokens.get(i)
        else {
            continue;
        };
        if name != "t" {
            continue;
        }
        let prev = if i > 0 {
            tokens.get(i - 1).map(|token| &token.kind)
        } else {
            None
        };
        if matches!(prev, Some(I18nTokenKind::Ident(word)) if word == "function") {
            continue;
        }
        if matches!(prev, Some(I18nTokenKind::Punct('.'))) {
            let direct_i18n = i >= 2
                && matches!(
                    tokens.get(i - 2).map(|token| &token.kind),
                    Some(I18nTokenKind::Ident(obj)) if obj == "zircI18n"
                );
            if !direct_i18n {
                continue;
            }
        }
        if !matches!(
            tokens.get(i + 1).map(|token| &token.kind),
            Some(I18nTokenKind::Punct('('))
        ) {
            continue;
        }
        let Some(first) = tokens.get(i + 2) else {
            continue;
        };
        let next_after_first = tokens.get(i + 3).map(|token| &token.kind);
        let closes_argument = matches!(next_after_first, Some(I18nTokenKind::Punct(')' | ',')));
        let mut is_static = false;
        let mut dynamic_prefix_ok = false;
        match &first.kind {
            I18nTokenKind::Str(value) => {
                if closes_argument {
                    static_keys.push((value.clone(), *line));
                    is_static = true;
                } else if has_dynamic_prefix(value) {
                    dynamic_prefix_ok = true;
                }
            }
            I18nTokenKind::Template { text, dynamic } => {
                if !dynamic && closes_argument {
                    static_keys.push((text.clone(), *line));
                    is_static = true;
                } else if has_dynamic_prefix(text.trim_start()) {
                    dynamic_prefix_ok = true;
                }
            }
            I18nTokenKind::Ident(var) if prefix_vars.contains(var) => {
                dynamic_prefix_ok = true;
            }
            _ => {}
        }
        if is_static {
            continue;
        }
        if !dynamic_prefix_ok {
            let mut depth = 0usize;
            let mut j = i + 2;
            while j < tokens.len() {
                match &tokens[j].kind {
                    I18nTokenKind::Punct('(') => depth += 1,
                    I18nTokenKind::Punct(')') => {
                        if depth == 0 {
                            break;
                        }
                        depth -= 1;
                    }
                    I18nTokenKind::Ident(var) if depth == 0 && prefix_vars.contains(var) => {
                        dynamic_prefix_ok = true;
                    }
                    I18nTokenKind::Str(value) | I18nTokenKind::Template { text: value, .. }
                        if has_dynamic_prefix(value) =>
                    {
                        dynamic_prefix_ok = true;
                    }
                    _ => {}
                }
                j += 1;
            }
        }
        if !dynamic_prefix_ok {
            // Resolve `t(labelKey)` where `labelKey` is a parameter of a local
            // helper whose call sites pass literal keys.
            if let (
                Some(enclosing),
                Some(I18nToken {
                    kind: I18nTokenKind::Ident(arg_name),
                    ..
                }),
            ) = (enclosing_function(&functions, i), tokens.get(i + 2))
            {
                if let Some(param_index) = enclosing.params.iter().position(|p| p == arg_name) {
                    if let Some(data) = function_data.get(&enclosing.name) {
                        if let Some(values) = data.param_values.get(param_index) {
                            for value in values {
                                static_keys.push((value.clone(), *line));
                            }
                            if !values.is_empty() {
                                dynamic_prefix_ok = true;
                            }
                        }
                    }
                }
            }
        }
        if !dynamic_prefix_ok {
            // Resolve `t(stepTitleKey(state.step))` when the local helper returns
            // literal keys.
            if let Some(I18nToken {
                kind: I18nTokenKind::Ident(fn_name),
                ..
            }) = tokens.get(i + 2)
            {
                if matches!(
                    tokens.get(i + 3).map(|token| &token.kind),
                    Some(I18nTokenKind::Punct('('))
                ) {
                    if let Some(data) = function_data.get(fn_name) {
                        for value in &data.returned {
                            static_keys.push((value.clone(), *line));
                        }
                        if !data.returned.is_empty() {
                            dynamic_prefix_ok = true;
                        }
                    }
                }
            }
        }
        if !dynamic_prefix_ok && rel != "js/i18n.js" {
            let snippet = src
                .lines()
                .nth(line.saturating_sub(1))
                .unwrap_or("")
                .trim()
                .to_owned();
            dynamic_errors.push((*line, snippet));
        }
    }
    I18nScanResult {
        static_keys,
        dynamic_errors,
    }
}

fn collect_used_static_i18n_keys(html: &str) -> BTreeSet<String> {
    let mut used = BTreeSet::new();
    for (_, key, _) in extract_html_i18n_keys(html) {
        used.insert(key);
    }
    for (_, source) in list_js_assets() {
        let scan = scan_js_i18n("", &source);
        for (key, _) in scan.static_keys {
            used.insert(key);
        }
    }
    used
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn every_asset_file_is_embedded() {
    let disk_files = list_assets();
    let disk_paths: BTreeSet<String> = disk_files.iter().map(|(rel, _)| rel.clone()).collect();

    let mut embedded_paths = BTreeSet::new();
    for asset in all_assets() {
        assert!(
            embedded_paths.insert(asset.path.to_owned()),
            "duplicate path in ASSET_TABLE: {}",
            asset.path
        );
    }

    let missing_from_table: Vec<&String> = disk_paths.difference(&embedded_paths).collect();
    let stale_in_table: Vec<&String> = embedded_paths.difference(&disk_paths).collect();
    assert!(
        missing_from_table.is_empty() && stale_in_table.is_empty(),
        "ASSET_TABLE does not match assets/ directory\n  files missing from ASSET_TABLE: {missing_from_table:?}\n  paths in ASSET_TABLE without a file: {stale_in_table:?}"
    );

    for (rel, path) in &disk_files {
        let asset = all_assets()
            .iter()
            .find(|asset| asset.path == rel)
            .unwrap_or_else(|| panic!("no ASSET_TABLE entry for {rel}"));
        let disk_bytes =
            fs::read(path).unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        assert_eq!(
            asset.bytes,
            disk_bytes.as_slice(),
            "embedded bytes for {rel} differ from disk content"
        );
    }
}

#[test]
fn rebuilt_assets_are_registered_with_expected_content_types() {
    let expected = [
        ("index.html", "text/html; charset=utf-8"),
        ("js/app.js", "text/javascript; charset=utf-8"),
        ("js/chat.js", "text/javascript; charset=utf-8"),
        ("js/composer.js", "text/javascript; charset=utf-8"),
        ("js/icons.js", "text/javascript; charset=utf-8"),
        ("js/layout.js", "text/javascript; charset=utf-8"),
        ("js/onboarding.js", "text/javascript; charset=utf-8"),
        ("js/shortcuts.js", "text/javascript; charset=utf-8"),
        ("styles/tokens.css", "text/css; charset=utf-8"),
        ("styles/layout.css", "text/css; charset=utf-8"),
        ("styles/components.css", "text/css; charset=utf-8"),
        ("styles/a11y.css", "text/css; charset=utf-8"),
    ];
    for (path, content_type) in expected {
        let asset = all_assets()
            .iter()
            .find(|asset| asset.path == path)
            .unwrap_or_else(|| panic!("ASSET_TABLE is missing required asset {path}"));
        assert_eq!(
            asset.content_type, content_type,
            "unexpected content type for embedded asset {path}"
        );
        assert!(
            !asset.bytes.is_empty(),
            "embedded asset {path} must not be empty"
        );
    }
}

#[test]
fn html_js_classes_have_css_rules() {
    let css_classes = read_all_css_classes();
    assert!(
        !css_classes.is_empty(),
        "no class selectors found in assets/styles/*.css"
    );

    let mut failures = Vec::new();

    let html = read_asset("index.html");
    for class in extract_html_classes(&html) {
        if !css_classes.contains(&class) {
            failures.push(format!(
                "index.html: class `{class}` has no matching CSS rule"
            ));
        }
    }

    for (rel, source) in list_js_assets() {
        for class in extract_js_classes(&source) {
            if !css_classes.contains(&class) {
                failures.push(format!("{rel}: class `{class}` has no matching CSS rule"));
            }
        }
        for class in extract_contract_classes(&source) {
            if !css_classes.contains(&class) {
                failures.push(format!(
                    "{rel}: contract class `{class}` has no matching CSS rule"
                ));
            }
        }
    }

    for class in DYNAMIC_OR_SHELL_CLASSES {
        if !css_classes.contains(*class) {
            failures.push(format!(
                "test allowlist: dynamic/shell class `{class}` has no matching CSS rule"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "classes used in HTML/JS are missing CSS rules:\n{}",
        failures.join("\n")
    );
}

#[test]
fn csp_meta_matches_header() {
    let html = read_asset("index.html");
    let meta_content = extract_csp_meta_content(&html).expect(
        "index.html is missing <meta http-equiv=\"Content-Security-Policy\" content=\"...\">",
    );
    let expected = normalize_whitespace(CSP_HEADER);
    let actual = normalize_whitespace(&meta_content);
    assert_eq!(
        actual, expected,
        "CSP <meta> content in index.html must match irc_ui::CSP_HEADER"
    );
}

#[test]
fn no_web_storage_in_assets() {
    let forbidden = ["localStorage", "sessionStorage", "indexedDB"];
    let mut failures = Vec::new();
    for (rel, source) in list_js_assets() {
        for needle in forbidden {
            if source.contains(needle) {
                failures.push(format!(
                    "{rel}: forbidden WebView storage API `{needle}` (DECISIONS D5)"
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "WebView storage usage found in JS assets:\n{}",
        failures.join("\n")
    );
}

#[test]
fn i18n_dictionaries_have_identical_key_sets() {
    let pl = parse_i18n_dictionary("i18n/pl.js");
    let en = parse_i18n_dictionary("i18n/en.js");

    let mut failures = Vec::new();
    for (key, en_line) in &en {
        if !pl.contains_key(key) {
            failures.push(format!("missing in i18n/pl.js: `{key}` (en.js:{en_line})"));
        }
    }
    for (key, pl_line) in &pl {
        if !en.contains_key(key) {
            failures.push(format!("missing in i18n/en.js: `{key}` (pl.js:{pl_line})"));
        }
    }
    assert!(
        failures.is_empty(),
        "PL/EN dictionary key sets differ:\n{}",
        failures.join("\n")
    );
}

#[test]
fn html_data_i18n_attributes_reference_existing_keys() {
    let pl = parse_i18n_dictionary("i18n/pl.js");
    let en = parse_i18n_dictionary("i18n/en.js");
    let html = read_asset("index.html");
    let keys = extract_html_i18n_keys(&html);
    assert!(
        !keys.is_empty(),
        "expected data-i18n* attributes in index.html"
    );

    let mut failures = Vec::new();
    for (attr, key, line) in &keys {
        if !pl.contains_key(key) {
            failures.push(format!(
                "index.html:{line}: {attr}=\"{key}\" missing from i18n/pl.js"
            ));
        }
        if !en.contains_key(key) {
            failures.push(format!(
                "index.html:{line}: {attr}=\"{key}\" missing from i18n/en.js"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "HTML data-i18n attributes reference missing dictionary keys:\n{}",
        failures.join("\n")
    );
}

#[test]
fn js_i18n_keys_exist_and_dynamic_prefixes_are_allowlisted() {
    let pl = parse_i18n_dictionary("i18n/pl.js");
    let en = parse_i18n_dictionary("i18n/en.js");
    let mut failures = Vec::new();

    for (prefix, _) in DYNAMIC_I18N_PREFIXES {
        for (dict_rel, dict) in [("i18n/pl.js", &pl), ("i18n/en.js", &en)] {
            if !dict.keys().any(|key| key.starts_with(prefix)) {
                failures.push(format!(
                    "dynamic prefix `{prefix}` in the test allowlist has no keys in {dict_rel}"
                ));
            }
        }
    }

    for (rel, source) in list_js_assets() {
        let scan = scan_js_i18n(&rel, &source);
        for (key, line) in scan.static_keys {
            if !pl.contains_key(&key) {
                failures.push(format!(
                    "{rel}:{line}: t(\"{key}\") missing from i18n/pl.js"
                ));
            }
            if !en.contains_key(&key) {
                failures.push(format!(
                    "{rel}:{line}: t(\"{key}\") missing from i18n/en.js"
                ));
            }
        }
        for (line, snippet) in scan.dynamic_errors {
            failures.push(format!(
                "{rel}:{line}: dynamic t(...) call is not covered by DYNAMIC_I18N_PREFIXES: {snippet}"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "JS i18n keys/dynamic prefixes failed validation:\n{}",
        failures.join("\n")
    );
}

#[test]
fn every_i18n_dictionary_key_is_used_or_explicitly_future() {
    let pl = parse_i18n_dictionary("i18n/pl.js");
    let en = parse_i18n_dictionary("i18n/en.js");
    let html = read_asset("index.html");

    let mut used = collect_used_static_i18n_keys(&html);
    for (prefix, _) in DYNAMIC_I18N_PREFIXES {
        for key in pl.keys() {
            if key.starts_with(prefix) {
                used.insert(key.clone());
            }
        }
    }
    // Plural lookups append _one/_few/_many/_other at runtime in js/i18n.js.
    let base_used: Vec<String> = used.iter().cloned().collect();
    for key in base_used {
        for suffix in ["_one", "_few", "_many", "_other"] {
            let candidate = format!("{key}{suffix}");
            if pl.contains_key(&candidate) {
                used.insert(candidate);
            }
        }
    }

    let future: BTreeSet<&str> = FUTURE_I18N_KEYS.iter().map(|(key, _)| *key).collect();
    let mut failures = Vec::new();
    for (key, _) in FUTURE_I18N_KEYS {
        for (dict_rel, dict) in [("i18n/pl.js", &pl), ("i18n/en.js", &en)] {
            if !dict.contains_key(*key) {
                failures.push(format!(
                    "FUTURE_I18N_KEYS entry `{key}` is not present in {dict_rel} (stale allowlist)"
                ));
            }
        }
    }
    for (key, line) in &pl {
        if !used.contains(key) && !future.contains(key.as_str()) {
            failures.push(format!(
                "i18n/pl.js:{line}: key `{key}` is not referenced by HTML/JS and is not listed in FUTURE_I18N_KEYS"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "unused or stale i18n dictionary keys:\n{}",
        failures.join("\n")
    );
}

#[test]
fn native_webview_reload_menu_is_suppressed_by_app() {
    let app = read_asset("js/app.js");
    assert!(
        app.contains("installNativeMenuGuard"),
        "app.js must block the native WebView context menu with its Reload/Back entries"
    );
    assert!(
        app.contains("key === \"F5\"") && app.contains("key.toLowerCase() === \"r\""),
        "app.js must block browser reload shortcuts while the engine keeps running"
    );
    assert!(
        app.contains("function nativeMenuAllowed"),
        "editable fields keep their native copy/paste context menu"
    );
}
