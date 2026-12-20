//! Automated WCAG 2.2 Level AA/AAA contrast verification for `irc-format`.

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
