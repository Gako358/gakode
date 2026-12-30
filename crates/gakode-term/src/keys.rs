//! Encode a `Key` into the bytes a terminal program expects, depending on
//! the terminal's current modes (application cursor/keypad).

use alacritty_terminal::term::TermMode;
use gakode_core::{Key, KeyCode, Mods};

pub fn encode(key: &Key, mode: TermMode) -> Vec<u8> {
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let m = &key.mods;
    match key.code {
        KeyCode::Char(c) => encode_char(c, m),
        KeyCode::Enter => prefix_alt(b"\r".to_vec(), m),
        KeyCode::Esc => vec![0x1b],
        KeyCode::Tab => {
            if m.shift {
                b"\x1b[Z".to_vec()
            } else {
                prefix_alt(b"\t".to_vec(), m)
            }
        }
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Backspace => {
            if m.ctrl {
                vec![0x08]
            } else {
                prefix_alt(vec![0x7f], m)
            }
        }
        KeyCode::Delete => csi_tilde(3, m),
        KeyCode::Insert => csi_tilde(2, m),
        KeyCode::PageUp => csi_tilde(5, m),
        KeyCode::PageDown => csi_tilde(6, m),
        KeyCode::Home => cursor_key(b'H', m, app_cursor),
        KeyCode::End => cursor_key(b'F', m, app_cursor),
        KeyCode::Up => cursor_key(b'A', m, app_cursor),
        KeyCode::Down => cursor_key(b'B', m, app_cursor),
        KeyCode::Right => cursor_key(b'C', m, app_cursor),
        KeyCode::Left => cursor_key(b'D', m, app_cursor),
        KeyCode::F(n) => function_key(n, m),
    }
}

fn prefix_alt(bytes: Vec<u8>, m: &Mods) -> Vec<u8> {
    if m.alt {
        let mut out = vec![0x1b];
        out.extend(bytes);
        out
    } else {
        bytes
    }
}

fn mod_code(m: &Mods) -> Option<u8> {
    if !(m.shift || m.alt || m.ctrl) {
        return None;
    }
    Some(1 + (m.shift as u8) + (m.alt as u8) * 2 + (m.ctrl as u8) * 4)
}

fn cursor_key(letter: u8, m: &Mods, app_cursor: bool) -> Vec<u8> {
    match mod_code(m) {
        Some(code) => format!("\x1b[1;{code}{}", letter as char).into_bytes(),
        None if app_cursor => vec![0x1b, b'O', letter],
        None => vec![0x1b, b'[', letter],
    }
}

fn csi_tilde(n: u8, m: &Mods) -> Vec<u8> {
    match mod_code(m) {
        Some(code) => format!("\x1b[{n};{code}~").into_bytes(),
        None => format!("\x1b[{n}~").into_bytes(),
    }
}

fn function_key(n: u8, m: &Mods) -> Vec<u8> {
    if (1..=4).contains(&n) {
        let letter = (b'P' + (n - 1)) as char;
        return match mod_code(m) {
            Some(code) => format!("\x1b[1;{code}{letter}").into_bytes(),
            None => format!("\x1bO{letter}").into_bytes(),
        };
    }
    let code = match n {
        5 => 15,
        6 => 17,
        7 => 18,
        8 => 19,
        9 => 20,
        10 => 21,
        11 => 23,
        12 => 24,
        _ => return Vec::new(),
    };
    csi_tilde(code, m)
}

fn encode_char(c: char, m: &Mods) -> Vec<u8> {
    if m.ctrl
        && let Some(byte) = ctrl_byte(c)
    {
        return prefix_alt(vec![byte], m);
    }
    let mut buf = [0u8; 4];
    let bytes = c.encode_utf8(&mut buf).as_bytes().to_vec();
    prefix_alt(bytes, m)
}

fn ctrl_byte(c: char) -> Option<u8> {
    let upper = c.to_ascii_uppercase();
    match upper {
        'A'..='Z' => Some(upper as u8 - b'A' + 1),
        '@' => Some(0x00),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '?' => Some(0x7f),
        ' ' => Some(0x00),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_mods() -> Mods {
        Mods {
            ctrl: false,
            alt: false,
            shift: false,
            logo: false,
        }
    }

    #[test]
    fn plain_char_passes_through_as_utf8() {
        let key = Key {
            code: KeyCode::Char('é'),
            mods: no_mods(),
        };
        assert_eq!(encode(&key, TermMode::empty()), "é".as_bytes());
    }

    #[test]
    fn ctrl_letter_encodes_control_byte() {
        let key = Key {
            code: KeyCode::Char('a'),
            mods: Mods {
                ctrl: true,
                ..no_mods()
            },
        };
        assert_eq!(encode(&key, TermMode::empty()), vec![0x01]);
    }

    #[test]
    fn alt_prefixes_escape() {
        let key = Key {
            code: KeyCode::Char('x'),
            mods: Mods {
                alt: true,
                ..no_mods()
            },
        };
        assert_eq!(encode(&key, TermMode::empty()), vec![0x1b, b'x']);
    }

    #[test]
    fn arrow_key_switches_with_app_cursor_mode() {
        let key = Key {
            code: KeyCode::Up,
            mods: no_mods(),
        };
        assert_eq!(encode(&key, TermMode::empty()), b"\x1b[A");
        assert_eq!(encode(&key, TermMode::APP_CURSOR), b"\x1bOA");
    }

    #[test]
    fn ctrl_arrow_uses_csi_modifier_form_even_in_app_mode() {
        let key = Key {
            code: KeyCode::Up,
            mods: Mods {
                ctrl: true,
                ..no_mods()
            },
        };
        assert_eq!(encode(&key, TermMode::APP_CURSOR), b"\x1b[1;5A");
    }

    #[test]
    fn backspace_is_del_and_ctrl_backspace_is_bs() {
        let key = Key {
            code: KeyCode::Backspace,
            mods: no_mods(),
        };
        assert_eq!(encode(&key, TermMode::empty()), vec![0x7f]);
        let ctrl = Key {
            code: KeyCode::Backspace,
            mods: Mods {
                ctrl: true,
                ..no_mods()
            },
        };
        assert_eq!(encode(&ctrl, TermMode::empty()), vec![0x08]);
    }

    #[test]
    fn delete_and_page_keys_use_csi_tilde() {
        let del = Key {
            code: KeyCode::Delete,
            mods: no_mods(),
        };
        assert_eq!(encode(&del, TermMode::empty()), b"\x1b[3~");
        let pgup = Key {
            code: KeyCode::PageUp,
            mods: no_mods(),
        };
        assert_eq!(encode(&pgup, TermMode::empty()), b"\x1b[5~");
    }

    #[test]
    fn function_keys_match_known_codes() {
        let f1 = Key {
            code: KeyCode::F(1),
            mods: no_mods(),
        };
        assert_eq!(encode(&f1, TermMode::empty()), b"\x1bOP");
        let f5 = Key {
            code: KeyCode::F(5),
            mods: no_mods(),
        };
        assert_eq!(encode(&f5, TermMode::empty()), b"\x1b[15~");
    }
}
