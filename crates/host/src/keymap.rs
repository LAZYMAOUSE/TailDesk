//! W3C `KeyboardEvent.code` → Windows Virtual-Key。
//! 回傳 (vk, 是否為 extended key)。

pub fn code_to_vk(code: &str) -> Option<(u16, bool)> {
    // KeyA..KeyZ
    if let Some(c) = code.strip_prefix("Key") {
        let b = c.as_bytes();
        if b.len() == 1 && b[0].is_ascii_uppercase() {
            return Some((b[0] as u16, false));
        }
    }
    // Digit0..Digit9
    if let Some(c) = code.strip_prefix("Digit") {
        let b = c.as_bytes();
        if b.len() == 1 && b[0].is_ascii_digit() {
            return Some((b[0] as u16, false));
        }
    }
    // Numpad0..Numpad9
    if let Some(c) = code.strip_prefix("Numpad") {
        let b = c.as_bytes();
        if b.len() == 1 && b[0].is_ascii_digit() {
            return Some((0x60 + (b[0] - b'0') as u16, false));
        }
    }
    // F1..F24
    if let Some(n) = code.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
        if (1..=24).contains(&n) {
            return Some((0x70 + n - 1, false));
        }
    }
    let r = match code {
        "Backspace" => (0x08, false),
        "Tab" => (0x09, false),
        "Enter" => (0x0D, false),
        "NumpadEnter" => (0x0D, true),
        "ShiftLeft" => (0xA0, false),
        "ShiftRight" => (0xA1, false),
        "ControlLeft" => (0xA2, false),
        "ControlRight" => (0xA3, true),
        "AltLeft" => (0xA4, false),
        "AltRight" => (0xA5, true),
        "MetaLeft" | "OSLeft" => (0x5B, true),
        "MetaRight" | "OSRight" => (0x5C, true),
        "ContextMenu" => (0x5D, true),
        "Pause" => (0x13, false),
        "CapsLock" => (0x14, false),
        "Escape" => (0x1B, false),
        "Space" => (0x20, false),
        "PageUp" => (0x21, true),
        "PageDown" => (0x22, true),
        "End" => (0x23, true),
        "Home" => (0x24, true),
        "ArrowLeft" => (0x25, true),
        "ArrowUp" => (0x26, true),
        "ArrowRight" => (0x27, true),
        "ArrowDown" => (0x28, true),
        "PrintScreen" => (0x2C, true),
        "Insert" => (0x2D, true),
        "Delete" => (0x2E, true),
        "NumpadMultiply" => (0x6A, false),
        "NumpadAdd" => (0x6B, false),
        "NumpadSubtract" => (0x6D, false),
        "NumpadDecimal" => (0x6E, false),
        "NumpadDivide" => (0x6F, true),
        "NumLock" => (0x90, true),
        "ScrollLock" => (0x91, false),
        "Semicolon" => (0xBA, false),
        "Equal" => (0xBB, false),
        "Comma" => (0xBC, false),
        "Minus" => (0xBD, false),
        "Period" => (0xBE, false),
        "Slash" => (0xBF, false),
        "Backquote" => (0xC0, false),
        "BracketLeft" => (0xDB, false),
        "Backslash" => (0xDC, false),
        "BracketRight" => (0xDD, false),
        "Quote" => (0xDE, false),
        "IntlBackslash" => (0xE2, false),
        "AudioVolumeMute" => (0xAD, true),
        "AudioVolumeDown" => (0xAE, true),
        "AudioVolumeUp" => (0xAF, true),
        "MediaTrackNext" => (0xB0, true),
        "MediaTrackPrevious" => (0xB1, true),
        "MediaPlayPause" => (0xB3, true),
        _ => return None,
    };
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::code_to_vk;

    #[test]
    fn basic() {
        assert_eq!(code_to_vk("KeyA"), Some((0x41, false)));
        assert_eq!(code_to_vk("Digit7"), Some((0x37, false)));
        assert_eq!(code_to_vk("F12"), Some((0x7B, false)));
        assert_eq!(code_to_vk("ArrowUp"), Some((0x26, true)));
        assert_eq!(code_to_vk("Numpad5"), Some((0x65, false)));
        assert_eq!(code_to_vk("Keyz"), None);
        assert_eq!(code_to_vk("F0"), None);
    }
}
