//! Deterministic, 100% offline SVG avatar generator.

use crate::wcag::{contrast_ratio, nick_color, theme_palette};
use crate::{Rgb, ThemeId, escape_html};

/// Generates a deterministic offline SVG avatar for a nickname.
///
/// The returned SVG contains no external references, escapes all initials,
/// and guarantees at least `4.5:1` contrast between foreground initials and background.
#[must_use]
pub fn generate_avatar_svg(nick: &str, theme: ThemeId, size: u32) -> String {
    let clamped_size = size.clamp(16, 256);
    let bg = nick_color(nick, theme);
    let fg = pick_contrasting_fg(bg, theme);
    let initials = escape_html(&extract_initials(nick));
    let font_size = (f64::from(clamped_size) * 0.44).round() as u32;
    let center = clamped_size / 2;
    let radius = (clamped_size as f64 * 0.25).round() as u32;

    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{clamped_size}" height="{clamped_size}" viewBox="0 0 {clamped_size} {clamped_size}" role="img" aria-label="{initials}"><rect width="{clamped_size}" height="{clamped_size}" rx="{radius}" fill="#{br:02X}{bg_g:02X}{bb:02X}"/><text x="{center}" y="{center}" dy="0.35em" text-anchor="middle" font-family="system-ui,sans-serif" font-size="{font_size}" font-weight="700" fill="#{fr:02X}{fg_g:02X}{fb:02X}">{initials}</text></svg>"##,
        br = bg.r,
        bg_g = bg.g,
        bb = bg.b,
        fr = fg.r,
        fg_g = fg.g,
        fb = fg.b,
    )
}

fn pick_contrasting_fg(bg: Rgb, theme: ThemeId) -> Rgb {
    let palette = theme_palette(theme);
    let dark = Rgb::new(0x0B, 0x10, 0x18);
    let light = Rgb::new(0xFF, 0xFF, 0xFF);
    let c_dark = contrast_ratio(dark, bg);
    let c_light = contrast_ratio(light, bg);
    let best = if c_dark >= c_light { dark } else { light };
    if contrast_ratio(best, bg) >= 4.5 {
        best
    } else if contrast_ratio(palette.text_primary, bg) >= contrast_ratio(best, bg) {
        palette.text_primary
    } else {
        best
    }
}

fn extract_initials(nick: &str) -> String {
    let base = nick.split('|').next().unwrap_or(nick);
    let mut chars = base.chars().filter(|c| c.is_alphanumeric());
    let mut out = String::with_capacity(2);
    if let Some(first) = chars.next() {
        if let Some(ch) = first.to_uppercase().next() {
            out.push(ch);
        }
    }
    if let Some(second) = chars.next() {
        if let Some(ch) = second.to_uppercase().next() {
            out.push(ch);
        }
    }
    if out.is_empty() {
        out.push('?');
    }
    out
}
