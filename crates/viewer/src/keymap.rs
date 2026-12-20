//! egui::Key → W3C KeyboardEvent.code（與網頁端、Host 端共用的按鍵名稱）

use eframe::egui::Key;

pub fn key_to_code(k: Key) -> Option<String> {
    let n = format!("{k:?}");
    // A..Z
    if n.len() == 1 && n.as_bytes()[0].is_ascii_uppercase() {
        return Some(format!("Key{n}"));
    }
    // Num0..Num9
    if let Some(d) = n.strip_prefix("Num") {
        if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() {
            return Some(format!("Digit{d}"));
        }
    }
    // F1..F24
    if let Some(num) = n.strip_prefix('F').and_then(|s| s.parse::<u32>().ok()) {
        return (1..=24).contains(&num).then(|| n.clone());
    }
    let mapped = match k {
        Key::OpenBracket | Key::OpenCurlyBracket => "BracketLeft",
        Key::CloseBracket | Key::CloseCurlyBracket => "BracketRight",
        Key::Backtick => "Backquote",
        Key::Equals | Key::Plus => "Equal",
        Key::Colon => "Semicolon",
        Key::Pipe => "Backslash",
        Key::Questionmark => "Slash",
        Key::Exclamationmark => "Digit1",
        Key::SuperLeft => "MetaLeft",
        Key::SuperRight => "MetaRight",
        Key::Menu => "ContextMenu",
        Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::Escape | Key::Tab
        | Key::Backspace | Key::Enter | Key::Space | Key::Insert | Key::Delete | Key::Home | Key::End
        | Key::PageUp | Key::PageDown | Key::Comma | Key::Backslash | Key::Slash | Key::Minus
        | Key::Period | Key::Semicolon | Key::Quote | Key::ShiftLeft | Key::ShiftRight
        | Key::ControlLeft | Key::ControlRight | Key::AltLeft | Key::AltRight | Key::IntlBackslash
        | Key::CapsLock | Key::NumLock | Key::ScrollLock | Key::PrintScreen | Key::Pause
        | Key::MediaPlayPause | Key::MediaTrackNext | Key::MediaTrackPrevious | Key::AudioVolumeMute
        | Key::AudioVolumeDown | Key::AudioVolumeUp => return Some(n),
        _ => return None,
    };
    Some(mapped.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping() {
        assert_eq!(key_to_code(Key::A).as_deref(), Some("KeyA"));
        assert_eq!(key_to_code(Key::Num5).as_deref(), Some("Digit5"));
        assert_eq!(key_to_code(Key::F11).as_deref(), Some("F11"));
        assert_eq!(key_to_code(Key::F30), None);
        assert_eq!(key_to_code(Key::ControlLeft).as_deref(), Some("ControlLeft"));
        assert_eq!(key_to_code(Key::OpenBracket).as_deref(), Some("BracketLeft"));
        assert_eq!(key_to_code(Key::SuperLeft).as_deref(), Some("MetaLeft"));
    }
}
