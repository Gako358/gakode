//! Encode mouse events into the SGR or normal xterm mouse protocol,
//! depending on whether and how the program asked for mouse reporting.

use alacritty_terminal::term::TermMode;
use gakode_core::{Mods, MouseButton, MouseKind};

pub fn encode(
    kind: MouseKind,
    button: MouseButton,
    row: u16,
    col: u16,
    mods: &Mods,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    if matches!(kind, MouseKind::Move) && !mode.contains(TermMode::MOUSE_MOTION) {
        return None;
    }
    if matches!(kind, MouseKind::Drag) && !mode.intersects(TermMode::MOUSE_MOTION) {
        return None;
    }
    let (code, release) = button_code(kind, button, mods)?;
    let sgr = mode.contains(TermMode::SGR_MOUSE);
    if sgr {
        let suffix = if release { 'm' } else { 'M' };
        Some(format!("\x1b[<{code};{col};{row}{suffix}").into_bytes())
    } else {
        let cb = 32u16 + code;
        let cx = 32u16 + col.min(222);
        let cy = 32u16 + row.min(222);
        Some(vec![0x1b, b'[', b'M', cb as u8, cx as u8, cy as u8])
    }
}

fn button_code(kind: MouseKind, button: MouseButton, mods: &Mods) -> Option<(u16, bool)> {
    let mod_bits = (mods.shift as u16) * 4 + (mods.alt as u16) * 8 + (mods.ctrl as u16) * 16;
    match kind {
        MouseKind::Down => Some((base_button(button)? + mod_bits, false)),
        MouseKind::Up => Some((base_button(button).unwrap_or(0) + mod_bits, true)),
        MouseKind::Drag => Some((base_button(button)? + 32 + mod_bits, false)),
        MouseKind::Move => Some((35 + mod_bits, false)),
        MouseKind::ScrollUp => Some((64 + mod_bits, false)),
        MouseKind::ScrollDown => Some((65 + mod_bits, false)),
    }
}

fn base_button(button: MouseButton) -> Option<u16> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        MouseButton::None => None,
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
    fn ignored_when_program_did_not_ask() {
        let bytes = encode(
            MouseKind::Down,
            MouseButton::Left,
            1,
            1,
            &no_mods(),
            TermMode::empty(),
        );
        assert!(bytes.is_none());
    }

    #[test]
    fn sgr_press_and_release() {
        let mode = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
        let down = encode(MouseKind::Down, MouseButton::Left, 4, 9, &no_mods(), mode).unwrap();
        assert_eq!(down, b"\x1b[<0;9;4M");
        let up = encode(MouseKind::Up, MouseButton::Left, 4, 9, &no_mods(), mode).unwrap();
        assert_eq!(up, b"\x1b[<0;9;4m");
    }

    #[test]
    fn scroll_reports_regardless_of_click_mode() {
        let mode = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
        let scroll = encode(
            MouseKind::ScrollUp,
            MouseButton::None,
            2,
            2,
            &no_mods(),
            mode,
        )
        .unwrap();
        assert_eq!(scroll, b"\x1b[<64;2;2M");
    }

    #[test]
    fn motion_only_reported_when_negotiated() {
        let click_only = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
        assert!(
            encode(
                MouseKind::Move,
                MouseButton::None,
                1,
                1,
                &no_mods(),
                click_only
            )
            .is_none()
        );
        let with_motion = click_only | TermMode::MOUSE_MOTION;
        assert!(
            encode(
                MouseKind::Move,
                MouseButton::None,
                1,
                1,
                &no_mods(),
                with_motion
            )
            .is_some()
        );
    }

    #[test]
    fn normal_mode_offsets_by_32() {
        let mode = TermMode::MOUSE_REPORT_CLICK;
        let bytes = encode(MouseKind::Down, MouseButton::Left, 1, 1, &no_mods(), mode).unwrap();
        assert_eq!(bytes, vec![0x1b, b'[', b'M', 32, 33, 33]);
    }
}
