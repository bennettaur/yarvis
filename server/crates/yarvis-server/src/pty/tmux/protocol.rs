//! tmux's control mode as text: the few commands Yarvis sends and the lines
//! tmux answers with. See "CONTROL MODE" in `man tmux`.

use std::fmt;

use crate::pty::session::Size;

/// The session Claude Code keeps its split-pane teammates in, as a target that
/// matches only that exact name.
pub(super) const SESSION_TARGET: &str = "=claude-swarm";
/// The same session, where tmux wants a window or pane.
pub(super) const WINDOW_TARGET: &str = "=claude-swarm:";

/// The size each pane is given when nobody else is attached: room for Claude
/// Code's prompts and diffs without wrapping, in text that stays legible
/// scaled down to a card.
const PANE_COLS: u16 = 100;
const PANE_ROWS: u16 = 30;
/// tmux refuses a larger window.
const MAX_WINDOW_SIDE: u16 = 10_000;

/// Input bytes per `send-keys`, so one paste is a run of short lines.
const KEYS_PER_LINE: usize = 512;

/// A pane's number, the `1` in tmux's `%1`. Only a number, so an id from a
/// client can't carry anything else into a tmux command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PaneId(pub u32);

impl PaneId {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('%')?;
        parse_number(digits).map(Self)
    }
}

impl fmt::Display for PaneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%{}", self.0)
    }
}

/// `u32::from_str` also takes a leading `+`.
pub(super) fn parse_number(text: &str) -> Option<u32> {
    text.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| text.parse().ok())
        .flatten()
}

/// Every command Yarvis can send. A control client may run any tmux command,
/// shell commands included, so nothing else is ever written to one: each line
/// is built here from numbers and hex.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Command {
    /// Asks for a window size. It applies only while no other client is
    /// attached, since Yarvis attaches with `ignore-size`.
    Resize(Size),
    ListPanes,
    /// A pane's state, contents and half-received escape sequence. One line,
    /// so tmux runs all three before it reads more from the pane.
    Snapshot(PaneId),
    Keys(PaneId, Vec<u8>),
}

pub(super) const PANE_FORMAT: &str = "#{pane_id} #{pane_tty} #{pane_dead} #{pane_width} #{pane_height} #{window_id} #{window_layout} #{pane_title}";

/// Comma-separated, since a name this tmux doesn't know leaves its place empty.
const STATE_FORMAT: &str = "#{pane_width},#{pane_height},#{cursor_x},#{cursor_y},#{cursor_flag},#{alternate_on},#{scroll_region_upper},#{scroll_region_lower},#{origin_flag},#{wrap_flag},#{insert_flag},#{keypad_cursor_flag},#{keypad_flag},#{mouse_standard_flag},#{mouse_button_flag},#{mouse_all_flag},#{mouse_sgr_flag},#{bracket_paste_flag}";

impl Command {
    /// The commands for some input, split so no line gets long.
    pub(super) fn keys(pane: PaneId, input: &[u8]) -> impl Iterator<Item = Self> {
        input
            .chunks(KEYS_PER_LINE)
            .map(move |chunk| Self::Keys(pane, chunk.to_vec()))
    }

    pub(super) fn line(&self) -> String {
        match self {
            Self::Resize(size) => format!("refresh-client -C {}x{}\n", size.cols, size.rows),
            Self::ListPanes => format!("list-panes -s -t {WINDOW_TARGET} -F '{PANE_FORMAT}'\n"),
            Self::Snapshot(pane) => format!(
                "display-message -p -t {pane} '{STATE_FORMAT}' ; \
                 capture-pane -p -e -S - -t {pane} ; \
                 capture-pane -p -P -C -t {pane}\n"
            ),
            Self::Keys(pane, bytes) => {
                let mut line = format!("send-keys -t {pane} -H");
                for byte in bytes {
                    line.push_str(&format!(" {byte:02x}"));
                }
                line.push('\n');
                line
            }
        }
    }

    /// How many reply blocks tmux sends when nothing fails: one per command on
    /// the line.
    pub(super) fn replies(&self) -> usize {
        match self {
            Self::Snapshot(_) => 3,
            _ => 1,
        }
    }
}

/// One line from tmux, outside a reply block.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Line<'a> {
    /// A reply starts. `guard` is what its `%end` or `%error` line repeats.
    Begin {
        guard: &'a [u8],
        /// False for a command this client didn't send, such as the attach.
        ours: bool,
    },
    Output {
        pane: PaneId,
        data: Vec<u8>,
    },
    Layout {
        window: &'a str,
        layout: Vec<Cell>,
        /// Differs from `layout` while one pane is zoomed.
        visible: Vec<Cell>,
    },
    /// A window opened or closed.
    WindowsChanged,
    Other,
}

impl<'a> Line<'a> {
    pub(super) fn parse(line: &'a [u8]) -> Self {
        let (kind, rest) = split_space(line);
        match kind {
            b"%begin" => Line::Begin {
                guard: rest,
                ours: rest.rsplit(|b| *b == b' ').next() == Some(b"1"),
            },
            b"%output" => {
                let (pane, data) = split_space(rest);
                match std::str::from_utf8(pane).ok().and_then(PaneId::parse) {
                    Some(pane) => Line::Output {
                        pane,
                        data: unescape(data),
                    },
                    None => Line::Other,
                }
            }
            b"%layout-change" => {
                let text = std::str::from_utf8(rest).unwrap_or_default();
                let mut words = text.split(' ');
                let (Some(window), Some(layout)) = (words.next(), words.next()) else {
                    return Line::Other;
                };
                Line::Layout {
                    window,
                    layout: parse_layout(layout),
                    visible: parse_layout(words.next().unwrap_or(layout)),
                }
            }
            b"%window-add" | b"%window-close" | b"%unlinked-window-close" => Line::WindowsChanged,
            _ => Line::Other,
        }
    }
}

/// How a reply block ends, if `line` ends the block `guard` started. Pane text
/// can look like an end line, so the whole guard has to match.
pub(super) fn block_end(line: &[u8], guard: &[u8]) -> Option<Result<(), ()>> {
    let (kind, rest) = split_space(line);
    match kind {
        b"%end" if rest == guard => Some(Ok(())),
        b"%error" if rest == guard => Some(Err(())),
        _ => None,
    }
}

fn split_space(line: &[u8]) -> (&[u8], &[u8]) {
    match line.iter().position(|b| *b == b' ') {
        Some(at) => (&line[..at], &line[at + 1..]),
        None => (line, &[]),
    }
}

/// Undoes tmux's `\ooo` octal escapes.
pub(super) fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut rest = data;
    while let Some((&first, tail)) = rest.split_first() {
        if let (
            b'\\',
            [
                a @ b'0'..=b'3',
                b @ b'0'..=b'7',
                c @ b'0'..=b'7',
                after @ ..,
            ],
        ) = (first, tail)
        {
            out.push((a - b'0') << 6 | (b - b'0') << 3 | (c - b'0'));
            rest = after;
        } else {
            out.push(first);
            rest = tail;
        }
    }
    out
}

/// A pane's place in its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub pane: PaneId,
    pub size: Size,
    x: u16,
    y: u16,
}

/// The panes in a tmux layout such as
/// `5209,240x60,0,0{120x60,0,0,0,119x60,121,0,1}`. A cell is `WxH,X,Y`, then
/// `,<pane>` for a pane or a bracket for a split.
pub(super) fn parse_layout(layout: &str) -> Vec<Cell> {
    // Past the checksum.
    let body = layout.split_once(',').map_or("", |(_, body)| body);
    let fields: Vec<&str> = body.split([',', '{', '}', '[', ']']).collect();
    let mut cells = Vec::new();
    for window in fields.windows(4) {
        let [size, x, y, pane] = window else { continue };
        let Some((cols, rows)) = size.split_once('x') else {
            continue;
        };
        // A split's fourth field is its first child's `WxH`, or empty.
        if let (Ok(cols), Ok(rows), Ok(x), Ok(y), Some(pane)) = (
            cols.parse(),
            rows.parse(),
            x.parse(),
            y.parse(),
            parse_number(pane).filter(|_| !pane.is_empty()),
        ) {
            cells.push(Cell {
                pane: PaneId(pane),
                size: Size { cols, rows },
                x,
                y,
            });
        }
    }
    cells
}

/// The window size that gives every pane about [`PANE_COLS`] by [`PANE_ROWS`]
/// in the layout Claude Code chose. It depends on how the panes are arranged,
/// not on their size now, so asking again after a resize changes nothing.
pub(super) fn wanted_size<'a>(windows: impl Iterator<Item = &'a [Cell]>) -> Option<Size> {
    let mut across = 0;
    let mut down = 0;
    for cells in windows {
        for cell in cells {
            let beside = cells
                .iter()
                .filter(|c| c.y <= cell.y && cell.y < c.y.saturating_add(c.size.rows));
            let stacked = cells
                .iter()
                .filter(|c| c.x <= cell.x && cell.x < c.x.saturating_add(c.size.cols));
            across = across.max(beside.count());
            down = down.max(stacked.count());
        }
    }
    // One more column or row per border between panes.
    let side = |count: usize, each: u16| {
        let total = count * (usize::from(each) + 1) - 1;
        u16::try_from(total)
            .unwrap_or(MAX_WINDOW_SIDE)
            .min(MAX_WINDOW_SIDE)
    };
    (across > 0).then(|| Size {
        cols: side(across, PANE_COLS),
        rows: side(down, PANE_ROWS),
    })
}

/// One row of `list-panes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneInfo {
    pub id: PaneId,
    /// The pane's terminal device, such as `/dev/ttys012`.
    pub tty: String,
    pub size: Size,
    pub title: String,
    pub(super) dead: bool,
    pub(super) window: String,
    pub(super) layout: Vec<Cell>,
}

impl PaneInfo {
    pub(super) fn parse(row: &str) -> Option<Self> {
        let mut words = row.splitn(8, ' ');
        Some(Self {
            id: PaneId::parse(words.next()?)?,
            tty: words.next()?.to_string(),
            dead: words.next()? == "1",
            size: Size {
                cols: words.next()?.parse().ok()?,
                rows: words.next()?.parse().ok()?,
            },
            window: words.next()?.to_string(),
            layout: parse_layout(words.next()?),
            title: words.next().unwrap_or_default().to_string(),
        })
    }
}

/// What a new viewer's terminal is sent first, so it ends up as the pane is.
/// `state`, `rows` and `unfinished` are the three replies to
/// [`Command::Snapshot`]. `None` when the state isn't readable.
pub(super) fn first_paint(
    state: &str,
    rows: &[Vec<u8>],
    unfinished: &[u8],
) -> Option<(Size, Vec<u8>)> {
    let fields: Vec<&str> = state.split(',').collect();
    let number = |at: usize| fields.get(at).and_then(|f| f.parse::<u16>().ok());
    let on = |at: usize| fields.get(at) == Some(&"1");
    let size = Size {
        cols: number(0)?,
        rows: number(1)?,
    };

    let mut out = Vec::new();
    // History first, so it scrolls off the top as it did in the pane. A
    // full-screen program's rows go on the alternate screen, apart from it.
    let (history, screen) = rows.split_at(rows.len().saturating_sub(usize::from(size.rows)));
    let alternate = on(5);
    if alternate {
        out.extend(history.join(&b"\r\n"[..]));
        out.extend(b"\x1b[?1049h\x1b[H");
        out.extend(screen.join(&b"\r\n"[..]));
    } else {
        out.extend(rows.join(&b"\r\n"[..]));
    }
    out.extend(b"\x1b[0m");

    let (top, bottom) = (number(6), number(7));
    if let (Some(top), Some(bottom)) = (top, bottom)
        && (top, bottom) != (0, size.rows.saturating_sub(1))
    {
        out.extend(format!("\x1b[{};{}r", u32::from(top) + 1, u32::from(bottom) + 1).bytes());
    }
    let mut mode = |is_on: bool, sequence: &[u8]| {
        if is_on {
            out.extend(sequence);
        }
    };
    let origin = on(8);
    mode(fields.get(9) == Some(&"0"), b"\x1b[?7l");
    mode(on(10), b"\x1b[4h");
    mode(on(11), b"\x1b[?1h");
    mode(on(12), b"\x1b=");
    mode(on(13), b"\x1b[?1000h");
    mode(on(14), b"\x1b[?1002h");
    mode(on(15), b"\x1b[?1003h");
    mode(on(16), b"\x1b[?1006h");
    // An older tmux can't say. Claude Code always turns this on, and a paste
    // sent without it would submit at its first line break.
    mode(fields.get(17) != Some(&"0"), b"\x1b[?2004h");
    mode(fields.get(4) == Some(&"0"), b"\x1b[?25l");
    // Origin mode moves the cursor and makes positions relative to the
    // scroll region, so it comes before the cursor.
    mode(origin, b"\x1b[?6h");
    let above = if origin { top.unwrap_or(0) } else { 0 };
    let row = u32::from(number(3)?.saturating_sub(above)) + 1;
    let col = u32::from(number(2)?) + 1;
    out.extend(format!("\x1b[{row};{col}H").bytes());
    out.extend(unfinished);
    Some((size, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREE: &str = "5209,240x60,0,0{120x60,0,0[120x30,0,0,0,120x29,0,31,2],119x60,121,0,1}";

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    #[test]
    fn a_pane_id_is_only_ever_a_number() {
        assert_eq!(PaneId::parse("%12"), Some(PaneId(12)));
        for bad in ["12", "%", "%-1", "%+1", "%1;kill-server", "%1 2", "% 1"] {
            assert_eq!(PaneId::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn input_can_only_add_hex_to_a_command_line() {
        let input = "x'; kill-server\n\u{e9}".as_bytes();
        let lines: Vec<String> = Command::keys(PaneId(3), input).map(|c| c.line()).collect();
        assert_eq!(
            lines,
            ["send-keys -t %3 -H 78 27 3b 20 6b 69 6c 6c 2d 73 65 72 76 65 72 0a c3 a9\n"]
        );
        let long: Vec<Command> = Command::keys(PaneId(3), &[b'a'; 1025]).collect();
        assert_eq!(long.len(), 3);
        // One line each, whatever the bytes.
        for command in long {
            assert_eq!(command.line().matches('\n').count(), 1);
        }
    }

    #[test]
    fn reads_notifications() {
        assert_eq!(
            Line::parse(b"%begin 1798423483 296 1"),
            Line::Begin {
                guard: b"1798423483 296 1",
                ours: true
            }
        );
        assert!(matches!(
            Line::parse(b"%begin 1798423483 291 0"),
            Line::Begin { ours: false, .. }
        ));
        assert_eq!(
            Line::parse(b"%output %2 a\\033[1m\\134 b\\015\\012"),
            Line::Output {
                pane: PaneId(2),
                data: b"a\x1b[1m\\ b\r\n".to_vec()
            }
        );
        assert_eq!(Line::parse(b"%window-close @1"), Line::WindowsChanged);
        assert_eq!(Line::parse(b"%session-changed $0 demo"), Line::Other);
        assert_eq!(Line::parse(b""), Line::Other);
    }

    #[test]
    fn only_the_blocks_own_guard_ends_it() {
        let guard = b"1798423488 329 1";
        assert_eq!(block_end(b"%end 1798423488 329 1", guard), Some(Ok(())));
        assert_eq!(block_end(b"%error 1798423488 329 1", guard), Some(Err(())));
        assert_eq!(block_end(b"%end 1798423488 330 1", guard), None);
        assert_eq!(block_end(b"%end", guard), None);
    }

    #[test]
    fn unescape_leaves_a_stray_backslash() {
        assert_eq!(unescape(b"\\377\\9\\01"), b"\xff\\9\\01");
    }

    #[test]
    fn finds_the_panes_in_a_nested_layout() {
        let cells: Vec<(u32, u16, u16)> = parse_layout(THREE)
            .iter()
            .map(|c| (c.pane.0, c.size.cols, c.size.rows))
            .collect();
        assert_eq!(cells, [(0, 120, 30), (2, 120, 29), (1, 119, 60)]);
        let one = parse_layout("b25f,80x24,0,0,7");
        assert_eq!((one.len(), one[0].pane), (1, PaneId(7)));
        assert!(parse_layout("nonsense").is_empty());
    }

    #[test]
    fn asks_for_room_for_every_pane_and_then_asks_for_the_same_again() {
        let size = |layout: &str| wanted_size([&parse_layout(layout)[..]].into_iter());
        let two_by_two = Some(Size {
            cols: 201,
            rows: 61,
        });
        assert_eq!(size(THREE), two_by_two);
        // The same arrangement at the size that was asked for.
        assert_eq!(
            size("aaaa,201x61,0,0{100x61,0,0[100x30,0,0,0,100x30,0,31,2],100x61,101,0,1}"),
            two_by_two
        );
        assert_eq!(
            size("b25f,80x24,0,0,7"),
            Some(Size {
                cols: 100,
                rows: 30
            })
        );
        assert_eq!(size("nonsense"), None);
    }

    #[test]
    fn reads_a_pane_row_with_spaces_in_its_title() {
        let row = format!("%2 /dev/ttys012 0 120 29 @0 {THREE} my title");
        let pane = PaneInfo::parse(&row).unwrap();
        assert_eq!((pane.id, pane.tty.as_str()), (PaneId(2), "/dev/ttys012"));
        assert_eq!((pane.title.as_str(), pane.layout.len()), ("my title", 3));
        assert_eq!(PaneInfo::parse("%2 /dev/ttys012"), None);
    }

    fn rows(lines: &[&str]) -> Vec<Vec<u8>> {
        lines.iter().map(|l| l.as_bytes().to_vec()).collect()
    }

    #[test]
    fn paints_history_then_the_screen_then_the_cursor() {
        let (size, paint) = first_paint(
            "80,2,3,1,1,0,0,1,0,1,0,0,0,0,0,0,0,1",
            &rows(&["old", "one", "two"]),
            b"\x1b[3",
        )
        .unwrap();
        assert_eq!(size, Size { cols: 80, rows: 2 });
        assert_eq!(
            text(&paint),
            "old\r\none\r\ntwo\x1b[0m\x1b[?2004h\x1b[2;4H\x1b[3"
        );
    }

    #[test]
    fn paints_a_full_screen_programs_rows_on_the_alternate_screen() {
        let (_, paint) = first_paint(
            "80,2,0,0,0,1,0,0,0,1,0,1,0,0,0,1,1,0",
            &rows(&["shell", "a", "b"]),
            b"",
        )
        .unwrap();
        assert_eq!(
            text(&paint),
            "shell\x1b[?1049h\x1b[Ha\r\nb\x1b[0m\x1b[1;1r\x1b[?1h\x1b[?1003h\x1b[?1006h\x1b[?25l\x1b[1;1H"
        );
    }

    #[test]
    fn paints_with_fields_this_tmux_does_not_know_left_out() {
        let (_, paint) = first_paint("80,1,0,0,,,,,,,,,,,,,,", &rows(&["x"]), b"").unwrap();
        assert_eq!(text(&paint), "x\x1b[0m\x1b[?2004h\x1b[1;1H");
        assert!(first_paint("", &rows(&["x"]), b"").is_none());
    }
}
