//! CJK font loading so Japanese program names render.
//!
//! Implemented by the ui agent (or orchestrator). Public contract is fixed.

use egui::{FontData, FontFamily, FontInsert, FontPriority, InsertFontFamily};

const CANDIDATES: [&str; 3] = [
    r"C:\Windows\Fonts\meiryo.ttc",
    r"C:\Windows\Fonts\YuGothM.ttc",
    r"C:\Windows\Fonts\msgothic.ttc",
];

/// Load a system CJK font into egui. Silently no-ops if the font is missing so
/// the app still starts on a system without Japanese fonts.
pub fn install_cjk_font(ctx: &egui::Context) {
    let Some(bytes) = CANDIDATES.iter().find_map(|path| std::fs::read(path).ok()) else {
        return;
    };
    if bytes.len() < 4 {
        return;
    }
    let tag = &bytes[0..4];
    if !matches!(tag, b"ttcf" | b"\x00\x01\x00\x00" | b"OTTO" | b"true") {
        return;
    }
    let data = FontData::from_owned(bytes);
    ctx.add_font(FontInsert {
        name: "cjk".to_owned(),
        data,
        families: vec![
            InsertFontFamily {
                family: FontFamily::Proportional,
                priority: FontPriority::Lowest,
            },
            InsertFontFamily {
                family: FontFamily::Monospace,
                priority: FontPriority::Lowest,
            },
        ],
    });
}
