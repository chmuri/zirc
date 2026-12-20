//! WCAG 2.2 luminance, contrast correction, theme palettes, and deterministic nick hashing.

use crate::{Rgb, ThemeId};

/// Curated WCAG-verified palette for a built-in theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    /// Main chat background (`--zirc-bg-chat`).
    pub bg_chat: Rgb,
    /// Mention highlight background (`--zirc-mention-bg`).
    pub bg_mention: Rgb,
    /// Primary text (`--zirc-text-primary`).
    pub text_primary: Rgb,
    /// Secondary text (`--zirc-text-secondary`).
    pub text_secondary: Rgb,
    /// Muted text (`--zirc-text-muted`).
    pub text_muted: Rgb,
    /// Harmonized mIRC colors `00..=15`.
    pub mirc: [Rgb; 16],
    /// Deterministic nick colors (16 entries).
    pub nick_colors: [Rgb; 16],
}

/// Computes W3C WCAG 2.2 relative luminance in `[0.0, 1.0]`.
#[must_use]
pub fn relative_luminance(color: Rgb) -> f64 {
    fn linearize(channel: u8) -> f64 {
        let srgb = f64::from(channel) / 255.0;
        if srgb <= 0.04045 {
            srgb / 12.92
        } else {
            ((srgb + 0.055) / 1.055).powf(2.4)
        }
    }

    0.2126 * linearize(color.r) + 0.7152 * linearize(color.g) + 0.0722 * linearize(color.b)
}

/// Computes W3C WCAG 2.2 contrast ratio in `[1.0, 21.0]`.
#[must_use]
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
    (lighter + 0.05) / (darker + 0.05)
}

/// Adjusts `fg` luminance toward white or black until `contrast_ratio(result, bg) >= min_ratio`.
///
/// Used for extended mIRC colors (`16..=98`) and arbitrary 24-bit hex (`0x04`) colors.
#[must_use]
pub fn ensure_min_contrast(fg: Rgb, bg: Rgb, min_ratio: f64) -> Rgb {
    if contrast_ratio(fg, bg) >= min_ratio {
        return fg;
    }

    let bg_lum = relative_luminance(bg);
    // Prefer moving away from background luminance: lighten on dark bg, darken on light bg.
    let target_light = bg_lum < 0.5;
    let first = blend_to_target(fg, bg, min_ratio, target_light);
    if contrast_ratio(first, bg) >= min_ratio {
        return first;
    }

    let fallback = blend_to_target(fg, bg, min_ratio, !target_light);
    if contrast_ratio(fallback, bg) >= contrast_ratio(first, bg) {
        fallback
    } else {
        first
    }
}

fn blend_to_target(fg: Rgb, bg: Rgb, min_ratio: f64, lighten: bool) -> Rgb {
    let target = if lighten { 255.0 } else { 0.0 };
    let mut low = 0.0_f64;
    let mut high = 1.0_f64;
    let mut best = if lighten {
        Rgb::new(255, 255, 255)
    } else {
        Rgb::new(0, 0, 0)
    };

    for _ in 0..16 {
        let mid = (low + high) * 0.5;
        let candidate = Rgb::new(
            lerp_u8(fg.r, target, mid),
            lerp_u8(fg.g, target, mid),
            lerp_u8(fg.b, target, mid),
        );
        if contrast_ratio(candidate, bg) >= min_ratio {
            best = candidate;
            high = mid;
        } else {
            low = mid;
        }
    }
    best
}

fn lerp_u8(from: u8, to: f64, t: f64) -> u8 {
    let val = f64::from(from) + (to - f64::from(from)) * t;
    val.round().clamp(0.0, 255.0) as u8
}

/// Returns the minimum WCAG contrast target for a theme.
#[must_use]
pub const fn min_contrast_for_theme(theme: ThemeId) -> f64 {
    match theme {
        ThemeId::HighContrast => 7.0,
        ThemeId::ModernDark | ThemeId::CleanLight | ThemeId::SoftSlate => 4.5,
    }
}

/// Returns the full palette for one of the 4 built-in themes.
#[must_use]
pub const fn theme_palette(theme: ThemeId) -> ThemePalette {
    match theme {
        ThemeId::ModernDark => MODERN_DARK_PALETTE,
        ThemeId::CleanLight => CLEAN_LIGHT_PALETTE,
        ThemeId::SoftSlate => SOFT_SLATE_PALETTE,
        ThemeId::HighContrast => HIGH_CONTRAST_PALETTE,
    }
}

const MODERN_DARK_PALETTE: ThemePalette = ThemePalette {
    bg_chat: Rgb::new(0x1E, 0x22, 0x2B),
    bg_mention: Rgb::new(0x3A, 0x2D, 0x16),
    text_primary: Rgb::new(0xED, 0xF1, 0xF7),
    text_secondary: Rgb::new(0xB2, 0xBC, 0xCB),
    text_muted: Rgb::new(0x8F, 0x9B, 0xB0),
    mirc: [
        Rgb::new(0xED, 0xF1, 0xF7), // 00 White
        Rgb::new(0x9B, 0xA7, 0xBC), // 01 Black (lifted for dark bg)
        Rgb::new(0x7A, 0xA8, 0xFF), // 02 Blue
        Rgb::new(0x4A, 0xDE, 0x96), // 03 Green
        Rgb::new(0xFF, 0x76, 0x85), // 04 Red
        Rgb::new(0xE0, 0x91, 0x72), // 05 Brown
        Rgb::new(0xCF, 0x8B, 0xFF), // 06 Magenta
        Rgb::new(0xF5, 0xA6, 0x5B), // 07 Orange
        Rgb::new(0xEE, 0xD1, 0x6B), // 08 Yellow
        Rgb::new(0x7B, 0xE8, 0x9A), // 09 Light Green
        Rgb::new(0x4F, 0xD1, 0xC5), // 10 Cyan
        Rgb::new(0x7C, 0xE3, 0xF5), // 11 Light Cyan
        Rgb::new(0x89, 0xC2, 0xFF), // 12 Light Blue
        Rgb::new(0xFF, 0x8D, 0xC7), // 13 Pink
        Rgb::new(0xA6, 0xB1, 0xC4), // 14 Grey
        Rgb::new(0xCB, 0xD4, 0xE3), // 15 Light Grey
    ],
    nick_colors: [
        Rgb::new(0x7A, 0xA8, 0xFF),
        Rgb::new(0x4A, 0xDE, 0x96),
        Rgb::new(0xFF, 0x76, 0x85),
        Rgb::new(0xF5, 0xA6, 0x5B),
        Rgb::new(0xCF, 0x8B, 0xFF),
        Rgb::new(0x4F, 0xD1, 0xC5),
        Rgb::new(0xEE, 0xD1, 0x6B),
        Rgb::new(0xFF, 0x8D, 0xC7),
        Rgb::new(0x89, 0xC2, 0xFF),
        Rgb::new(0x7B, 0xE8, 0x9A),
        Rgb::new(0xE0, 0x91, 0x72),
        Rgb::new(0x7C, 0xE3, 0xF5),
        Rgb::new(0xB8, 0xA1, 0xFF),
        Rgb::new(0xF2, 0x8B, 0x82),
        Rgb::new(0x6D, 0xE0, 0xB8),
        Rgb::new(0xE6, 0xC1, 0x7A),
    ],
};

const CLEAN_LIGHT_PALETTE: ThemePalette = ThemePalette {
    bg_chat: Rgb::new(0xFF, 0xFF, 0xFF),
    bg_mention: Rgb::new(0xFF, 0xF3, 0xD6),
    text_primary: Rgb::new(0x18, 0x20, 0x2C),
    text_secondary: Rgb::new(0x49, 0x54, 0x67),
    text_muted: Rgb::new(0x57, 0x63, 0x78),
    mirc: [
        Rgb::new(0x57, 0x63, 0x78), // 00 White (safe grey on light bg)
        Rgb::new(0x18, 0x20, 0x2C), // 01 Black
        Rgb::new(0x1D, 0x4E, 0xD8), // 02 Blue
        Rgb::new(0x15, 0x7A, 0x49), // 03 Green
        Rgb::new(0xC8, 0x1E, 0x3A), // 04 Red
        Rgb::new(0x8F, 0x3D, 0x1E), // 05 Brown
        Rgb::new(0x7E, 0x22, 0xCE), // 06 Magenta
        Rgb::new(0x9A, 0x45, 0x05), // 07 Orange (darkened for >= 4.5 on mention bg)
        Rgb::new(0x7A, 0x55, 0x00), // 08 Yellow
        Rgb::new(0x16, 0x6F, 0x31), // 09 Light Green
        Rgb::new(0x0D, 0x66, 0x5F), // 10 Cyan
        Rgb::new(0x0C, 0x63, 0x7A), // 11 Light Cyan
        Rgb::new(0x1A, 0x56, 0xC4), // 12 Light Blue
        Rgb::new(0xAD, 0x14, 0x52), // 13 Pink
        Rgb::new(0x4A, 0x55, 0x68), // 14 Grey
        Rgb::new(0x55, 0x62, 0x76), // 15 Light Grey
    ],
    nick_colors: [
        Rgb::new(0x1D, 0x4E, 0xD8),
        Rgb::new(0x15, 0x7A, 0x49),
        Rgb::new(0xB9, 0x1C, 0x3A),
        Rgb::new(0x9A, 0x45, 0x05),
        Rgb::new(0x7E, 0x22, 0xCE),
        Rgb::new(0x0D, 0x66, 0x5F),
        Rgb::new(0x7A, 0x55, 0x00),
        Rgb::new(0xAD, 0x14, 0x52),
        Rgb::new(0x1A, 0x56, 0xC4),
        Rgb::new(0x16, 0x6F, 0x31),
        Rgb::new(0x8F, 0x3D, 0x1E),
        Rgb::new(0x0C, 0x63, 0x7A),
        Rgb::new(0x5B, 0x21, 0xB6),
        Rgb::new(0xA6, 0x26, 0x26),
        Rgb::new(0x0F, 0x6B, 0x4E),
        Rgb::new(0x6D, 0x4C, 0x0B),
    ],
};

const SOFT_SLATE_PALETTE: ThemePalette = ThemePalette {
    bg_chat: Rgb::new(0x24, 0x2B, 0x3D),
    bg_mention: Rgb::new(0x3D, 0x32, 0x1B),
    text_primary: Rgb::new(0xE8, 0xED, 0xF6),
    text_secondary: Rgb::new(0xAE, 0xB9, 0xCE),
    text_muted: Rgb::new(0x92, 0xA0, 0xBA),
    mirc: [
        Rgb::new(0xE8, 0xED, 0xF6), // 00 White
        Rgb::new(0xA5, 0xB3, 0xCC), // 01 Black
        Rgb::new(0x86, 0xB3, 0xFF), // 02 Blue
        Rgb::new(0x5B, 0xE6, 0xA3), // 03 Green
        Rgb::new(0xFF, 0x85, 0x92), // 04 Red
        Rgb::new(0xEA, 0x9E, 0x80), // 05 Brown
        Rgb::new(0xD6, 0x99, 0xFF), // 06 Magenta
        Rgb::new(0xF8, 0xB0, 0x6B), // 07 Orange
        Rgb::new(0xF2, 0xD8, 0x77), // 08 Yellow
        Rgb::new(0x85, 0xEE, 0xA3), // 09 Light Green
        Rgb::new(0x5D, 0xDB, 0xD0), // 10 Cyan
        Rgb::new(0x88, 0xEA, 0xF8), // 11 Light Cyan
        Rgb::new(0x96, 0xCA, 0xFF), // 12 Light Blue
        Rgb::new(0xFF, 0x99, 0xCE), // 13 Pink
        Rgb::new(0xAE, 0xB9, 0xCE), // 14 Grey
        Rgb::new(0xCF, 0xD8, 0xE8), // 15 Light Grey
    ],
    nick_colors: [
        Rgb::new(0x86, 0xB3, 0xFF),
        Rgb::new(0x5B, 0xE6, 0xA3),
        Rgb::new(0xFF, 0x85, 0x92),
        Rgb::new(0xF8, 0xB0, 0x6B),
        Rgb::new(0xD6, 0x99, 0xFF),
        Rgb::new(0x5D, 0xDB, 0xD0),
        Rgb::new(0xF2, 0xD8, 0x77),
        Rgb::new(0xFF, 0x99, 0xCE),
        Rgb::new(0x96, 0xCA, 0xFF),
        Rgb::new(0x85, 0xEE, 0xA3),
        Rgb::new(0xEA, 0x9E, 0x80),
        Rgb::new(0x88, 0xEA, 0xF8),
        Rgb::new(0xC2, 0xAD, 0xFF),
        Rgb::new(0xF7, 0x98, 0x90),
        Rgb::new(0x78, 0xE8, 0xC2),
        Rgb::new(0xEE, 0xCB, 0x88),
    ],
};

const HIGH_CONTRAST_PALETTE: ThemePalette = ThemePalette {
    bg_chat: Rgb::new(0x00, 0x00, 0x00),
    bg_mention: Rgb::new(0x33, 0x29, 0x00),
    text_primary: Rgb::new(0xFF, 0xFF, 0xFF),
    text_secondary: Rgb::new(0xF0, 0xF0, 0xF0),
    text_muted: Rgb::new(0xD6, 0xD6, 0xD6),
    mirc: [
        Rgb::new(0xFF, 0xFF, 0xFF), // 00 White
        Rgb::new(0xCC, 0xCC, 0xCC), // 01 Black (high contrast on black)
        Rgb::new(0x80, 0xC8, 0xFF), // 02 Blue
        Rgb::new(0x66, 0xFF, 0xA3), // 03 Green
        Rgb::new(0xFF, 0xA3, 0xAC), // 04 Red (WCAG AAA >= 7:1 on mention bg)
        Rgb::new(0xFF, 0xB8, 0x8C), // 05 Brown
        Rgb::new(0xE0, 0xA8, 0xFF), // 06 Magenta
        Rgb::new(0xFF, 0xC8, 0x70), // 07 Orange
        Rgb::new(0xFF, 0xF0, 0x66), // 08 Yellow
        Rgb::new(0x99, 0xFF, 0xAA), // 09 Light Green
        Rgb::new(0x66, 0xF2, 0xE8), // 10 Cyan
        Rgb::new(0x99, 0xF5, 0xFF), // 11 Light Cyan
        Rgb::new(0x99, 0xD6, 0xFF), // 12 Light Blue
        Rgb::new(0xFF, 0xA8, 0xD8), // 13 Pink
        Rgb::new(0xC8, 0xC8, 0xC8), // 14 Grey
        Rgb::new(0xE8, 0xE8, 0xE8), // 15 Light Grey
    ],
    nick_colors: [
        Rgb::new(0x80, 0xC8, 0xFF),
        Rgb::new(0x66, 0xFF, 0xA3),
        Rgb::new(0xFF, 0x94, 0x9E),
        Rgb::new(0xFF, 0xC8, 0x70),
        Rgb::new(0xE0, 0xA8, 0xFF),
        Rgb::new(0x66, 0xF2, 0xE8),
        Rgb::new(0xFF, 0xF0, 0x66),
        Rgb::new(0xFF, 0xA8, 0xD8),
        Rgb::new(0x99, 0xD6, 0xFF),
        Rgb::new(0x99, 0xFF, 0xAA),
        Rgb::new(0xFF, 0xB8, 0x8C),
        Rgb::new(0x99, 0xF5, 0xFF),
        Rgb::new(0xD4, 0xBA, 0xFF),
        Rgb::new(0xFF, 0xAA, 0x99),
        Rgb::new(0x88, 0xFF, 0xCC),
        Rgb::new(0xFF, 0xE0, 0x99),
    ],
};

/// Resolves an mIRC color code (`0..=98`) for the given theme, applying WCAG correction
/// for extended colors (`16..=98`).
#[must_use]
pub fn mirc_color(code: u8, theme: ThemeId) -> Option<Rgb> {
    let palette = theme_palette(theme);
    if code < 16 {
        return palette.mirc.get(usize::from(code)).copied();
    }
    if code == 99 {
        return None;
    }
    let raw = extended_mirc_color(code)?;
    Some(ensure_min_contrast(
        raw,
        palette.bg_chat,
        min_contrast_for_theme(theme),
    ))
}

/// Standard extended mIRC color table (`16..=98`).
#[must_use]
fn extended_mirc_color(code: u8) -> Option<Rgb> {
    const TABLE: [u32; 83] = [
        0x470000, 0x472100, 0x474700, 0x324700, 0x004700, 0x00472C, 0x004747, 0x002747, 0x000047,
        0x2E0047, 0x470047, 0x47002A, 0x740000, 0x743A00, 0x747400, 0x517400, 0x007400, 0x007449,
        0x007474, 0x004074, 0x000074, 0x4B0074, 0x740074, 0x740045, 0xB50000, 0xB56300, 0xB5B500,
        0x7DB500, 0x00B500, 0x00B571, 0x00B5B5, 0x0063B5, 0x0000B5, 0x7500B5, 0xB500B5, 0xB5006B,
        0xFF0000, 0xFF8C00, 0xFFFF00, 0xB2FF00, 0x00FF00, 0x00FFA0, 0x00FFFF, 0x008CFF, 0x0000FF,
        0xA500FF, 0xFF00FF, 0xFF0098, 0xFF5959, 0xFFB459, 0xFFFF71, 0xCFFF60, 0x6FFF6F, 0x65FFC9,
        0x6DFFFF, 0x59B4FF, 0x5959FF, 0xC459FF, 0xFF66FF, 0xFF59BC, 0xFF9C9C, 0xFFD39C, 0xFFFF9C,
        0xE2FF9C, 0x9CFF9C, 0x9CFFDB, 0x9CFFFF, 0x9CD3FF, 0x9C9CFF, 0xDC9CFF, 0xFF9CFF, 0xFF94D3,
        0x000000, 0x131313, 0x282828, 0x363636, 0x4D4D4D, 0x656565, 0x818181, 0x9F9F9F, 0xBCBCBC,
        0xE2E2E2, 0xFFFFFF,
    ];
    let idx = usize::from(code.checked_sub(16)?);
    let hex = *TABLE.get(idx)?;
    Some(Rgb::new(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    ))
}

/// Normalizes a nickname for deterministic color hashing:
/// strips trailing `|away` style suffix and trailing `_` characters, then ASCII case-folds.
#[must_use]
pub fn normalize_nick(nick: &str) -> String {
    let base = nick.split('|').next().unwrap_or(nick);
    let trimmed = base.trim_end_matches('_');
    let chosen = if trimmed.is_empty() { base } else { trimmed };
    chosen.to_ascii_lowercase()
}

/// Computes a deterministic 64-bit FNV-1a hash of the normalized nickname.
#[must_use]
pub fn hash_nick_fnv1a(nick: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    let normalized = normalize_nick(nick);
    let mut hash = OFFSET_BASIS;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Returns a deterministic WCAG-verified color for a nickname in the given theme.
#[must_use]
pub fn nick_color(nick: &str, theme: ThemeId) -> Rgb {
    let palette = theme_palette(theme);
    let idx = (hash_nick_fnv1a(nick) % 16) as usize;
    palette
        .nick_colors
        .get(idx)
        .copied()
        .unwrap_or(palette.text_primary)
}
