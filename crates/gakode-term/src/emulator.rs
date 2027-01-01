//! Wraps an `alacritty_terminal::Term` and its VTE parser, and converts its
//! grid into the contract's `Row`/`Style`/`Cursor` types.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event as AlacEvent, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags as CellFlags};
use alacritty_terminal::term::{Config as TermConfig, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    Color as AnsiColor, CursorShape as AnsiCursorShape, NamedColor, Processor,
};
use gakode_contracts::{Color, Cursor, CursorShape, Row, Run, Style};

#[derive(Clone)]
struct EventProxy(Arc<Mutex<VecDeque<AlacEvent>>>);

impl EventListener for EventProxy {
    fn send_event(&self, event: AlacEvent) {
        self.0.lock().unwrap().push_back(event);
    }
}

#[derive(Clone, Copy)]
struct TermSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

pub struct Emulator {
    term: Term<EventProxy>,
    processor: Processor,
    events: Arc<Mutex<VecDeque<AlacEvent>>>,
    cols: u16,
    rows: u16,
    /// Counts calls to `snapshot()`, never to `history_rows()`. Exposed for
    /// tests, to prove that an unwatched terminal builds no screen
    /// snapshot.
    snapshot_builds: AtomicU64,
}

impl Emulator {
    pub fn new(cols: u16, rows: u16, scrollback: u32) -> Self {
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let config = TermConfig {
            scrolling_history: scrollback as usize,
            // Explicit, matching IF-14: OSC 52 write (store) is allowed, read
            // (load) is always refused. This is also alacritty_terminal's
            // own default, named here so an upstream default change cannot
            // silently flip our security-relevant behaviour.
            osc52: Osc52::OnlyCopy,
            ..TermConfig::default()
        };
        let size = TermSize {
            cols: cols as usize,
            rows: rows as usize,
        };
        let term = Term::new(config, &size, EventProxy(events.clone()));
        Self {
            term,
            processor: Processor::new(),
            events,
            cols,
            rows,
            snapshot_builds: AtomicU64::new(0),
        }
    }

    pub fn advance(&mut self, bytes: &[u8]) {
        self.processor.advance(&mut self.term, bytes);
    }

    pub fn take_events(&mut self) -> Vec<AlacEvent> {
        self.events.lock().unwrap().drain(..).collect()
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        self.rows = rows;
        self.term.resize(TermSize {
            cols: cols as usize,
            rows: rows as usize,
        });
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    pub fn mouse_enabled(&self) -> bool {
        self.mode().intersects(TermMode::MOUSE_MODE)
    }

    pub fn alt_screen(&self) -> bool {
        self.mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn scrollback_len(&self) -> u32 {
        self.term.history_size() as u32
    }

    /// `None` when the program hid the cursor (DECTCEM off). The column is
    /// adjusted back onto the wide character's first cell when the real
    /// cursor position lands on that character's invisible second cell.
    pub fn cursor(&self) -> Option<Cursor> {
        if !self.mode().contains(TermMode::SHOW_CURSOR) {
            return None;
        }
        let grid = self.term.grid();
        let mut point = grid.cursor.point;
        if grid[point].flags.contains(CellFlags::WIDE_CHAR_SPACER) {
            point.column -= 1;
        }
        let shape = match self.term.cursor_style().shape {
            AnsiCursorShape::Underline => CursorShape::Underline,
            AnsiCursorShape::Beam => CursorShape::Beam,
            AnsiCursorShape::Block | AnsiCursorShape::HollowBlock | AnsiCursorShape::Hidden => {
                CursorShape::Block
            }
        };
        Some(Cursor {
            row: point.line.0.max(0) as u16,
            col: point.column.0 as u16,
            shape,
        })
    }

    pub fn snapshot(&self) -> Vec<Row> {
        self.snapshot_builds.fetch_add(1, Ordering::Relaxed);
        (0..self.rows)
            .map(|y| self.build_row(Line(y as i32), y as u32))
            .collect()
    }

    pub fn snapshot_builds(&self) -> u64 {
        self.snapshot_builds.load(Ordering::Relaxed)
    }

    /// `from` counts upward from the screen: `from == 0` is the newest
    /// scrollback line, the one directly above the screen; `from == 1` is
    /// the line above that, and so on. Each returned `Row.y` equals its own
    /// distance from the screen (so it also counts upward from the screen,
    /// independent of `count`), and rows come back oldest first: the first
    /// element of the result is the furthest line in the requested window,
    /// the last element is the one closest to (i.e. just above) the screen.
    /// A `from`/`count` range that reaches past the oldest available line is
    /// simply truncated, never an error.
    pub fn history_rows(&self, from: u32, count: u16) -> Vec<Row> {
        let topmost = self.term.topmost_line().0;
        let mut rows = Vec::new();
        for i in (0..u32::from(count)).rev() {
            let y = from + i;
            let Some(offset) = y.checked_add(1).and_then(|o| i32::try_from(o).ok()) else {
                continue;
            };
            let line = Line(-offset);
            if line.0 < topmost {
                continue;
            }
            rows.push(self.build_row(line, y));
        }
        rows
    }

    fn build_row(&self, line: Line, y: u32) -> Row {
        let grid = self.term.grid();
        let mut runs: Vec<Run> = Vec::new();
        let mut current_style: Option<Style> = None;
        let mut text = String::new();
        let mut cells: u16 = 0;
        for x in 0..self.cols {
            let cell = &grid[line][Column(x as usize)];
            if cell.flags.contains(CellFlags::WIDE_CHAR_SPACER) {
                continue;
            }
            let width: u16 = if cell.flags.contains(CellFlags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let style = cell_style(cell);
            if current_style.as_ref() != Some(&style) {
                if let Some(s) = current_style.take() {
                    runs.push(Run {
                        text: std::mem::take(&mut text),
                        cells,
                        style: s,
                    });
                }
                current_style = Some(style);
                cells = 0;
            }
            text.push(cell.c);
            if let Some(extra) = cell.zerowidth() {
                for c in extra {
                    text.push(*c);
                }
            }
            cells += width;
        }
        if let Some(s) = current_style.take() {
            runs.push(Run {
                text,
                cells,
                style: s,
            });
        }
        Row { y, runs }
    }
}

fn cell_style(cell: &Cell) -> Style {
    let mut attrs: u16 = 0;
    if cell.flags.contains(CellFlags::BOLD) {
        attrs |= 1;
    }
    if cell.flags.contains(CellFlags::DIM) {
        attrs |= 2;
    }
    if cell.flags.contains(CellFlags::ITALIC) {
        attrs |= 4;
    }
    if cell.flags.intersects(
        CellFlags::UNDERLINE
            | CellFlags::DOUBLE_UNDERLINE
            | CellFlags::DOTTED_UNDERLINE
            | CellFlags::DASHED_UNDERLINE,
    ) {
        attrs |= 8;
    }
    if cell.flags.contains(CellFlags::INVERSE) {
        attrs |= 16;
    }
    if cell.flags.contains(CellFlags::STRIKEOUT) {
        attrs |= 32;
    }
    if cell.flags.contains(CellFlags::HIDDEN) {
        attrs |= 64;
    }
    if cell.flags.contains(CellFlags::UNDERCURL) {
        attrs |= 128;
    }
    Style {
        fg: convert_color(cell.fg),
        bg: convert_color(cell.bg),
        attrs,
    }
}

fn convert_color(color: AnsiColor) -> Option<Color> {
    match color {
        AnsiColor::Named(named) => named_index(named).map(Color::Index),
        AnsiColor::Spec(rgb) => Some(Color::Rgb(rgb.r, rgb.g, rgb.b)),
        AnsiColor::Indexed(i) => Some(Color::Index(i)),
    }
}

fn named_index(named: NamedColor) -> Option<u8> {
    use NamedColor::*;
    match named {
        Black => Some(0),
        Red => Some(1),
        Green => Some(2),
        Yellow => Some(3),
        Blue => Some(4),
        Magenta => Some(5),
        Cyan => Some(6),
        White => Some(7),
        BrightBlack => Some(8),
        BrightRed => Some(9),
        BrightGreen => Some(10),
        BrightYellow => Some(11),
        BrightBlue => Some(12),
        BrightMagenta => Some(13),
        BrightCyan => Some(14),
        BrightWhite => Some(15),
        _ => None,
    }
}
