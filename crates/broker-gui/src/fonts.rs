//! Cross-platform system font discovery and fallback configuration for `egui`.
//!
//! `egui`'s built-in fonts (`Ubuntu-Light` and `Hack`) lack full Vietnamese
//! (`U+1EA0..=U+1EF9`), several geometric/UI symbols (`◌`, `▴`, `▾`, `⚙`),
//! extended box-drawing glyphs, and `U+FFFD`. This module discovers crisp
//! system fonts (Linux, macOS, Windows) and prepends them to `egui`'s
//! `Proportional` and `Monospace` fallback chains while preserving the
//! built-in fonts as a guaranteed safety net.

use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Summary of system fonts installed into an `egui::Context`.
#[derive(Debug, Clone, Default)]
pub struct LoadedFontsSummary {
    pub proportional: Option<String>,
    pub monospace: Option<String>,
    pub symbol_fallbacks: Vec<String>,
    pub cjk_fallback: Option<String>,
}

/// Configure system fonts and Unicode/symbol/CJK fallback chains on `ctx`.
pub fn configure_fonts(ctx: &egui::Context) -> LoadedFontsSummary {
    let (fonts, summary) = build_font_definitions();
    ctx.set_fonts(fonts);
    tracing::info!(
        proportional = ?summary.proportional,
        monospace = ?summary.monospace,
        symbol_fallbacks = ?summary.symbol_fallbacks,
        cjk_fallback = ?summary.cjk_fallback,
        "Configured GUI fonts"
    );
    summary
}

/// Build `FontDefinitions` with system primary fonts and symbol fallbacks.
pub fn build_font_definitions() -> (egui::FontDefinitions, LoadedFontsSummary) {
    let mut fonts = egui::FontDefinitions::default();
    let mut summary = LoadedFontsSummary::default();

    // 1. Primary monospace font (terminal + code/hex views).
    if let Some((name, font_data)) = find_first_font(monospace_candidates()) {
        let key = format!("sys_mono_{name}");
        fonts.font_data.insert(key.clone(), Arc::new(font_data));
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            family.insert(0, key);
        }
        summary.monospace = Some(name);
    }

    // 2. Primary proportional font (UI labels, dialogs, menus — full Vietnamese/Unicode).
    let mut prop_key: Option<String> = None;
    if let Some((name, font_data)) = find_first_font(proportional_candidates()) {
        let key = format!("sys_prop_{name}");
        fonts.font_data.insert(key.clone(), Arc::new(font_data));
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, key.clone());
        }
        prop_key = Some(key);
        summary.proportional = Some(name);
    }

    // 3. Symbol & broad-Unicode fallback fonts (inserted after primary fonts,
    //    before egui's built-ins, for both Proportional and Monospace).
    let mut fallback_keys: Vec<String> = Vec::new();
    for (name, font_data) in find_all_fonts(symbol_fallback_candidates()) {
        // Avoid duplicating a font already loaded as primary proportional.
        if summary.proportional.as_deref() == Some(name.as_str()) {
            continue;
        }
        let key = format!("sys_sym_{name}");
        fonts.font_data.insert(key.clone(), Arc::new(font_data));
        fallback_keys.push(key);
        summary.symbol_fallbacks.push(name);
    }

    // 4. CJK fallback font (Chinese / Japanese / Korean + fullwidth punctuation,
    //    e.g. `apt` / Linux console output on zh_CN/ja_JP/ko_KR boards).
    if let Some((name, font_data)) = find_first_font(cjk_fallback_candidates()) {
        let key = format!("sys_cjk_{name}");
        fonts.font_data.insert(key.clone(), Arc::new(font_data));
        fallback_keys.push(key);
        summary.cjk_fallback = Some(name);
    }

    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        let insert_at = usize::from(summary.proportional.is_some());
        for (offset, key) in fallback_keys.iter().enumerate() {
            family.insert(insert_at + offset, key.clone());
        }
    }

    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        let mut insert_at = usize::from(summary.monospace.is_some());
        // Add primary proportional as a fallback for monospace (covers Vietnamese
        // if a user's system monospace font lacks Latin Extended Additional).
        if let Some(ref pkey) = prop_key {
            family.insert(insert_at, pkey.clone());
            insert_at += 1;
        }
        for (offset, key) in fallback_keys.iter().enumerate() {
            family.insert(insert_at + offset, key.clone());
        }
    }

    (fonts, summary)
}

#[derive(Debug, Clone, Copy)]
struct FontCandidate {
    name: &'static str,
    rel_paths: &'static [&'static str],
    index: u32,
}

impl FontCandidate {
    const fn new(name: &'static str, rel_paths: &'static [&'static str]) -> Self {
        Self {
            name,
            rel_paths,
            index: 0,
        }
    }

    const fn with_index(
        name: &'static str,
        rel_paths: &'static [&'static str],
        index: u32,
    ) -> Self {
        Self {
            name,
            rel_paths,
            index,
        }
    }
}

fn search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    #[cfg(target_os = "linux")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let home_path = PathBuf::from(home);
            roots.push(home_path.join(".local/share/fonts"));
            roots.push(home_path.join(".fonts"));
        }
        roots.push(PathBuf::from("/usr/local/share/fonts"));
        roots.push(PathBuf::from("/usr/share/fonts"));
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            roots.push(PathBuf::from(home).join("Library/Fonts"));
        }
        roots.push(PathBuf::from("/Library/Fonts"));
        roots.push(PathBuf::from("/System/Library/Fonts"));
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            roots.push(PathBuf::from(local).join("Microsoft/Windows/Fonts"));
        }
        if let Ok(windir) = std::env::var("WINDIR") {
            roots.push(PathBuf::from(windir).join("Fonts"));
        } else {
            roots.push(PathBuf::from(r"C:\Windows\Fonts"));
        }
    }

    roots
}

fn find_first_font(candidates: &[FontCandidate]) -> Option<(String, egui::FontData)> {
    let roots = search_roots();
    for cand in candidates {
        if let Some(bytes) = load_candidate(&roots, cand) {
            let mut data = egui::FontData::from_owned(bytes);
            data.index = cand.index;
            return Some((cand.name.to_string(), data));
        }
    }
    None
}

fn find_all_fonts(candidates: &[FontCandidate]) -> Vec<(String, egui::FontData)> {
    let roots = search_roots();
    let mut loaded = Vec::new();
    for cand in candidates {
        if let Some(bytes) = load_candidate(&roots, cand) {
            let mut data = egui::FontData::from_owned(bytes);
            data.index = cand.index;
            loaded.push((cand.name.to_string(), data));
        }
    }
    loaded
}

fn load_candidate(roots: &[PathBuf], cand: &FontCandidate) -> Option<Vec<u8>> {
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        for rel in cand.rel_paths {
            let full = root.join(rel);
            if full.is_file() {
                if let Ok(bytes) = read_font_file(&full) {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

fn read_font_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let bytes = std::fs::read(path)?;
    // Basic sanity check: TTF/OTF/TTC files are at least a few KB.
    if bytes.len() < 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "font file too small",
        ));
    }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
fn monospace_candidates() -> &'static [FontCandidate] {
    const {
        &[
            // Prefer JetBrains Mono NL (no ligatures) if installed by user/distro.
            FontCandidate::new(
                "JetBrainsMonoNL",
                &[
                    "JetBrainsMonoNL-Regular.ttf",
                    "jetbrains-mono/JetBrainsMonoNL-Regular.ttf",
                    "truetype/jetbrains-mono/JetBrainsMonoNL-Regular.ttf",
                    "TTF/JetBrainsMonoNL-Regular.ttf",
                ],
            ),
            FontCandidate::new(
                "JetBrainsMono",
                &[
                    "JetBrainsMono-Regular.ttf",
                    "jetbrains-mono/JetBrainsMono-Regular.ttf",
                    "truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
                    "TTF/JetBrainsMono-Regular.ttf",
                ],
            ),
            // DejaVu Sans Mono: ubiquitous on Linux, full Vietnamese + box-drawing + U+FFFD.
            FontCandidate::new(
                "DejaVuSansMono",
                &[
                    "truetype/dejavu/DejaVuSansMono.ttf",
                    "dejavu/DejaVuSansMono.ttf",
                    "TTF/DejaVuSansMono.ttf",
                    "DejaVuSansMono.ttf",
                ],
            ),
            FontCandidate::new(
                "NotoSansMono",
                &[
                    "truetype/noto/NotoSansMono-Regular.ttf",
                    "noto/NotoSansMono-Regular.ttf",
                    "NotoSansMono-Regular.ttf",
                ],
            ),
            FontCandidate::new(
                "LiberationMono",
                &[
                    "truetype/liberation/LiberationMono-Regular.ttf",
                    "liberation/LiberationMono-Regular.ttf",
                    "LiberationMono-Regular.ttf",
                ],
            ),
            FontCandidate::new(
                "UbuntuMono",
                &[
                    "truetype/ubuntu/UbuntuMono-R.ttf",
                    "ubuntu/UbuntuMono-R.ttf",
                    "UbuntuMono-R.ttf",
                ],
            ),
        ]
    }
}

#[cfg(target_os = "linux")]
fn proportional_candidates() -> &'static [FontCandidate] {
    const {
        &[
            FontCandidate::new(
                "NotoSans",
                &[
                    "truetype/noto/NotoSans-Regular.ttf",
                    "noto/NotoSans-Regular.ttf",
                    "NotoSans-Regular.ttf",
                ],
            ),
            FontCandidate::new(
                "DejaVuSans",
                &[
                    "truetype/dejavu/DejaVuSans.ttf",
                    "dejavu/DejaVuSans.ttf",
                    "TTF/DejaVuSans.ttf",
                    "DejaVuSans.ttf",
                ],
            ),
            FontCandidate::new(
                "Ubuntu",
                &[
                    "truetype/ubuntu/Ubuntu-R.ttf",
                    "ubuntu/Ubuntu-R.ttf",
                    "Ubuntu-R.ttf",
                ],
            ),
            FontCandidate::new(
                "LiberationSans",
                &[
                    "truetype/liberation/LiberationSans-Regular.ttf",
                    "liberation/LiberationSans-Regular.ttf",
                    "LiberationSans-Regular.ttf",
                ],
            ),
        ]
    }
}

#[cfg(target_os = "linux")]
fn symbol_fallback_candidates() -> &'static [FontCandidate] {
    const {
        &[
            // DejaVu Sans has unusually broad coverage of geometric shapes, arrows,
            // dotted circle (◌), triangles (▴/▾), gear (⚙), star (★), box-drawing, and U+FFFD.
            FontCandidate::new(
                "DejaVuSans",
                &[
                    "truetype/dejavu/DejaVuSans.ttf",
                    "dejavu/DejaVuSans.ttf",
                    "TTF/DejaVuSans.ttf",
                    "DejaVuSans.ttf",
                ],
            ),
            FontCandidate::new(
                "NotoSansSymbols2",
                &[
                    "truetype/noto/NotoSansSymbols2-Regular.ttf",
                    "noto/NotoSansSymbols2-Regular.ttf",
                    "NotoSansSymbols2-Regular.ttf",
                ],
            ),
            FontCandidate::new(
                "NotoSansSymbols",
                &[
                    "truetype/noto/NotoSansSymbols-Regular.ttf",
                    "noto/NotoSansSymbols-Regular.ttf",
                    "NotoSansSymbols-Regular.ttf",
                ],
            ),
        ]
    }
}

#[cfg(target_os = "linux")]
fn cjk_fallback_candidates() -> &'static [FontCandidate] {
    const {
        &[
            // DroidSansFallbackFull is a compact TrueType (.ttf) covering CJK + fullwidth punctuation.
            FontCandidate::new(
                "DroidSansFallback",
                &[
                    "truetype/droid/DroidSansFallbackFull.ttf",
                    "droid/DroidSansFallbackFull.ttf",
                    "DroidSansFallbackFull.ttf",
                ],
            ),
            // Noto Sans Mono CJK SC (face index 7 in NotoSansCJK-Regular.ttc).
            FontCandidate::with_index(
                "NotoSansMonoCJKSC",
                &[
                    "opentype/noto/NotoSansCJK-Regular.ttc",
                    "noto-cjk/NotoSansCJK-Regular.ttc",
                    "noto/NotoSansCJK-Regular.ttc",
                ],
                7,
            ),
            // WenQuanYi CJK TrueType collections (common on Debian/Ubuntu/Arch).
            FontCandidate::new(
                "WenQuanYiMicroHei",
                &[
                    "truetype/wqy/wqy-microhei.ttc",
                    "wenquanyi/wqy-microhei/wqy-microhei.ttc",
                    "wqy-microhei.ttc",
                ],
            ),
            FontCandidate::new(
                "WenQuanYiZenHei",
                &[
                    "truetype/wqy/wqy-zenhei.ttc",
                    "wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
                    "wqy-zenhei.ttc",
                ],
            ),
            FontCandidate::new(
                "NotoSansSC",
                &[
                    "truetype/noto/NotoSansSC-Regular.ttf",
                    "noto/NotoSansSC-Regular.ttf",
                    "NotoSansSC-Regular.ttf",
                ],
            ),
        ]
    }
}

#[cfg(target_os = "macos")]
fn monospace_candidates() -> &'static [FontCandidate] {
    const {
        &[
            FontCandidate::new("SFMono", &["SFMono-Regular.otf"]),
            FontCandidate::new("Menlo", &["Menlo.ttc"]),
            FontCandidate::new("Monaco", &["Monaco.ttf"]),
        ]
    }
}

#[cfg(target_os = "macos")]
fn proportional_candidates() -> &'static [FontCandidate] {
    const {
        &[
            FontCandidate::new("SFNS", &["SFNS.ttf", "SFNSDisplay.ttf"]),
            FontCandidate::new(
                "ArialUnicode",
                &["Supplemental/Arial Unicode.ttf", "Arial Unicode.ttf"],
            ),
            FontCandidate::new("Helvetica", &["Helvetica.ttc"]),
        ]
    }
}

#[cfg(target_os = "macos")]
fn symbol_fallback_candidates() -> &'static [FontCandidate] {
    const {
        &[
            FontCandidate::new("AppleSymbols", &["Apple Symbols.ttf"]),
            FontCandidate::new(
                "ArialUnicode",
                &["Supplemental/Arial Unicode.ttf", "Arial Unicode.ttf"],
            ),
        ]
    }
}

#[cfg(target_os = "macos")]
fn cjk_fallback_candidates() -> &'static [FontCandidate] {
    const {
        &[
            FontCandidate::new("PingFang", &["PingFang.ttc", "STHeiti Light.ttc"]),
            FontCandidate::new("HiraginoSansGB", &["Hiragino Sans GB.ttc"]),
            FontCandidate::new(
                "ArialUnicode",
                &["Supplemental/Arial Unicode.ttf", "Arial Unicode.ttf"],
            ),
        ]
    }
}

#[cfg(target_os = "windows")]
fn monospace_candidates() -> &'static [FontCandidate] {
    const {
        &[
            FontCandidate::new("CascadiaMono", &["CascadiaMono.ttf"]),
            FontCandidate::new("Consolas", &["consola.ttf"]),
            FontCandidate::new("LucidaConsole", &["lucon.ttf"]),
        ]
    }
}

#[cfg(target_os = "windows")]
fn proportional_candidates() -> &'static [FontCandidate] {
    const {
        &[
            FontCandidate::new("SegoeUI", &["segoeui.ttf"]),
            FontCandidate::new("Arial", &["arial.ttf"]),
        ]
    }
}

#[cfg(target_os = "windows")]
fn symbol_fallback_candidates() -> &'static [FontCandidate] {
    const { &[FontCandidate::new("SegoeUISymbol", &["seguisym.ttf"])] }
}

#[cfg(target_os = "windows")]
fn cjk_fallback_candidates() -> &'static [FontCandidate] {
    const {
        &[
            FontCandidate::new("MicrosoftYaHei", &["msyh.ttc", "msyh.ttf"]),
            FontCandidate::new("SimHei", &["simhei.ttf"]),
            FontCandidate::new("SimSun", &["simsun.ttc"]),
            FontCandidate::new("Meiryo", &["meiryo.ttc"]),
        ]
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn monospace_candidates() -> &'static [FontCandidate] {
    &[]
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn proportional_candidates() -> &'static [FontCandidate] {
    &[]
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn symbol_fallback_candidates() -> &'static [FontCandidate] {
    &[]
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn cjk_fallback_candidates() -> &'static [FontCandidate] {
    &[]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_font_definitions_preserves_egui_fallbacks() {
        let (defs, _summary) = build_font_definitions();
        let mono = defs
            .families
            .get(&egui::FontFamily::Monospace)
            .expect("Monospace family exists");
        let prop = defs
            .families
            .get(&egui::FontFamily::Proportional)
            .expect("Proportional family exists");
        assert!(!mono.is_empty());
        assert!(!prop.is_empty());
        // Built-in egui fonts remain registered as final fallback.
        assert!(mono.iter().any(|name| name == "Hack"));
        assert!(prop.iter().any(|name| name == "Ubuntu-Light"));
    }

    #[test]
    fn test_configure_fonts_applies_cleanly_to_headless_context() {
        let ctx = egui::Context::default();
        let summary = configure_fonts(&ctx);
        // Verify egui can lay out Vietnamese + CJK + UI symbols without panicking.
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label("Tiếng Việt: ệ ồ ữ ị ụ ◌ ▴ ▾ ⚙ ★ ● ○ ■");
                ui.monospace("UART ─│┌┐└┘ 摘要：升级：0，新安装：0，不升级：54 \u{FFFD}");
                if summary.cjk_fallback.is_some() {
                    let font_id = egui::FontId::monospace(13.5);
                    let has_cjk = ui.fonts(|f| {
                        let w = f.glyph_width(&font_id, '升');
                        w > 0.0
                    });
                    assert!(has_cjk, "CJK glyph width should be positive");
                }
            });
        });
    }
}
