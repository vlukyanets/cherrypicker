//! Keys by physical position.
//!
//! Shortcuts and navigation use the evdev keycode, not the keysym of the active layout:
//! Ctrl+A must select all whether the layout is US, Russian or Ukrainian. Typed text
//! still comes from xkb, in the active layout.

use egui::Key;

/// The egui key at this evdev keycode position on a US keyboard.
pub fn physical(code: u32) -> Option<Key> {
    let key = match code {
        1 => Key::Escape,
        2 => Key::Num1,
        3 => Key::Num2,
        4 => Key::Num3,
        5 => Key::Num4,
        6 => Key::Num5,
        7 => Key::Num6,
        8 => Key::Num7,
        9 => Key::Num8,
        10 => Key::Num9,
        11 => Key::Num0,
        12 => Key::Minus,
        13 => Key::Equals,
        14 => Key::Backspace,
        15 => Key::Tab,
        16 => Key::Q,
        17 => Key::W,
        18 => Key::E,
        19 => Key::R,
        20 => Key::T,
        21 => Key::Y,
        22 => Key::U,
        23 => Key::I,
        24 => Key::O,
        25 => Key::P,
        28 | 96 => Key::Enter,
        30 => Key::A,
        31 => Key::S,
        32 => Key::D,
        33 => Key::F,
        34 => Key::G,
        35 => Key::H,
        36 => Key::J,
        37 => Key::K,
        38 => Key::L,
        44 => Key::Z,
        45 => Key::X,
        46 => Key::C,
        47 => Key::V,
        48 => Key::B,
        49 => Key::N,
        50 => Key::M,
        57 => Key::Space,
        102 => Key::Home,
        103 => Key::ArrowUp,
        104 => Key::PageUp,
        105 => Key::ArrowLeft,
        106 => Key::ArrowRight,
        107 => Key::End,
        108 => Key::ArrowDown,
        109 => Key::PageDown,
        110 => Key::Insert,
        111 => Key::Delete,
        _ => return None,
    };
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_positions_not_layout_symbols() {
        // The key that types "ф" in the Russian layout is still A for shortcuts.
        assert_eq!(physical(30), Some(Key::A));
        assert_eq!(physical(47), Some(Key::V));
        assert_eq!(physical(28), Some(Key::Enter));
        assert_eq!(physical(96), Some(Key::Enter));
        assert_eq!(physical(103), Some(Key::ArrowUp));
        assert_eq!(physical(1), Some(Key::Escape));
        assert_eq!(physical(0), None);
        assert_eq!(physical(29), None); // Left Ctrl is a modifier, not a key event.
    }
}
