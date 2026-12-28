//! winit key codes to the engine's keys, shared by the Mac and Android hosts.

use crate::core::Key;
use crate::input::KeyCode as K;
use winit::keyboard::KeyCode;

pub(crate) fn map_key(k: KeyCode) -> Option<Key> {
    Some(match k {
        KeyCode::Space => Key::Space,
        KeyCode::Escape => Key::Escape,
        KeyCode::Enter => Key::Enter,
        KeyCode::Digit1 => Key::Digit1,
        KeyCode::Digit2 => Key::Digit2,
        KeyCode::Digit3 => Key::Digit3,
        KeyCode::KeyA => Key::A,
        KeyCode::KeyB => Key::B,
        KeyCode::KeyH => Key::H,
        KeyCode::KeyP => Key::P,
        KeyCode::KeyR => Key::R,
        KeyCode::F3 => Key::F3,
        _ => return None,
    })
}

/// Physical key to `input::KeyCode` (US layout positions).
pub(crate) fn map_code(k: KeyCode) -> Option<K> {
    Some(match k {
        KeyCode::KeyA => K::A, KeyCode::KeyB => K::B, KeyCode::KeyC => K::C, KeyCode::KeyD => K::D,
        KeyCode::KeyE => K::E, KeyCode::KeyF => K::F, KeyCode::KeyG => K::G, KeyCode::KeyH => K::H,
        KeyCode::KeyI => K::I, KeyCode::KeyJ => K::J, KeyCode::KeyK => K::K, KeyCode::KeyL => K::L,
        KeyCode::KeyM => K::M, KeyCode::KeyN => K::N, KeyCode::KeyO => K::O, KeyCode::KeyP => K::P,
        KeyCode::KeyQ => K::Q, KeyCode::KeyR => K::R, KeyCode::KeyS => K::S, KeyCode::KeyT => K::T,
        KeyCode::KeyU => K::U, KeyCode::KeyV => K::V, KeyCode::KeyW => K::W, KeyCode::KeyX => K::X,
        KeyCode::KeyY => K::Y, KeyCode::KeyZ => K::Z,
        KeyCode::Digit0 | KeyCode::Numpad0 => K::Digit0, KeyCode::Digit1 | KeyCode::Numpad1 => K::Digit1,
        KeyCode::Digit2 | KeyCode::Numpad2 => K::Digit2, KeyCode::Digit3 | KeyCode::Numpad3 => K::Digit3,
        KeyCode::Digit4 | KeyCode::Numpad4 => K::Digit4, KeyCode::Digit5 | KeyCode::Numpad5 => K::Digit5,
        KeyCode::Digit6 | KeyCode::Numpad6 => K::Digit6, KeyCode::Digit7 | KeyCode::Numpad7 => K::Digit7,
        KeyCode::Digit8 | KeyCode::Numpad8 => K::Digit8, KeyCode::Digit9 | KeyCode::Numpad9 => K::Digit9,
        KeyCode::ArrowLeft => K::Left, KeyCode::ArrowRight => K::Right, KeyCode::ArrowUp => K::Up, KeyCode::ArrowDown => K::Down,
        KeyCode::Space => K::Space, KeyCode::Enter => K::Enter, KeyCode::Escape => K::Escape, KeyCode::Tab => K::Tab,
        KeyCode::Backspace => K::Backspace, KeyCode::Delete => K::Delete, KeyCode::Home => K::Home, KeyCode::End => K::End,
        KeyCode::PageUp => K::PageUp, KeyCode::PageDown => K::PageDown,
        KeyCode::Minus => K::Minus, KeyCode::Equal => K::Equal, KeyCode::Comma => K::Comma, KeyCode::Period => K::Period,
        KeyCode::Slash => K::Slash, KeyCode::Backslash => K::Backslash, KeyCode::Semicolon => K::Semicolon,
        KeyCode::Quote => K::Quote, KeyCode::Backquote => K::Backquote,
        KeyCode::BracketLeft => K::BracketLeft, KeyCode::BracketRight => K::BracketRight,
        KeyCode::NumpadAdd => K::NumpadAdd, KeyCode::NumpadSubtract => K::NumpadSubtract, KeyCode::NumpadEnter => K::NumpadEnter,
        KeyCode::F1 => K::F1, KeyCode::F2 => K::F2, KeyCode::F3 => K::F3, KeyCode::F4 => K::F4,
        KeyCode::F5 => K::F5, KeyCode::F6 => K::F6, KeyCode::F7 => K::F7, KeyCode::F8 => K::F8,
        KeyCode::F9 => K::F9, KeyCode::F10 => K::F10, KeyCode::F11 => K::F11, KeyCode::F12 => K::F12,
        KeyCode::ShiftLeft | KeyCode::ShiftRight => K::Shift,
        KeyCode::ControlLeft | KeyCode::ControlRight => K::Control,
        KeyCode::AltLeft | KeyCode::AltRight => K::Alt,
        KeyCode::SuperLeft | KeyCode::SuperRight => K::Super,
        _ => return None,
    })
}
