//! The plain text of what a terminal printed, for the `terminal` tool
//! ([web workspace §4.4](../../../../docs/design/web-workspace.md#44-terminals)):
//! its output replayed onto rows the way a terminal draws them, without
//! colors or other escape sequences.
//!
//! Each part of the output is laid out at the size the terminal had when it
//! was printed, and a line the terminal wrapped at its right margin comes back
//! as one line. The rows have no fixed count: cursor moves, overwrites and
//! erasures act on the rows printed so far, a full clear starts the text
//! over, and what a full-screen program draws on the alternate screen is left
//! out.

use super::complete;
use lacus_agent_capabilities::host_platform::PtySize;
use std::collections::VecDeque;
use unicode_width::UnicodeWidthChar;

/// The most columns or rows a terminal has (`size` takes 2 to 1,000 columns
/// and 1 to 1,000 rows), so no sequence moves the cursor further.
const MAX_SIZE: usize = 1000;
/// Cap retained screen rows during ANSI replay so pathological wide-column +
/// line-feed output cannot amplify memory beyond a few megabytes while still
/// keeping more than `MAX_LINES` + one full screen of history.
const MAX_SCREEN_LINES: usize = 2048;

/// The rendered lines, oldest first, without trailing blanks.
pub(super) struct Text {
    pub(super) lines: Vec<String>,
    /// A full-screen program, such as an editor or a pager, is showing.
    pub(super) full_screen: bool,
}

/// Replays `output`, laying out the bytes from each offset of `sizes` on at
/// that size; the first size also holds before its offset.
pub(super) fn render(output: &[u8], sizes: &[(usize, PtySize)]) -> Text {
    let first = sizes
        .first()
        .map_or(PtySize { cols: 80, rows: 24 }, |(_, size)| *size);
    let mut screen = Screen::new(first);
    let mut parser = Parser::Ground;
    let mut from = 0;
    for (at, size) in &sizes[sizes.len().min(1)..] {
        // A size that came between the bytes of a character holds after it.
        let to = (*at).clamp(from, output.len());
        let to = from + complete(&output[from..to]);
        parser = play(&output[from..to], parser, &mut screen);
        screen.resize(*size);
        from = to;
    }
    play(&output[from..], parser, &mut screen);
    screen.finish()
}

fn play(bytes: &[u8], mut parser: Parser, screen: &mut Screen) -> Parser {
    for ch in String::from_utf8_lossy(bytes).chars() {
        parser = parser.advance(ch, screen);
    }
    parser
}

#[derive(Clone)]
enum Cell {
    Char(char),
    /// A character with the zero-width ones after it, such as combining marks.
    Joined(Box<str>),
    /// The second column of a wide character.
    Tail,
    /// The last column, left empty when a wide character did not fit before
    /// the margin and went to the next row.
    Pad,
}

impl Cell {
    fn blank() -> Self {
        Self::Char(' ')
    }

    fn push_to(&self, text: &mut String) {
        match self {
            Self::Char(ch) => text.push(*ch),
            Self::Joined(joined) => text.push_str(joined),
            Self::Tail | Self::Pad => {}
        }
    }
}

struct Line {
    /// One per column, from the first.
    cells: Vec<Cell>,
    /// Whether this row continues the row above, which the terminal wrapped
    /// at its right margin when it was this many columns wide.
    wrapped: Option<usize>,
}

impl Line {
    fn new() -> Self {
        Self {
            cells: Vec::new(),
            wrapped: None,
        }
    }
}

struct Screen {
    lines: VecDeque<Line>,
    row: usize,
    col: usize,
    /// The cursor is past the last column: the next character wraps first.
    pending: bool,
    /// What `ESC 7` saved: the cursor's row on the screen, and its column.
    saved: (usize, usize),
    cols: usize,
    rows: usize,
    autowrap: bool,
    alternate: bool,
}

impl Screen {
    fn new(size: PtySize) -> Self {
        let mut lines = VecDeque::with_capacity(64);
        lines.push_back(Line::new());
        Self {
            lines,
            row: 0,
            col: 0,
            pending: false,
            saved: (0, 0),
            cols: usize::from(size.cols).clamp(2, MAX_SIZE),
            rows: usize::from(size.rows).clamp(1, MAX_SIZE),
            autowrap: true,
            alternate: false,
        }
    }

    /// The terminal took another size. Rows printed before keep their
    /// columns; what comes next is laid out at the new width.
    fn resize(&mut self, size: PtySize) {
        let cols = usize::from(size.cols).clamp(2, MAX_SIZE);
        let rows = usize::from(size.rows).clamp(1, MAX_SIZE);
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        let columns_changed = cols != self.cols;
        (self.cols, self.rows) = (cols, rows);
        if self.pending && columns_changed {
            self.col += 1;
            self.pending = false;
        }
        self.col = self.col.min(cols - 1);
    }

    fn finish(self) -> Text {
        let mut lines: Vec<String> = Vec::new();
        for (index, line) in self.lines.iter().enumerate() {
            let mut text = String::with_capacity(line.cells.len());
            for cell in &line.cells {
                cell.push_to(&mut text);
            }
            // The row below continues this one, blank columns included.
            if let Some(width) = self.lines.get(index + 1).and_then(|next| next.wrapped) {
                text.extend(std::iter::repeat_n(
                    ' ',
                    width.saturating_sub(line.cells.len()),
                ));
            }
            match lines.last_mut() {
                Some(last) if line.wrapped.is_some() => last.push_str(&text),
                _ => lines.push(text),
            }
        }
        for line in &mut lines {
            line.truncate(line.trim_end().len());
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        Text {
            lines,
            full_screen: self.alternate,
        }
    }

    fn line(&mut self) -> &mut Line {
        while self.lines.len() <= self.row {
            self.lines.push_back(Line::new());
            if self.lines.len() > MAX_SCREEN_LINES {
                self.lines.pop_front();
                self.row = self.row.saturating_sub(1);
            }
        }
        &mut self.lines[self.row]
    }

    /// The first row of the screen: what an absolute row counts from.
    fn top(&self) -> usize {
        self.lines.len().saturating_sub(self.rows)
    }

    /// The last row of the screen, which may not be printed yet.
    fn bottom(&self) -> usize {
        self.top() + self.rows - 1
    }

    /// The cursor's column for an erasure: past the last one while a wrap
    /// is pending.
    fn erase_col(&self) -> usize {
        self.col + usize::from(self.pending)
    }

    fn print(&mut self, ch: char) {
        let width = ch.width().unwrap_or(0);
        if width == 0 {
            let col = self.erase_col();
            join(&mut self.line().cells, col, ch);
            return;
        }
        if self.pending {
            self.wrap();
        }
        if self.col + width > self.cols {
            if self.autowrap {
                let col = self.col;
                set(&mut self.line().cells, col, Cell::Pad);
                self.wrap();
            } else {
                self.col = self.cols - width;
            }
        }
        let col = self.col;
        let cells = &mut self.line().cells;
        for at in col..col + width {
            unpair(cells, at);
        }
        if cells.len() < col + width {
            cells.resize(col + width, Cell::blank());
        }
        cells[col] = Cell::Char(ch);
        if width == 2 {
            cells[col + 1] = Cell::Tail;
        }
        if col + width < self.cols {
            self.col = col + width;
        } else {
            self.col = self.cols - 1;
            self.pending = self.autowrap;
        }
    }

    /// Goes on at the start of the next row, which continues this one.
    fn wrap(&mut self) {
        let width = self.cols;
        self.line_feed();
        self.line().wrapped = Some(width);
        self.col = 0;
    }

    /// The next row, a new one below the last; a line feed ends a line.
    fn line_feed(&mut self) {
        self.pending = false;
        self.row += 1;
        self.line().wrapped = None;
    }

    fn control(&mut self, ch: char) {
        match ch {
            '\n' | '\u{b}' | '\u{c}' => self.line_feed(),
            '\r' => {
                self.col = 0;
                self.pending = false;
            }
            '\u{8}' => {
                self.col = self.col.saturating_sub(1);
                self.pending = false;
            }
            '\t' if !self.pending => self.col = ((self.col / 8 + 1) * 8).min(self.cols - 1),
            _ => {}
        }
    }

    fn clear(&mut self) {
        self.lines.clear();
        self.lines.push_back(Line::new());
        self.row = 0;
        self.pending = false;
    }

    /// Moves the cursor up `count` rows, no higher than the screen's top.
    fn up(&mut self, count: usize) {
        self.row = self.row.saturating_sub(count).max(self.top().min(self.row));
        self.pending = false;
    }

    /// Moves the cursor down `count` rows, no lower than the screen's bottom.
    fn down(&mut self, count: usize) {
        self.row = (self.row + count).min(self.bottom().max(self.row));
        self.pending = false;
        self.line();
    }

    /// Puts the cursor on the screen's `row`th row and `col`th column,
    /// counted from 1.
    fn goto(&mut self, row: Option<usize>, col: Option<usize>) {
        if let Some(row) = row {
            self.row = self.top() + row.min(self.rows) - 1;
            self.line();
        }
        if let Some(col) = col {
            self.col = (col - 1).min(self.cols - 1);
        }
        self.pending = false;
    }

    /// Inserts `count` blank rows at the cursor's; the screen's last rows go.
    fn insert_rows(&mut self, count: usize) {
        self.line();
        let (end, row, count) = (self.top() + self.rows, self.row, count.min(self.rows));
        for _ in 0..count {
            self.lines.insert(row, Line::new());
        }
        self.lines.truncate(end.max(row + 1));
        if let Some(next) = self.lines.get_mut(row + count) {
            next.wrapped = None;
        }
        self.pending = false;
    }

    /// Deletes `count` rows from the cursor's; blank rows come in at the
    /// bottom.
    fn delete_rows(&mut self, count: usize) {
        let row = self.row;
        let end = (row + count).min(self.lines.len());
        if row < end {
            self.lines.drain(row..end);
            self.lines
                .extend(std::iter::repeat_with(Line::new).take(end - row));
        }
        self.line().wrapped = None;
        self.pending = false;
    }

    fn escape(&mut self, ch: char) {
        match ch {
            '7' => self.saved = (self.row.saturating_sub(self.top()), self.col),
            '8' => {
                let (row, col) = self.saved;
                self.goto(Some(row + 1), Some(col + 1));
            }
            'c' => {
                self.clear();
                self.col = 0;
                self.autowrap = true;
                self.alternate = false;
            }
            'D' => self.line_feed(),
            'E' => {
                self.line_feed();
                self.col = 0;
            }
            'M' if self.row > self.top() => self.up(1),
            'M' => self.insert_rows(1),
            _ => {}
        }
    }

    fn csi(&mut self, params: &str, intermediates: bool, action: char) {
        let private = params.starts_with(['?', '<', '=', '>']);
        let numbers: Vec<usize> = params
            .trim_start_matches(['?', '<', '=', '>'])
            .split(';')
            .map(|part| {
                part.split(':')
                    .next()
                    .and_then(|digits| digits.parse().ok())
                    .unwrap_or(0)
            })
            .collect();
        let raw = |index: usize| numbers.get(index).copied().unwrap_or(0);
        let count = |index: usize| raw(index).clamp(1, MAX_SIZE);
        if private || intermediates {
            if private && params.starts_with('?') && matches!(action, 'h' | 'l') {
                for mode in &numbers {
                    match mode {
                        7 => self.autowrap = action == 'h',
                        47 | 1047 | 1049 => self.alternate = action == 'h',
                        _ => {}
                    }
                }
            }
            return;
        }
        match action {
            'A' => self.up(count(0)),
            'B' | 'e' => self.down(count(0)),
            'C' | 'a' => {
                self.col = (self.col + count(0)).min(self.cols - 1);
                self.pending = false;
            }
            'D' => {
                self.col = self.col.saturating_sub(count(0));
                self.pending = false;
            }
            'E' => {
                self.down(count(0));
                self.col = 0;
            }
            'F' => {
                self.up(count(0));
                self.col = 0;
            }
            'G' | '`' => self.goto(None, Some(count(0))),
            'H' | 'f' => self.goto(Some(count(0)), Some(count(1))),
            'd' => self.goto(Some(count(0)), None),
            'J' => {
                self.line();
                let (top, row, col) = (self.top(), self.row, self.erase_col());
                match raw(0) {
                    0 => {
                        let line = self.line();
                        truncate(&mut line.cells, col);
                        if col == 0 {
                            line.wrapped = None;
                        }
                        for line in self.lines.range_mut(row + 1..) {
                            *line = Line::new();
                        }
                    }
                    1 => {
                        for line in self.lines.range_mut(top.min(row)..row) {
                            *line = Line::new();
                        }
                        let line = self.line();
                        blank(&mut line.cells, 0, col + 1);
                        line.wrapped = None;
                    }
                    _ => self.clear(),
                }
            }
            'K' => {
                let col = self.erase_col();
                let line = self.line();
                match raw(0) {
                    0 => truncate(&mut line.cells, col),
                    1 => blank(&mut line.cells, 0, col + 1),
                    _ => {
                        line.cells.clear();
                        line.wrapped = None;
                    }
                }
            }
            'P' => {
                self.pending = false;
                let (col, n) = (self.col, count(0));
                let cells = &mut self.line().cells;
                if col < cells.len() {
                    unpair(cells, col);
                    let end = (col + n).min(cells.len());
                    if end > col {
                        unpair(cells, end - 1);
                    }
                    cells.drain(col..end);
                }
            }
            '@' => {
                self.pending = false;
                let (col, n, cols) = (self.col, count(0), self.cols);
                let cells = &mut self.line().cells;
                if col < cells.len() {
                    if matches!(cells[col], Cell::Tail) {
                        if col > 0 {
                            cells[col - 1] = Cell::blank();
                        }
                        cells[col] = Cell::blank();
                    }
                    cells.splice(col..col, std::iter::repeat_n(Cell::blank(), n));
                    if cells.len() > cols {
                        unpair(cells, cols);
                        cells.truncate(cols);
                    }
                }
            }
            'X' => {
                self.pending = false;
                let (col, n) = (self.col, count(0));
                blank(&mut self.line().cells, col, col + n);
            }
            'L' => self.insert_rows(count(0)),
            'M' => self.delete_rows(count(0)),
            's' => self.escape('7'),
            'u' => self.escape('8'),
            _ => {}
        }
    }
}

/// Puts the zero-width `ch` with the character before `col`, if any.
fn join(cells: &mut [Cell], col: usize, ch: char) {
    const MAX_JOINED_BYTES: usize = 64;
    let Some(mut at) = col.checked_sub(1).filter(|at| *at < cells.len()) else {
        return;
    };
    if matches!(cells[at], Cell::Tail) {
        let Some(head) = at.checked_sub(1) else {
            return;
        };
        at = head;
    }
    let existing_bytes = match &cells[at] {
        Cell::Char(c) => c.len_utf8(),
        Cell::Joined(s) => s.len(),
        Cell::Tail | Cell::Pad => 0,
    };
    if existing_bytes + ch.len_utf8() > MAX_JOINED_BYTES {
        return;
    }
    let mut joined = String::with_capacity(existing_bytes + ch.len_utf8());
    cells[at].push_to(&mut joined);
    joined.push(ch);
    cells[at] = Cell::Joined(joined.into());
}

/// Puts `cell` in column `col`.
fn set(cells: &mut Vec<Cell>, col: usize, cell: Cell) {
    unpair(cells, col);
    if cells.len() <= col {
        cells.resize(col + 1, Cell::blank());
    }
    cells[col] = cell;
}

/// Blanks the other half of a wide character at `at` before `at` is
/// overwritten, so no half of one stays.
fn unpair(cells: &mut [Cell], at: usize) {
    if at >= cells.len() {
        return;
    }
    if matches!(cells[at], Cell::Tail) && at > 0 {
        cells[at - 1] = Cell::blank();
    }
    if matches!(cells.get(at + 1), Some(Cell::Tail)) {
        cells[at + 1] = Cell::blank();
    }
}

fn truncate(cells: &mut Vec<Cell>, col: usize) {
    if col < cells.len() {
        unpair(cells, col);
        cells.truncate(col);
    }
}

fn blank(cells: &mut [Cell], from: usize, to: usize) {
    let to = to.min(cells.len());
    if from >= to {
        return;
    }
    unpair(cells, from);
    unpair(cells, to - 1);
    for cell in &mut cells[from..to] {
        *cell = Cell::blank();
    }
}

/// Where the reading of escape sequences stands; each sequence is applied
/// to the screen once it ends.
enum Parser {
    Ground,
    Escape,
    /// The one character after `ESC (`, `ESC #` and the like.
    EscapeArgument,
    Csi {
        params: String,
        intermediates: bool,
    },
    /// An OSC, DCS, SOS, PM or APC string, ended by BEL or ST.
    Text,
    /// `ESC` inside such a string: the start of ST, or of a new sequence.
    TextEscape,
}

impl Parser {
    fn advance(self, ch: char, screen: &mut Screen) -> Self {
        if screen.alternate {
            return self.skip(ch, screen);
        }
        match self {
            Self::Ground => match ch {
                '\u{1b}' => Self::Escape,
                '\u{9b}' => Self::csi(),
                '\u{9d}' | '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => Self::Text,
                '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' => {
                    screen.control(ch);
                    Self::Ground
                }
                _ => {
                    screen.print(ch);
                    Self::Ground
                }
            },
            Self::Escape => match ch {
                '[' => Self::csi(),
                ']' | 'P' | 'X' | '^' | '_' => Self::Text,
                '(' | ')' | '*' | '+' | '-' | '.' | '/' | '#' | '%' | ' ' => Self::EscapeArgument,
                '\u{1b}' => Self::Escape,
                '\u{0}'..='\u{1f}' => {
                    screen.control(ch);
                    Self::Escape
                }
                _ => {
                    screen.escape(ch);
                    Self::Ground
                }
            },
            Self::EscapeArgument => Self::Ground,
            Self::Csi {
                mut params,
                mut intermediates,
            } => match ch {
                '0'..='?' => {
                    if params.len() < 64 {
                        params.push(ch);
                    }
                    Self::Csi {
                        params,
                        intermediates,
                    }
                }
                ' '..='/' => {
                    intermediates = true;
                    Self::Csi {
                        params,
                        intermediates,
                    }
                }
                '@'..='~' => {
                    screen.csi(&params, intermediates, ch);
                    Self::Ground
                }
                '\u{1b}' => Self::Escape,
                '\u{0}'..='\u{1f}' => {
                    screen.control(ch);
                    Self::Csi {
                        params,
                        intermediates,
                    }
                }
                '\u{7f}' => Self::Csi {
                    params,
                    intermediates,
                },
                _ => {
                    screen.print(ch);
                    Self::Ground
                }
            },
            Self::Text => match ch {
                '\u{7}' | '\u{9c}' => Self::Ground,
                '\u{1b}' => Self::TextEscape,
                _ => Self::Text,
            },
            Self::TextEscape => match ch {
                '\\' => Self::Ground,
                _ => Self::Escape.advance(ch, screen),
            },
        }
    }

    fn csi() -> Self {
        Self::Csi {
            params: String::new(),
            intermediates: false,
        }
    }

    /// On the alternate screen only a full reset, or the mode that leaves
    /// it, counts; the sequences are read so their ends are found.
    fn skip(self, ch: char, screen: &mut Screen) -> Self {
        match self {
            Self::Ground => match ch {
                '\u{1b}' => Self::Escape,
                '\u{9b}' => Self::csi(),
                _ => Self::Ground,
            },
            Self::Escape => match ch {
                '[' => Self::csi(),
                ']' | 'P' | 'X' | '^' | '_' => Self::Text,
                '(' | ')' | '*' | '+' | '-' | '.' | '/' | '#' | '%' | ' ' => Self::EscapeArgument,
                '\u{1b}' => Self::Escape,
                'c' => {
                    screen.escape('c');
                    Self::Ground
                }
                _ => Self::Ground,
            },
            Self::EscapeArgument => Self::Ground,
            Self::Csi {
                mut params,
                intermediates,
            } => match ch {
                '0'..='?' => {
                    if params.len() < 64 {
                        params.push(ch);
                    }
                    Self::Csi {
                        params,
                        intermediates,
                    }
                }
                ' '..='/' => Self::Csi {
                    params,
                    intermediates: true,
                },
                '@'..='~' => {
                    if ch == 'l' && params.starts_with('?') && !intermediates {
                        screen.csi(&params, false, ch);
                    }
                    Self::Ground
                }
                '\u{1b}' => Self::Escape,
                _ => Self::Csi {
                    params,
                    intermediates,
                },
            },
            Self::Text => match ch {
                '\u{7}' | '\u{9c}' => Self::Ground,
                '\u{1b}' => Self::TextEscape,
                _ => Self::Text,
            },
            Self::TextEscape => match ch {
                '\\' => Self::Ground,
                _ => Self::Escape.skip(ch, screen),
            },
        }
    }
}
