use gakode_core::{InputEvent, Key, KeyCode, Mods, MouseButton, MouseKind};

#[test]
fn ctrl_space_parses_to_ctrl_plus_space() {
    let key: Key = "C-SPC".parse().unwrap();
    assert_eq!(key.code, KeyCode::Char(' '));
    assert!(key.mods.ctrl);
    assert!(!key.mods.alt);
}

#[test]
fn simple_letter_with_ctrl_parses() {
    let key: Key = "C-w".parse().unwrap();
    assert_eq!(key.code, KeyCode::Char('w'));
    assert!(key.mods.ctrl);
}

#[test]
fn named_keys_parse() {
    assert_eq!("TAB".parse::<Key>().unwrap().code, KeyCode::Tab);
    assert_eq!("RET".parse::<Key>().unwrap().code, KeyCode::Enter);
    assert_eq!("ESC".parse::<Key>().unwrap().code, KeyCode::Esc);
    assert_eq!("F5".parse::<Key>().unwrap().code, KeyCode::F(5));
}

#[test]
fn display_round_trips_through_from_str() {
    for s in ["C-SPC", "M-x", "C-w", "RET", "ESC", "TAB", "F12", "a"] {
        let key: Key = s.parse().unwrap();
        let shown = key.to_string();
        let back: Key = shown.parse().unwrap();
        assert_eq!(key, back, "round trip of {s}");
    }
}

#[test]
fn invalid_key_is_rejected() {
    assert!("".parse::<Key>().is_err());
    assert!("ab".parse::<Key>().is_err());
}

#[test]
fn key_serializes_as_plain_string() {
    let key: Key = "C-SPC".parse().unwrap();
    let json = serde_json::to_string(&key).unwrap();
    assert_eq!(json, "\"C-SPC\"");
    let back: Key = serde_json::from_str(&json).unwrap();
    assert_eq!(key, back);
}

#[test]
fn input_event_json_round_trips_and_is_tagged() {
    let event = InputEvent::Mouse {
        kind: MouseKind::ScrollUp,
        button: MouseButton::None,
        row: 3,
        col: 4,
        mods: Mods::default(),
    };
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["type"], "mouse");
    assert_eq!(json["kind"], "scroll_up");
    let back: InputEvent = serde_json::from_value(json).unwrap();
    assert_eq!(event, back);
}
