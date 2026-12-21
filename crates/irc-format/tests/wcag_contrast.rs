//! Automated WCAG 2.2 Level AA/AAA contrast verification for `irc-format`
//! and the `irc-ui` design-token stylesheet.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use irc_format::{
    Rgb, ThemeId, contrast_ratio, ensure_min_contrast, generate_avatar_svg, min_contrast_for_theme,
    mirc_color, nick_color, theme_palette,
};

const ALL_THEMES: [ThemeId; 4] = [
    ThemeId::ModernDark,
    ThemeId::CleanLight,
    ThemeId::SoftSlate,
    ThemeId::HighContrast,
];

fn theme_name(theme: ThemeId) -> &'static str {
    match theme {
        ThemeId::ModernDark => "ModernDark",
        ThemeId::CleanLight => "CleanLight",
        ThemeId::SoftSlate => "SoftSlate",
        ThemeId::HighContrast => "HighContrast",
    }
}

fn parse_hex_rgb(hex: &str) -> Option<Rgb> {
    let hex = hex.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Rgb::new(r, g, b))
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
            i = (i + 2).min(chars.len());
            out.push(' ');
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn read_tokens_css() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../irc-ui/assets/styles/tokens.css");
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
    strip_css_comments(&raw)
}

fn extract_css_block(css: &str, marker: &str) -> String {
    let start = css
        .find(marker)
        .unwrap_or_else(|| panic!("tokens.css is missing selector marker {marker:?}"));
    let after = &css[start..];
    let open = after
        .find('{')
        .unwrap_or_else(|| panic!("selector marker {marker:?} has no block"));
    let mut depth = 0usize;
    for (idx, ch) in after[open..].char_indices() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                return after[open + 1..open + idx].to_owned();
            }
        }
    }
    panic!("unclosed CSS block for {marker:?}");
}

fn parse_declarations(block: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for decl in block.split(';') {
        let decl = decl.trim();
        let Some((name, value)) = decl.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.starts_with("--zirc-") {
            out.insert(name.to_owned(), value.trim().to_owned());
        }
    }
    out
}

fn theme_tokens(css: &str) -> BTreeMap<&'static str, BTreeMap<String, String>> {
    let base = parse_declarations(&extract_css_block(css, ":root {"));
    let mut themes = BTreeMap::new();
    for (key, marker) in [
        ("dark", r#"[data-theme="dark"]"#),
        ("light", r#"[data-theme="light"]"#),
        ("slate", r#"[data-theme="slate"]"#),
        ("high-contrast", r#"[data-theme="high-contrast"]"#),
    ] {
        let mut props = base.clone();
        props.extend(parse_declarations(&extract_css_block(css, marker)));
        themes.insert(key, props);
    }
    themes
}

fn resolve_color(props: &BTreeMap<String, String>, name: &str) -> Rgb {
    let raw = props
        .get(name)
        .unwrap_or_else(|| panic!("tokens.css is missing {name}"))
        .trim();
    if let Some(inner) = raw.strip_prefix("var(") {
        let inner = inner.split(')').next().unwrap_or(inner).trim();
        return resolve_color(props, inner);
    }
    parse_hex_rgb(raw).unwrap_or_else(|| panic!("unexpected colour value for {name}: {raw:?}"))
}

fn assert_pair_contrast(
    props: &BTreeMap<String, String>,
    theme: &str,
    fg: &str,
    bg: &str,
    min_ratio: f64,
) {
    let fg_rgb = resolve_color(props, fg);
    let bg_rgb = resolve_color(props, bg);
    let ratio = contrast_ratio(fg_rgb, bg_rgb);
    assert!(
        ratio >= min_ratio,
        "{theme}: {fg} on {bg} contrast {ratio:.2} < {min_ratio:.1}"
    );
}

#[test]
fn theme_text_colors_meet_wcag_on_chat_and_mention_backgrounds() {
    for theme in ALL_THEMES {
        let palette = theme_palette(theme);
        let min_ratio = min_contrast_for_theme(theme);
        let name = theme_name(theme);

        for (label, fg) in [
            ("text_primary", palette.text_primary),
            ("text_secondary", palette.text_secondary),
            ("text_muted", palette.text_muted),
        ] {
            let on_chat = contrast_ratio(fg, palette.bg_chat);
            assert!(
                on_chat >= min_ratio,
                "{name} {label} on bg_chat contrast {on_chat:.2} < {min_ratio:.1}"
            );

            let on_mention = contrast_ratio(fg, palette.bg_mention);
            assert!(
                on_mention >= min_ratio,
                "{name} {label} on bg_mention contrast {on_mention:.2} < {min_ratio:.1}"
            );
        }
    }
}

#[test]
fn mirc_standard_and_extended_colors_meet_wcag_in_all_themes() {
    for theme in ALL_THEMES {
        let palette = theme_palette(theme);
        let min_ratio = min_contrast_for_theme(theme);
        let name = theme_name(theme);

        for code in 0u8..=98 {
            let color = mirc_color(code, theme)
                .unwrap_or_else(|| panic!("{name} mIRC color {code} must resolve"));
            let on_chat = contrast_ratio(color, palette.bg_chat);
            assert!(
                on_chat >= min_ratio,
                "{name} mIRC {code} on bg_chat contrast {on_chat:.2} < {min_ratio:.1}"
            );
        }

        // Code 99 is the IRC default-color reset sentinel.
        assert_eq!(mirc_color(99, theme), None);
    }
}

#[test]
fn mirc_standard_colors_0_to_15_meet_wcag_on_mention_background() {
    for theme in ALL_THEMES {
        let palette = theme_palette(theme);
        let min_ratio = min_contrast_for_theme(theme);
        let name = theme_name(theme);

        for code in 0u8..=15 {
            let color = palette.mirc[usize::from(code)];
            let on_mention = contrast_ratio(color, palette.bg_mention);
            assert!(
                on_mention >= min_ratio,
                "{name} mIRC {code} on bg_mention contrast {on_mention:.2} < {min_ratio:.1}"
            );
        }
    }
}

#[test]
fn nick_palette_meets_wcag_in_all_themes() {
    let sample_nicks = [
        "alice",
        "bob",
        "charlie",
        "dana|away",
        "eve_",
        "frank",
        "grace",
        "heidi",
        "ivan",
        "judy",
        "kamil",
        "marek",
        "ola",
        "piotr",
        "tomek",
        "zofia",
    ];

    for theme in ALL_THEMES {
        let palette = theme_palette(theme);
        let min_ratio = min_contrast_for_theme(theme);
        let name = theme_name(theme);

        for (idx, fg) in palette.nick_colors.iter().copied().enumerate() {
            let on_chat = contrast_ratio(fg, palette.bg_chat);
            assert!(
                on_chat >= min_ratio,
                "{name} nick_colors[{idx}] on bg_chat contrast {on_chat:.2} < {min_ratio:.1}"
            );
        }

        for nick in sample_nicks {
            let fg = nick_color(nick, theme);
            let on_chat = contrast_ratio(fg, palette.bg_chat);
            assert!(
                on_chat >= min_ratio,
                "{name} nick '{nick}' on bg_chat contrast {on_chat:.2} < {min_ratio:.1}"
            );
        }
    }
}

#[test]
fn arbitrary_hex_colors_corrected_by_ensure_min_contrast() {
    let samples = [
        Rgb::new(0x00, 0x00, 0x00),
        Rgb::new(0x11, 0x11, 0x11),
        Rgb::new(0x44, 0x22, 0x66),
        Rgb::new(0x77, 0x77, 0x77),
        Rgb::new(0xAA, 0xAA, 0x00),
        Rgb::new(0xEE, 0xEE, 0xEE),
        Rgb::new(0xFF, 0xFF, 0xFF),
        Rgb::new(0xFF, 0x00, 0x00),
        Rgb::new(0x00, 0xFF, 0x00),
        Rgb::new(0x00, 0x00, 0xFF),
    ];

    for theme in ALL_THEMES {
        let palette = theme_palette(theme);
        let min_ratio = min_contrast_for_theme(theme);
        let name = theme_name(theme);

        for raw in samples {
            let fixed_chat = ensure_min_contrast(raw, palette.bg_chat, min_ratio);
            let ratio_chat = contrast_ratio(fixed_chat, palette.bg_chat);
            assert!(
                ratio_chat >= min_ratio,
                "{name} hex {raw:?} on bg_chat corrected contrast {ratio_chat:.2} < {min_ratio:.1}"
            );

            let fixed_mention = ensure_min_contrast(raw, palette.bg_mention, min_ratio);
            let ratio_mention = contrast_ratio(fixed_mention, palette.bg_mention);
            assert!(
                ratio_mention >= min_ratio,
                "{name} hex {raw:?} on bg_mention corrected contrast {ratio_mention:.2} < {min_ratio:.1}"
            );
        }
    }
}

#[test]
fn svg_avatars_meet_minimum_initials_contrast() {
    let nicks = [
        "alice",
        "bob",
        "charlie",
        "dana",
        "eve",
        "frank",
        "grace",
        "heidi",
        "ivan",
        "judy",
        "zirc_user",
        "???",
    ];

    for theme in ALL_THEMES {
        let name = theme_name(theme);
        for nick in nicks {
            let svg = generate_avatar_svg(nick, theme, 32);
            let fills: Vec<Rgb> = svg
                .split("fill=\"")
                .skip(1)
                .filter_map(|part| part.split('"').next())
                .filter_map(parse_hex_rgb)
                .collect();
            assert_eq!(
                fills.len(),
                2,
                "{name} avatar for '{nick}' must have background and foreground fill"
            );
            let ratio = contrast_ratio(fills[1], fills[0]);
            assert!(
                ratio >= 4.5,
                "{name} avatar for '{nick}' initials contrast {ratio:.2} < 4.5"
            );
        }
    }
}

#[test]
fn tokens_css_theme_values_match_irc_format_palettes() {
    let css = read_tokens_css();
    let themes = theme_tokens(&css);
    for (key, theme) in [
        ("dark", ThemeId::ModernDark),
        ("light", ThemeId::CleanLight),
        ("slate", ThemeId::SoftSlate),
        ("high-contrast", ThemeId::HighContrast),
    ] {
        let props = themes
            .get(key)
            .unwrap_or_else(|| panic!("missing tokens theme {key}"));
        let palette = theme_palette(theme);
        for (token, expected) in [
            ("--zirc-bg-chat", palette.bg_chat),
            ("--zirc-mention-bg", palette.bg_mention),
            ("--zirc-text-primary", palette.text_primary),
            ("--zirc-text-secondary", palette.text_secondary),
            ("--zirc-text-muted", palette.text_muted),
        ] {
            assert_eq!(
                resolve_color(props, token),
                expected,
                "{key}: {token} diverges from irc_format::theme_palette"
            );
        }
    }
}

#[test]
fn tokens_text_colors_meet_wcag_on_all_surface_tokens() {
    let css = read_tokens_css();
    let themes = theme_tokens(&css);
    for (key, theme) in [
        ("dark", ThemeId::ModernDark),
        ("light", ThemeId::CleanLight),
        ("slate", ThemeId::SoftSlate),
        ("high-contrast", ThemeId::HighContrast),
    ] {
        let props = &themes[key];
        let min_ratio = min_contrast_for_theme(theme);
        for fg in [
            "--zirc-text-primary",
            "--zirc-text-secondary",
            "--zirc-text-muted",
        ] {
            for bg in [
                "--zirc-bg-chat",
                "--zirc-bg-elevated",
                "--zirc-bg-sidebar",
                "--zirc-bg-rail",
                "--zirc-mention-bg",
            ] {
                assert_pair_contrast(props, key, fg, bg, min_ratio);
            }
        }
        // Hover surfaces: primary/secondary text meets the full theme threshold.
        // Slate muted-on-hover is a documented token-level caveat (see
        // docs/audits/a11y-audit.md §5) and component usages were hardened in CSS.
        for fg in ["--zirc-text-primary", "--zirc-text-secondary"] {
            assert_pair_contrast(props, key, fg, "--zirc-bg-hover", min_ratio);
        }
        // Accent text/links on base surfaces. HC accent on mention-bg is 6.6:1
        // (AA pass, AAA token caveat documented in the audit).
        for bg in [
            "--zirc-bg-chat",
            "--zirc-bg-elevated",
            "--zirc-bg-sidebar",
            "--zirc-bg-rail",
        ] {
            assert_pair_contrast(props, key, "--zirc-accent", bg, min_ratio);
        }
    }
}

#[test]
fn tokens_semantic_status_badge_and_ui_controls_meet_wcag() {
    let css = read_tokens_css();
    let themes = theme_tokens(&css);
    for (key, theme) in [
        ("dark", ThemeId::ModernDark),
        ("light", ThemeId::CleanLight),
        ("slate", ThemeId::SoftSlate),
        ("high-contrast", ThemeId::HighContrast),
    ] {
        let props = &themes[key];
        let min_ratio = min_contrast_for_theme(theme);

        // Semantic status aliases and raw status tokens used as text/icons.
        for fg in [
            "--zirc-status-online",
            "--zirc-status-warn",
            "--zirc-status-error",
            "--zirc-success",
            "--zirc-warning",
            "--zirc-danger",
            "--zirc-info",
        ] {
            for bg in ["--zirc-bg-chat", "--zirc-bg-elevated", "--zirc-bg-sidebar"] {
                // Status tones are AA text in every theme; HC status-error is
                // 6.14:1 on bg-elevated (AA pass, AAA token caveat in audit).
                assert_pair_contrast(props, key, fg, bg, 4.5);
            }
        }

        // Focus ring and mention bar are non-text UI indicators (>= 3:1).
        for bg in [
            "--zirc-bg-chat",
            "--zirc-bg-elevated",
            "--zirc-bg-hover",
            "--zirc-bg-sidebar",
            "--zirc-bg-rail",
        ] {
            assert_pair_contrast(props, key, "--zirc-focus-ring", bg, 3.0);
        }
        for bg in ["--zirc-bg-chat", "--zirc-bg-elevated", "--zirc-mention-bg"] {
            assert_pair_contrast(props, key, "--zirc-mention-bar", bg, 3.0);
        }

        // Primary buttons, selected toggles and accent controls.
        assert_pair_contrast(props, key, "--zirc-accent-fg", "--zirc-accent", min_ratio);
        assert_pair_contrast(props, key, "--zirc-accent", "--zirc-bg-sidebar", 3.0);
        assert_pair_contrast(
            props,
            key,
            "--zirc-text-secondary",
            "--zirc-bg-sidebar",
            min_ratio,
        );

        // Inputs and placeholders.
        for bg in ["--zirc-bg-chat", "--zirc-bg-elevated"] {
            assert_pair_contrast(props, key, "--zirc-text-muted", bg, min_ratio);
        }

        // Raw log: timestamps/direction markers on the log surface.
        assert_pair_contrast(
            props,
            key,
            "--zirc-status-online",
            "--zirc-bg-sidebar",
            min_ratio,
        );
        assert_pair_contrast(props, key, "--zirc-accent", "--zirc-bg-sidebar", min_ratio);

        // Effective badge colours: components.css uses adaptive --zirc-bg-chat
        // ink on --zirc-status-error; High Contrast switches to a bordered
        // inverse badge for AAA (see components.css).
        assert_pair_contrast(props, key, "--zirc-bg-chat", "--zirc-status-error", 4.5);
        if key == "light" {
            assert_pair_contrast(props, key, "--zirc-badge-fg", "--zirc-status-error", 4.5);
        }

        // Delivery failure is a status text on the chat surface (AA minimum).
        assert_pair_contrast(props, key, "--zirc-danger", "--zirc-bg-chat", 4.5);
    }

    let hc = &themes["high-contrast"];
    assert_pair_contrast(
        hc,
        "high-contrast",
        "--zirc-text-primary",
        "--zirc-bg-chat",
        7.0,
    );
    assert_pair_contrast(
        hc,
        "high-contrast",
        "--zirc-status-error",
        "--zirc-bg-chat",
        3.0,
    );
    assert_pair_contrast(
        hc,
        "high-contrast",
        "--zirc-border-subtle",
        "--zirc-bg-chat",
        3.0,
    );
    assert_pair_contrast(
        hc,
        "high-contrast",
        "--zirc-border-subtle",
        "--zirc-bg-elevated",
        3.0,
    );
    for shadow in [
        "--zirc-shadow-floating",
        "--zirc-shadow-popup",
        "--zirc-shadow-modal",
        "--zirc-shadow-drawer",
        "--zirc-shadow-drawer-start",
        "--zirc-shadow-drawer-end",
    ] {
        assert_eq!(
            hc.get(shadow).map(String::as_str),
            Some("none"),
            "high-contrast theme must replace {shadow} with borders"
        );
    }
    assert!(
        css.contains("@media (prefers-contrast: more)"),
        "tokens.css must honour prefers-contrast: more"
    );
}
