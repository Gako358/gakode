use gakode_core::config::{HexColor, ThemeConfig};
use ratatui::style::Color;

fn color(hex: HexColor) -> Color {
    Color::Rgb(hex.0, hex.1, hex.2)
}

/// Bivrost colours: base colours, then code roles, then chat roles, each falling back to
/// its base until set (IF-16, theme option table).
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
    pub red: Color,
    pub coral: Color,
    pub yellow: Color,
    pub green: Color,
    pub purple: Color,
    pub diff_added_bg: Color,
    pub diff_removed_bg: Color,
    pub keyword: Color,
    pub string: Color,
    pub comment: Color,
    pub number: Color,
    pub constant: Color,
    pub function: Color,
    pub type_: Color,
    pub operator: Color,
    pub escape: Color,
    pub regexp: Color,
    pub tag: Color,
    pub attribute: Color,
    pub annotation: Color,
    pub heading: Color,
    pub strong: Color,
    pub emphasis: Color,
    pub link: Color,
    pub inline_code: Color,
    pub quote: Color,
    pub list_marker: Color,
    pub quoted_string: Color,
    pub path: Color,
    pub prose_number: Color,
    pub command: Color,
    /// True exactly when `background` is set; the main background is otherwise left to
    /// the outer terminal.
    pub paint_background: bool,
}

impl Theme {
    pub fn from_config(config: &ThemeConfig) -> Theme {
        let bg = config
            .background
            .map(color)
            .unwrap_or(Color::Rgb(0x0d, 0x11, 0x17));
        let bg_alt = config
            .background_alt
            .map(color)
            .unwrap_or(Color::Rgb(0x16, 0x1b, 0x22));
        let line = config
            .line
            .map(color)
            .unwrap_or(Color::Rgb(0x21, 0x25, 0x2c));
        let gray = config
            .gray
            .map(color)
            .unwrap_or(Color::Rgb(0x2f, 0x35, 0x3c));
        let muted = config
            .muted
            .map(color)
            .unwrap_or(Color::Rgb(0x6e, 0x76, 0x81));
        let fg = config
            .foreground
            .map(color)
            .unwrap_or(Color::Rgb(0xc9, 0xd1, 0xd9));
        let white = config
            .white
            .map(color)
            .unwrap_or(Color::Rgb(0xee, 0xf5, 0xfc));
        let cyan = config
            .cyan
            .map(color)
            .unwrap_or(Color::Rgb(0x82, 0xd2, 0xcf));
        let blue = config
            .blue
            .map(color)
            .unwrap_or(Color::Rgb(0x7a, 0xc1, 0xff));
        let light_blue = config
            .light_blue
            .map(color)
            .unwrap_or(Color::Rgb(0xa3, 0xd6, 0xff));
        let red = config
            .red
            .map(color)
            .unwrap_or(Color::Rgb(0xff, 0x7a, 0x70));
        let coral = config
            .coral
            .map(color)
            .unwrap_or(Color::Rgb(0xf5, 0xb8, 0xa5));
        let yellow = config
            .yellow
            .map(color)
            .unwrap_or(Color::Rgb(0xf1, 0xe1, 0x70));
        let green = config
            .green
            .map(color)
            .unwrap_or(Color::Rgb(0xb6, 0xd1, 0x62));
        let purple = config
            .purple
            .map(color)
            .unwrap_or(Color::Rgb(0xbc, 0x9a, 0xfa));
        let diff_added_bg = config
            .diff_added_background
            .map(color)
            .unwrap_or(Color::Rgb(0x12, 0x26, 0x1e));
        let diff_removed_bg = config
            .diff_removed_background
            .map(color)
            .unwrap_or(Color::Rgb(0x30, 0x1b, 0x1f));

        let keyword = config.keyword.map(color).unwrap_or(red);
        let string = config.string.map(color).unwrap_or(green);
        let comment = config
            .comment
            .map(color)
            .unwrap_or(Color::Rgb(0x8a, 0x93, 0x9e));
        let number = config.number.map(color).unwrap_or(purple);
        let constant = config.constant.map(color).unwrap_or(light_blue);
        let function = config
            .function
            .map(color)
            .unwrap_or(Color::Rgb(0xd2, 0xa8, 0xff));
        let type_ = config.type_.map(color).unwrap_or(cyan);
        let operator = config
            .operator
            .map(color)
            .unwrap_or(Color::Rgb(0xb1, 0xba, 0xc4));
        let escape = config.escape.map(color).unwrap_or(coral);
        let regexp = config.regexp.map(color).unwrap_or(yellow);
        let tag = config.tag.map(color).unwrap_or(blue);
        let attribute = config.attribute.map(color).unwrap_or(cyan);
        let annotation = config.annotation.map(color).unwrap_or(coral);

        let heading = config.heading.map(color).unwrap_or(blue);
        let strong = config.strong.map(color).unwrap_or(fg);
        let emphasis = config.emphasis.map(color).unwrap_or(fg);
        let link = config.link.map(color).unwrap_or(blue);
        let inline_code = config.inline_code.map(color).unwrap_or(cyan);
        let quote = config.quote.map(color).unwrap_or(comment);
        let list_marker = config.list_marker.map(color).unwrap_or(light_blue);
        let quoted_string = config.quoted_string.map(color).unwrap_or(fg);
        let path = config.path.map(color).unwrap_or(fg);
        let prose_number = config.prose_number.map(color).unwrap_or(fg);
        let command = config.command.map(color).unwrap_or(fg);

        Theme {
            bg,
            bg_alt,
            line,
            gray,
            muted,
            fg,
            white,
            cyan,
            blue,
            light_blue,
            red,
            coral,
            yellow,
            green,
            purple,
            diff_added_bg,
            diff_removed_bg,
            keyword,
            string,
            comment,
            number,
            constant,
            function,
            type_,
            operator,
            escape,
            regexp,
            tag,
            attribute,
            annotation,
            heading,
            strong,
            emphasis,
            link,
            inline_code,
            quote,
            list_marker,
            quoted_string,
            path,
            prose_number,
            command,
            paint_background: config.background.is_some(),
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Theme::from_config(&ThemeConfig::default())
    }
}

impl Theme {
    /// Background of an open block: level 1 is `bg` x 1.05, level 2 is `bg` x 1.20, rounded,
    /// matching how Emacs 30 lightens a face's background for a nested `eca-chat-expandable`
    /// block.
    pub fn raised(&self, level: u8) -> Color {
        let factor = match level {
            1 => 1.05,
            2 => 1.20,
            _ => 1.0,
        };
        let Color::Rgb(r, g, b) = self.bg else {
            return self.bg;
        };
        let scale = |channel: u8| (f32::from(channel) * factor).round().min(255.0) as u8;
        Color::Rgb(scale(r), scale(g), scale(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_theme_has_the_bivrost_base_colours_and_no_background_paint() {
        let theme = Theme::default();
        assert_eq!(theme.bg, Color::Rgb(0x0d, 0x11, 0x17));
        assert_eq!(theme.fg, Color::Rgb(0xc9, 0xd1, 0xd9));
        assert_eq!(theme.red, Color::Rgb(0xff, 0x7a, 0x70));
        assert_eq!(theme.keyword, theme.red);
        assert_eq!(theme.quote, theme.comment);
        assert_eq!(theme.quoted_string, theme.fg);
        assert_eq!(theme.path, theme.fg);
        assert_eq!(theme.prose_number, theme.fg);
        assert_eq!(theme.command, theme.fg);
        assert_eq!(theme.strong, theme.fg);
        assert_eq!(theme.emphasis, theme.fg);
        assert!(!theme.paint_background);
    }

    #[test]
    fn a_code_role_follows_its_base_colour_until_set() {
        let config = ThemeConfig {
            red: Some(HexColor(0x11, 0x22, 0x33)),
            ..ThemeConfig::default()
        };
        let theme = Theme::from_config(&config);
        assert_eq!(theme.keyword, Color::Rgb(0x11, 0x22, 0x33));
    }

    #[test]
    fn a_role_override_wins_over_its_base() {
        let config = ThemeConfig {
            red: Some(HexColor(0x11, 0x22, 0x33)),
            keyword: Some(HexColor(0x44, 0x55, 0x66)),
            ..ThemeConfig::default()
        };
        let theme = Theme::from_config(&config);
        assert_eq!(theme.keyword, Color::Rgb(0x44, 0x55, 0x66));
    }

    #[test]
    fn paint_background_is_true_exactly_when_background_is_set() {
        assert!(!Theme::from_config(&ThemeConfig::default()).paint_background);
        let config = ThemeConfig {
            background: Some(HexColor(0, 0, 0)),
            ..ThemeConfig::default()
        };
        assert!(Theme::from_config(&config).paint_background);
    }

    #[test]
    fn raised_backgrounds_match_eca() {
        let theme = Theme::default();
        assert_eq!(theme.raised(1), Color::Rgb(0x0e, 0x12, 0x18));
        assert_eq!(theme.raised(2), Color::Rgb(0x10, 0x14, 0x1c));
        assert_eq!(theme.raised(0), theme.bg);
    }
}
