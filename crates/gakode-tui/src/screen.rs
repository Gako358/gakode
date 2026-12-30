use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// Renders a buffer into plain text lines, used by `App::screen` and `Harness::screen`.
pub(crate) fn buffer_to_lines(buf: &Buffer, area: Rect) -> Vec<String> {
    (0..area.height)
        .map(|row| {
            (0..area.width)
                .map(|col| {
                    buf.cell((area.x + col, area.y + row))
                        .map(|cell| cell.symbol())
                        .unwrap_or(" ")
                        .to_string()
                })
                .collect::<String>()
        })
        .collect()
}
