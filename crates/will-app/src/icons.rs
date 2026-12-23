//! Ícones da interface: **Material Symbols** (crate `egui_material_icons`, fonte
//! embutida, registrada em `ui::install_fonts`). Nada de glifos Unicode soltos
//! (▸ ▾ 🗐 ⋯) como ícone: as fontes de texto (Inter, Noto Emoji) não os têm e
//! viravam "caixinha". Só os ícones usados pelo app entram aqui, com nome
//! semântico; desenhe com `ui::icon`, `ui::icon_button` ou `ui::icon_text`.
//!
//! Emojis de **conteúdo** (mensagens, Markdown) continuam na Noto Emoji.

use egui_material_icons::icons as m;
pub use egui_material_icons::MaterialIcon;

pub const CHEVRON_RIGHT: MaterialIcon = m::ICON_CHEVRON_RIGHT;
pub const EXPAND_MORE: MaterialIcon = m::ICON_EXPAND_MORE;
pub const EXPAND_LESS: MaterialIcon = m::ICON_EXPAND_LESS;
pub const CLOSE: MaterialIcon = m::ICON_CLOSE;
pub const CHECK_CIRCLE: MaterialIcon = m::ICON_CHECK_CIRCLE;
pub const ERROR: MaterialIcon = m::ICON_ERROR;
pub const WARNING: MaterialIcon = m::ICON_WARNING;
pub const INFO: MaterialIcon = m::ICON_INFO;
pub const REFRESH: MaterialIcon = m::ICON_REFRESH;
pub const DONE_ALL: MaterialIcon = m::ICON_DONE_ALL;
pub const SEND: MaterialIcon = m::ICON_SEND;
pub const MIC: MaterialIcon = m::ICON_MIC;
pub const AUTO_AWESOME: MaterialIcon = m::ICON_AUTO_AWESOME;
pub const UNDO: MaterialIcon = m::ICON_UNDO;
pub const ATTACH: MaterialIcon = m::ICON_ATTACH_FILE;
pub const ARROW_UPWARD: MaterialIcon = m::ICON_ARROW_UPWARD;
pub const ARROW_DOWNWARD: MaterialIcon = m::ICON_ARROW_DOWNWARD;
pub const STOP: MaterialIcon = m::ICON_STOP;
pub const HOURGLASS: MaterialIcon = m::ICON_HOURGLASS_TOP;
pub const VISIBILITY: MaterialIcon = m::ICON_VISIBILITY;
pub const VISIBILITY_OFF: MaterialIcon = m::ICON_VISIBILITY_OFF;
pub const CONTENT_COPY: MaterialIcon = m::ICON_CONTENT_COPY;
// linha do tempo do turno ao vivo (threads)
pub const BUILD: MaterialIcon = m::ICON_BUILD;
pub const TERMINAL: MaterialIcon = m::ICON_TERMINAL;
pub const SEARCH: MaterialIcon = m::ICON_SEARCH;
pub const DESCRIPTION: MaterialIcon = m::ICON_DESCRIPTION;
pub const EDIT: MaterialIcon = m::ICON_EDIT;
pub const LANGUAGE: MaterialIcon = m::ICON_LANGUAGE;
pub const SMART_TOY: MaterialIcon = m::ICON_SMART_TOY;
pub const EXTENSION: MaterialIcon = m::ICON_EXTENSION;
pub const PSYCHOLOGY: MaterialIcon = m::ICON_PSYCHOLOGY;
pub const CHAT_BUBBLE: MaterialIcon = m::ICON_CHAT_BUBBLE;
pub const SCHEDULE: MaterialIcon = m::ICON_SCHEDULE;
pub const SETTINGS: MaterialIcon = m::ICON_SETTINGS;
pub const LOGOUT: MaterialIcon = m::ICON_LOGOUT;
pub const MIC_OFF: MaterialIcon = m::ICON_MIC_OFF;
pub const ARROW_BACK: MaterialIcon = m::ICON_ARROW_BACK;
// ações do cabeçalho da thread
pub const TUNE: MaterialIcon = m::ICON_TUNE;
pub const REPLAY: MaterialIcon = m::ICON_REPLAY;
pub const RESTART_ALT: MaterialIcon = m::ICON_RESTART_ALT;
pub const DELETE: MaterialIcon = m::ICON_DELETE;
// player das gravações
pub const PLAY: MaterialIcon = m::ICON_PLAY_ARROW;
pub const PAUSE: MaterialIcon = m::ICON_PAUSE;

/// Todos os ícones nomeados (o teste garante que a fonte tem cada glifo).
#[cfg(test)]
pub const ALL: &[(&str, MaterialIcon)] = &[
    ("CHEVRON_RIGHT", CHEVRON_RIGHT),
    ("EXPAND_MORE", EXPAND_MORE),
    ("EXPAND_LESS", EXPAND_LESS),
    ("CLOSE", CLOSE),
    ("ARROW_DOWNWARD", ARROW_DOWNWARD),
    ("STOP", STOP),
    ("HOURGLASS", HOURGLASS),
    ("CHECK_CIRCLE", CHECK_CIRCLE),
    ("ERROR", ERROR),
    ("WARNING", WARNING),
    ("INFO", INFO),
    ("REFRESH", REFRESH),
    ("SEND", SEND),
    ("MIC", MIC),
    ("AUTO_AWESOME", AUTO_AWESOME),
    ("UNDO", UNDO),
    ("ATTACH", ATTACH),
    ("ARROW_UPWARD", ARROW_UPWARD),
    ("VISIBILITY", VISIBILITY),
    ("VISIBILITY_OFF", VISIBILITY_OFF),
    ("CONTENT_COPY", CONTENT_COPY),
    ("BUILD", BUILD),
    ("TERMINAL", TERMINAL),
    ("SEARCH", SEARCH),
    ("DESCRIPTION", DESCRIPTION),
    ("EDIT", EDIT),
    ("LANGUAGE", LANGUAGE),
    ("SMART_TOY", SMART_TOY),
    ("EXTENSION", EXTENSION),
    ("PSYCHOLOGY", PSYCHOLOGY),
    ("CHAT_BUBBLE", CHAT_BUBBLE),
    ("SCHEDULE", SCHEDULE),
    ("SETTINGS", SETTINGS),
    ("LOGOUT", LOGOUT),
    ("MIC_OFF", MIC_OFF),
    ("ARROW_BACK", ARROW_BACK),
    ("TUNE", TUNE),
    ("REPLAY", REPLAY),
    ("RESTART_ALT", RESTART_ALT),
    ("DELETE", DELETE),
    ("PLAY", PLAY),
    ("PAUSE", PAUSE),
];

#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::{Font, FontRef};

    /// Cada ícone nomeado existe na fonte Material embutida (nada de "caixinha").
    #[test]
    fn every_named_icon_exists_in_the_font() {
        let insert = egui_material_icons::font_insert();
        let bytes: &[u8] = insert.data.font.as_ref().as_ref();
        let font = FontRef::try_from_slice(bytes).expect("fonte Material válida");
        for (name, ic) in ALL {
            for ch in ic.codepoint.chars() {
                assert_ne!(
                    font.glyph_id(ch).0,
                    0,
                    "{name}: U+{:04X} fora da fonte",
                    ch as u32
                );
            }
        }
    }

    #[test]
    fn names_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for (name, _) in ALL {
            assert!(seen.insert(*name), "nome repetido: {name}");
        }
    }
}
