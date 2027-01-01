use ratatui::style::Color;

/// Bivrost colours, one field per named colour (IF-16).
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub bg: Color,
    pub bg_alt: Color,
    pub line: Color,
    pub gray: Color,
    pub muted: Color,
    pub fg: Color,
    pub white: Color,
    pub cyan: Color,
    pub blue: Color,
    pub light_blue: Color,
    pub deep_blue: Color,
    pub red: Color,
    pub coral: Color,
    pub yellow: Color,
    pub green: Color,
    pub purple: Color,
    pub diff_added_bg: Color,
    pub diff_removed_bg: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Theme {
            bg: Color::Rgb(0x0d, 0x11, 0x17),
            bg_alt: Color::Rgb(0x16, 0x1b, 0x22),
            line: Color::Rgb(0x21, 0x25, 0x2c),
            gray: Color::Rgb(0x2f, 0x35, 0x3c),
            muted: Color::Rgb(0x6e, 0x76, 0x81),
            fg: Color::Rgb(0xc9, 0xd1, 0xd9),
            white: Color::Rgb(0xee, 0xf5, 0xfc),
            cyan: Color::Rgb(0x82, 0xd2, 0xcf),
            blue: Color::Rgb(0x7a, 0xc1, 0xff),
            light_blue: Color::Rgb(0xa3, 0xd6, 0xff),
            deep_blue: Color::Rgb(0x57, 0xa5, 0xff),
            red: Color::Rgb(0xff, 0x7a, 0x70),
            coral: Color::Rgb(0xf5, 0xb8, 0xa5),
            yellow: Color::Rgb(0xf1, 0xe1, 0x70),
            green: Color::Rgb(0xb6, 0xd1, 0x62),
            purple: Color::Rgb(0xbc, 0x9a, 0xfa),
            diff_added_bg: Color::Rgb(0x12, 0x26, 0x1e),
            diff_removed_bg: Color::Rgb(0x30, 0x1b, 0x1f),
        }
    }
}
