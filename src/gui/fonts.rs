//! Cyrillic-safe font configuration (system font discovery + embedded fallback) and HiDPI zoom.
//!
//! Guarantees Russian window titles (`МойОфис`, `Fly`), Cyrillic paths, and localized UI text
//! never render as tofu boxes (`□□□`) even inside minimal containers with zero font packages.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};

/// Compact embedded permissive-license Cyrillic + Latin + UI-symbol fallback font
/// (`DejaVuSansMono.ttf`, Bitstream Vera / Public Domain license — see `assets/fonts/LICENSE-DejaVu.txt`).
pub const EMBEDDED_FALLBACK_FONT_NAME: &str = "display-inspector-cyrillic-fallback";
pub const EMBEDDED_FALLBACK_FONT_BYTES: &[u8] =
    include_bytes!("../../assets/fonts/DejaVuSansMono.ttf");

/// System proportional font name registered when discovered on disk.
pub const SYSTEM_PROPORTIONAL_FONT_NAME: &str = "system-cyrillic-proportional";

/// Candidate system TrueType/OpenType proportional fonts covering Cyrillic on
/// Astra Linux 1.7/1.8 (Fly/PT Sans/Astra Sans/DejaVu) and Ubuntu 24.04/26.04.
const SYSTEM_FONT_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/truetype/astra/AstraSans-Regular.ttf",
    "/usr/share/fonts/truetype/paratype/PTSans-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
];

/// Required Cyrillic characters verified by tests and diagnostics.
pub const REQUIRED_CYRILLIC_CHARS: &str =
    "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯабвгдеёжзийклмнопрстуфхцчшщъыьэюя";

/// Required UI symbols verified alongside Cyrillic glyphs.
pub const REQUIRED_UI_SYMBOLS: &str = "←→↑↓Δ—•№§✓×±";

/// Base internal scale preserving the comfortable 1.5x typography from Task 034 as the new `100%`.
pub const BASE_UI_SCALE: f32 = 1.5;

/// User-facing zoom presets (`50%` .. `200%`, default `100%`).
pub const DEFAULT_ZOOM_FACTOR: f32 = 1.0;
pub const MIN_ZOOM_FACTOR: f32 = 0.50;
pub const MAX_ZOOM_FACTOR: f32 = 2.00;
pub const ZOOM_STEP: f32 = 0.10;

/// Metadata describing which fonts were loaded into `egui`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedFontSummary {
    pub system_font_path: Option<PathBuf>,
    pub embedded_fallback_loaded: bool,
    pub cyrillic_verified: bool,
}

/// Discovers the first readable system proportional font covering Cyrillic glyphs.
#[must_use]
pub fn discover_system_cyrillic_font() -> Option<PathBuf> {
    for raw in SYSTEM_FONT_CANDIDATES {
        let path = Path::new(raw);
        if path.is_file() {
            if let Ok(bytes) = std::fs::read(path) {
                if verify_ttf_chars(&bytes, REQUIRED_CYRILLIC_CHARS).is_ok() {
                    return Some(path.to_path_buf());
                }
            }
        }
    }
    None
}

/// Builds `egui::FontDefinitions` with a system Cyrillic proportional font (when installed)
/// plus the embedded Cyrillic-safe fallback font registered in both `Proportional` and `Monospace`.
#[must_use]
pub fn build_font_definitions() -> (FontDefinitions, LoadedFontSummary) {
    let mut fonts = FontDefinitions::default();

    let system_font_path = discover_system_cyrillic_font();
    let mut loaded_system_bytes = false;

    if let Some(ref path) = system_font_path {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                SYSTEM_PROPORTIONAL_FONT_NAME.to_owned(),
                Arc::new(FontData::from_owned(bytes)),
            );
            loaded_system_bytes = true;
        }
    }

    fonts.font_data.insert(
        EMBEDDED_FALLBACK_FONT_NAME.to_owned(),
        Arc::new(FontData::from_static(EMBEDDED_FALLBACK_FONT_BYTES)),
    );

    if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
        if loaded_system_bytes {
            prop.insert(0, SYSTEM_PROPORTIONAL_FONT_NAME.to_owned());
            prop.insert(1, EMBEDDED_FALLBACK_FONT_NAME.to_owned());
        } else {
            prop.insert(0, EMBEDDED_FALLBACK_FONT_NAME.to_owned());
        }
    }

    if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
        mono.insert(0, EMBEDDED_FALLBACK_FONT_NAME.to_owned());
    }

    let cyrillic_verified = verify_ttf_chars(EMBEDDED_FALLBACK_FONT_BYTES, REQUIRED_CYRILLIC_CHARS)
        .is_ok()
        && verify_ttf_chars(EMBEDDED_FALLBACK_FONT_BYTES, REQUIRED_UI_SYMBOLS).is_ok();

    (
        fonts,
        LoadedFontSummary {
            system_font_path: if loaded_system_bytes {
                system_font_path
            } else {
                None
            },
            embedded_fallback_loaded: true,
            cyrillic_verified,
        },
    )
}

/// Applies the configured Cyrillic font definitions to an `egui::Context`.
#[must_use]
pub fn install_cyrillic_fonts(ctx: &egui::Context) -> LoadedFontSummary {
    let (fonts, summary) = build_font_definitions();
    ctx.set_fonts(fonts);
    summary
}

/// Clamps user-facing UI zoom factor to safe bounds (`0.50..=2.00`), falling back to `DEFAULT_ZOOM_FACTOR`.
#[must_use]
pub fn clamp_zoom(factor: f32) -> f32 {
    if !factor.is_finite() {
        return DEFAULT_ZOOM_FACTOR;
    }
    factor.clamp(MIN_ZOOM_FACTOR, MAX_ZOOM_FACTOR)
}

/// Steps user-facing zoom factor up (`+1`) or down (`-1`), rounded to 1% increments and clamped.
#[must_use]
pub fn step_zoom(current: f32, direction: f32) -> f32 {
    let base = clamp_zoom(current);
    if !direction.is_finite() {
        return base;
    }
    let next = ((base + direction * ZOOM_STEP) * 100.0).round() / 100.0;
    clamp_zoom(next)
}

/// Converts user-facing zoom factor (`1.0` = `100%`) into the effective `egui` zoom factor.
#[must_use]
pub fn effective_egui_zoom(user_zoom: f32) -> f32 {
    clamp_zoom(user_zoom) * BASE_UI_SCALE
}

/// Formats user-facing zoom factor as a clean integer percentage string (e.g. `"100%"`).
#[must_use]
pub fn format_zoom_percent(user_zoom: f32) -> String {
    format!("{:.0}%", clamp_zoom(user_zoom) * 100.0)
}

/// Checks whether a TrueType/OpenType binary contains Unicode `cmap` entries for every character in `required`.
pub fn verify_ttf_chars(data: &[u8], required: &str) -> Result<(), Vec<char>> {
    let Some(codepoints) = parse_ttf_unicode_codepoints(data) else {
        return Err(required.chars().collect());
    };
    let missing: Vec<char> = required
        .chars()
        .filter(|ch| !codepoints.contains(&u32::from(*ch)))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing)
    }
}

fn read_u16_be(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn read_u32_be(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn parse_ttf_unicode_codepoints(data: &[u8]) -> Option<BTreeSet<u32>> {
    let num_tables = usize::from(read_u16_be(data, 4)?);
    let mut cmap_offset: Option<usize> = None;
    for i in 0..num_tables {
        let entry = 12usize.checked_add(i.checked_mul(16)?)?;
        let tag = data.get(entry..entry.checked_add(4)?)?;
        if tag == b"cmap" {
            cmap_offset = Some(usize::try_from(read_u32_be(data, entry + 8)?).ok()?);
            break;
        }
    }
    let cmap_off = cmap_offset?;
    let num_subtables = usize::from(read_u16_be(data, cmap_off + 2)?);

    let mut chosen: Option<(u16, usize)> = None;
    for i in 0..num_subtables {
        let sub_entry = cmap_off.checked_add(4)?.checked_add(i.checked_mul(8)?)?;
        let platform_id = read_u16_be(data, sub_entry)?;
        let encoding_id = read_u16_be(data, sub_entry + 2)?;
        let rel_offset = usize::try_from(read_u32_be(data, sub_entry + 4)?).ok()?;
        let sub_off = cmap_off.checked_add(rel_offset)?;
        let is_unicode = matches!(
            (platform_id, encoding_id),
            (3, 10) | (0, 4) | (3, 1) | (0, 3)
        );
        if !is_unicode {
            continue;
        }
        let format = read_u16_be(data, sub_off)?;
        if format == 12 {
            chosen = Some((12, sub_off));
            break;
        }
        if format == 4 && chosen.is_none() {
            chosen = Some((4, sub_off));
        }
    }

    let (format, off) = chosen?;
    let mut cps = BTreeSet::new();
    match format {
        4 => {
            let seg_count = usize::from(read_u16_be(data, off + 6)?) / 2;
            let end_base = off.checked_add(14)?;
            let start_base = end_base
                .checked_add(seg_count.checked_mul(2)?)?
                .checked_add(2)?;
            for i in 0..seg_count {
                let end_code = read_u16_be(data, end_base.checked_add(i.checked_mul(2)?)?)?;
                let start_code = read_u16_be(data, start_base.checked_add(i.checked_mul(2)?)?)?;
                if start_code == 0xFFFF {
                    break;
                }
                if start_code <= end_code {
                    for cp in start_code..=end_code {
                        cps.insert(u32::from(cp));
                    }
                }
            }
        }
        12 => {
            let num_groups = usize::try_from(read_u32_be(data, off + 12)?).ok()?;
            let groups_base = off.checked_add(16)?;
            for g in 0..num_groups {
                let g_off = groups_base.checked_add(g.checked_mul(12)?)?;
                let start_code = read_u32_be(data, g_off)?;
                let end_code = read_u32_be(data, g_off + 4)?;
                if start_code <= end_code {
                    let span = end_code - start_code;
                    if span <= 4096 {
                        for cp in start_code..=end_code {
                            cps.insert(cp);
                        }
                    }
                }
            }
        }
        _ => return None,
    }
    Some(cps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_fallback_font_contains_all_cyrillic_and_ui_glyphs() {
        assert_eq!(
            verify_ttf_chars(EMBEDDED_FALLBACK_FONT_BYTES, REQUIRED_CYRILLIC_CHARS),
            Ok(())
        );
        assert_eq!(
            verify_ttf_chars(EMBEDDED_FALLBACK_FONT_BYTES, REQUIRED_UI_SYMBOLS),
            Ok(())
        );
    }

    #[test]
    fn font_definitions_register_cyrillic_font_in_both_families() {
        let (defs, summary) = build_font_definitions();
        assert!(summary.embedded_fallback_loaded);
        assert!(summary.cyrillic_verified);
        assert!(defs.font_data.contains_key(EMBEDDED_FALLBACK_FONT_NAME));

        let prop = defs.families.get(&FontFamily::Proportional);
        assert!(prop.is_some_and(|list| list.iter().any(|n| n == EMBEDDED_FALLBACK_FONT_NAME)));
        let mono = defs.families.get(&FontFamily::Monospace);
        assert!(mono.is_some_and(|list| list.iter().any(|n| n == EMBEDDED_FALLBACK_FONT_NAME)));
    }

    #[test]
    fn zoom_helpers_clamp_and_handle_non_finite() {
        assert!((BASE_UI_SCALE - 1.5).abs() < f32::EPSILON);
        assert!((DEFAULT_ZOOM_FACTOR - 1.0).abs() < f32::EPSILON);
        assert!((effective_egui_zoom(1.0) - 1.5).abs() < f32::EPSILON);
        assert_eq!(format_zoom_percent(1.0), "100%");
        assert_eq!(format_zoom_percent(0.8), "80%");
        assert_eq!(format_zoom_percent(1.2), "120%");
        assert!((clamp_zoom(f32::NAN) - DEFAULT_ZOOM_FACTOR).abs() < f32::EPSILON);
        assert!((clamp_zoom(f32::INFINITY) - DEFAULT_ZOOM_FACTOR).abs() < f32::EPSILON);
        assert!((clamp_zoom(0.1) - MIN_ZOOM_FACTOR).abs() < f32::EPSILON);
        assert!((clamp_zoom(9.0) - MAX_ZOOM_FACTOR).abs() < f32::EPSILON);
        assert!((step_zoom(DEFAULT_ZOOM_FACTOR, 1.0) - 1.1).abs() < 1e-5);
        assert!((step_zoom(DEFAULT_ZOOM_FACTOR, -1.0) - 0.9).abs() < 1e-5);
        assert!((step_zoom(DEFAULT_ZOOM_FACTOR, f32::NAN) - DEFAULT_ZOOM_FACTOR).abs() < 1e-5);
    }
}
