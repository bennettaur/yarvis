//! tmux's control mode as text: the few commands Yarvis sends and the lines
//! tmux answers with. See "CONTROL MODE" in `man tmux`.

use std::fmt;

use crate::pty::session::Size;

/// The session Claude Code keeps its split-pane teammates in.
const SESSION: &str = "claude-swarm";
/// The session as a target that matches only that exact name.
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

/// Input bytes per `send-keys`. Any small number does. It keeps a large paste
/// from being one command line, which takes three characters per byte.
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
    /// Stops a pane's output to this client and drops what tmux had queued of
    /// it. The program and other clients aren't affected.
    Pause(PaneId),
    /// A paused pane's state, contents and half-received escape sequence, then
    /// its output again from there. One line, so tmux runs it all before it
    /// reads more from the pane.
    Snapshot(PaneId),
    /// Typed only while nobody has the pane scrolled back in tmux. There, keys
    /// would run the user's copy-mode bindings.
    Keys(PaneId, Vec<u8>),
}

pub(super) const PANE_FORMAT: &str = "#{pane_id} #{pane_tty} #{pane_dead} #{pane_in_mode} #{pane_width} #{pane_height} #{window_id} #{window_layout} #{pane_title}";

/// What a snapshot asks tmux about a pane. One this tmux doesn't know comes
/// back empty.
const STATE_FIELDS: [&str; 21] = [
    "pane_dead",
    "history_size",
    "pane_width",
    "pane_height",
    "cursor_x",
    "cursor_y",
    "cursor_flag",
    "alternate_on",
    "scroll_region_upper",
    "scroll_region_lower",
    "origin_flag",
    "wrap_flag",
    "insert_flag",
    "keypad_cursor_flag",
    "keypad_flag",
    "mouse_standard_flag",
    "mouse_button_flag",
    "mouse_all_flag",
    "mouse_sgr_flag",
    "bracket_paste_flag",
    // Last, since a name can hold a comma.
    "session_name",
];

/// tmux's answer about [`STATE_FIELDS`].
pub(super) struct State<'a>(Vec<&'a str>);

impl<'a> State<'a> {
    pub(super) fn parse(reply: &'a str) -> Self {
        Self(reply.splitn(STATE_FIELDS.len(), ',').collect())
    }

    fn field(&self, name: &str) -> &'a str {
        let at = STATE_FIELDS.iter().position(|field| *field == name);
        at.and_then(|at| self.0.get(at)).copied().unwrap_or("")
    }

    fn number(&self, name: &str) -> Option<u16> {
        self.field(name).parse().ok()
    }

    fn on(&self, name: &str) -> bool {
        self.field(name) == "1"
    }

    fn off(&self, name: &str) -> bool {
        self.field(name) == "0"
    }

    /// How many rows the pane's contents take, history included.
    pub(super) fn rows(&self) -> usize {
        let history = self.field("history_size").parse().unwrap_or(0);
        usize::from(self.number("pane_height").unwrap_or(0)).saturating_add(history)
    }
}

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
            Self::Pause(pane) => format!("refresh-client -A '{pane}:pause'\n"),
            Self::Snapshot(pane) => {
                let state = STATE_FIELDS.map(|field| format!("#{{{field}}}")).join(",");
                format!(
                    "display-message -p -t {pane} '{state}' ; \
                     capture-pane -p -e -N -S - -t {pane} ; \
                     capture-pane -p -P -C -t {pane} ; \
                     refresh-client -A '{pane}:continue'\n"
                )
            }
            Self::Keys(pane, bytes) => {
                let hex: String = bytes.iter().map(|byte| format!(" {byte:02x}")).collect();
                // With `-F` the condition is a format and no shell runs. Both
                // branches send one reply.
                format!(
                    "if-shell -F -t {pane} '#{{pane_in_mode}}' \
                     'display-message -p scrolled' 'send-keys -t {pane} -H{hex}'\n"
                )
            }
        }
    }

    /// How many reply blocks tmux sends when nothing fails: one per command it
    /// runs. `if-shell` sends its own, then its branch's.
    pub(super) fn replies(&self) -> usize {
        match self {
            Self::Snapshot(_) => 4,
            Self::Keys(..) => 2,
            Self::Resize(_) | Self::ListPanes | Self::Pause(_) => 1,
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
        layout: Layout,
        /// Differs from `layout` while one pane is zoomed.
        visible: Layout,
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

/// How a window is split into panes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Layout {
    pub panes: Vec<(PaneId, Size)>,
    /// The most panes side by side, and the most stacked.
    across: usize,
    down: usize,
}

/// One level of a layout: panes side by side in `{}`, or stacked in `[]`.
#[derive(Default)]
struct Split {
    stacked: bool,
    across: usize,
    down: usize,
}

impl Split {
    fn add(&mut self, across: usize, down: usize) {
        if self.stacked {
            self.across = self.across.max(across);
            self.down += down;
        } else {
            self.across += across;
            self.down = self.down.max(down);
        }
    }
}

/// Reads a tmux layout such as `5209,240x60,0,0{120x60,0,0,0,119x60,121,0,1}`.
/// A cell is `WxH,X,Y`, then `,<pane>` for a pane or a bracket for a split.
pub(super) fn parse_layout(layout: &str) -> Layout {
    // Past the checksum.
    let mut rest = layout.split_once(',').map_or("", |(_, body)| body);
    let mut panes = Vec::new();
    let mut cell: Vec<&str> = Vec::new();
    let mut parents: Vec<Split> = Vec::new();
    let mut split = Split::default();
    while !rest.is_empty() {
        let at = rest.find([',', '{', '}', '[', ']']).unwrap_or(rest.len());
        let (field, tail) = rest.split_at(at);
        rest = tail.get(1..).unwrap_or("");
        if !field.is_empty() {
            cell.push(field);
        }
        if let [size, _, _, pane] = cell[..] {
            if let Some(found) = parse_pane(size, pane) {
                panes.push(found);
                split.add(1, 1);
            }
            cell.clear();
        }
        match tail.bytes().next() {
            Some(open @ (b'{' | b'[')) => {
                cell.clear();
                let child = Split {
                    stacked: open == b'[',
                    ..Split::default()
                };
                parents.push(std::mem::replace(&mut split, child));
            }
            Some(b'}' | b']') => {
                if let Some(mut parent) = parents.pop() {
                    parent.add(split.across, split.down);
                    split = parent;
                }
            }
            _ => {}
        }
    }
    Layout {
        panes,
        across: split.across,
        down: split.down,
    }
}

fn parse_pane(size: &str, pane: &str) -> Option<(PaneId, Size)> {
    let (cols, rows) = size.split_once('x')?;
    let size = Size {
        cols: cols.parse().ok().filter(|cols| *cols > 0)?,
        rows: rows.parse().ok().filter(|rows| *rows > 0)?,
    };
    Some((PaneId(parse_number(pane)?), size))
}

/// The window size that gives every pane about [`PANE_COLS`] by [`PANE_ROWS`]
/// in the layout Claude Code chose. It depends on how the panes are arranged,
/// not on their size now, so asking again after a resize changes nothing.
pub(super) fn wanted_size<'a>(windows: impl Iterator<Item = &'a Layout>) -> Option<Size> {
    let (across, down) = windows.fold((0, 0), |(across, down), window| {
        (across.max(window.across), down.max(window.down))
    });
    // One more column or row per border between panes.
    let side = |count: usize, each: u16| {
        let total = (count * (usize::from(each) + 1)).saturating_sub(1);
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
    /// Someone has it scrolled back, or in another tmux mode, so nothing can be
    /// typed into it.
    pub in_mode: bool,
    pub(super) dead: bool,
    pub(super) window: String,
    pub(super) layout: Layout,
}

impl PaneInfo {
    pub(super) fn parse(row: &str) -> Option<Self> {
        let mut words = row.splitn(9, ' ');
        Some(Self {
            id: PaneId::parse(words.next()?)?,
            tty: words.next()?.to_string(),
            dead: words.next()? == "1",
            in_mode: words.next()? != "0",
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
/// `state`, `rows` and `unfinished` are the first three replies to
/// [`Command::Snapshot`]. `None` when the pane isn't one of the team's, or has
/// closed.
pub(super) fn first_paint(
    state: &State<'_>,
    rows: &[Vec<u8>],
    unfinished: &[u8],
) -> Option<(Size, Vec<u8>)> {
    if state.field("session_name") != SESSION || state.on("pane_dead") {
        return None;
    }
    let size = Size {
        cols: state.number("pane_width")?,
        rows: state.number("pane_height")?,
    };

    let mut out = Vec::new();
    // History first, so it scrolls off the top as it did in the pane. A
    // full-screen program's rows go on the alternate screen, apart from it.
    let (history, screen) = rows.split_at(rows.len().saturating_sub(usize::from(size.rows)));
    if state.on("alternate_on") {
        out.extend(history.join(&b"\r\n"[..]));
        out.extend(b"\x1b[?1049h\x1b[H");
        out.extend(screen.join(&b"\r\n"[..]));
    } else {
        out.extend(rows.join(&b"\r\n"[..]));
    }
    out.extend(b"\x1b[0m");

    let top = state.number("scroll_region_upper");
    let bottom = state.number("scroll_region_lower");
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
    let origin = state.on("origin_flag");
    mode(state.off("wrap_flag"), b"\x1b[?7l");
    mode(state.on("insert_flag"), b"\x1b[4h");
    mode(state.on("keypad_cursor_flag"), b"\x1b[?1h");
    mode(state.on("keypad_flag"), b"\x1b=");
    mode(state.on("mouse_standard_flag"), b"\x1b[?1000h");
    mode(state.on("mouse_button_flag"), b"\x1b[?1002h");
    mode(state.on("mouse_all_flag"), b"\x1b[?1003h");
    mode(state.on("mouse_sgr_flag"), b"\x1b[?1006h");
    // An older tmux can't say. Claude Code always turns this on, and a paste
    // sent without it would submit at its first line break.
    mode(!state.off("bracket_paste_flag"), b"\x1b[?2004h");
    mode(state.off("cursor_flag"), b"\x1b[?25l");
    // Origin mode moves the cursor and makes positions relative to the
    // scroll region, so it comes before the cursor.
    mode(origin, b"\x1b[?6h");
    let above = if origin { top.unwrap_or(0) } else { 0 };
    let row = u32::from(state.number("cursor_y")?.saturating_sub(above)) + 1;
    let col = u32::from(state.number("cursor_x")?) + 1;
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
            [
                "if-shell -F -t %3 '#{pane_in_mode}' 'display-message -p scrolled' \
              'send-keys -t %3 -H 78 27 3b 20 6b 69 6c 6c 2d 73 65 72 76 65 72 0a c3 a9'\n"
            ]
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
        let panes = |layout: &str| -> Vec<(u32, u16, u16)> {
            let panes = parse_layout(layout).panes;
            panes
                .iter()
                .map(|(pane, size)| (pane.0, size.cols, size.rows))
                .collect()
        };
        assert_eq!(panes(THREE), [(0, 120, 30), (2, 120, 29), (1, 119, 60)]);
        assert_eq!(panes("b25f,80x24,0,0,7"), [(7, 80, 24)]);
        for bad in ["nonsense", "x,0x5,0,0,1", "x,}}]{[,", "x,9x9,0,0,\u{e9}"] {
            assert_eq!(parse_layout(bad), Layout::default(), "{bad}");
        }
    }

    #[test]
    fn asks_for_room_for_every_pane_and_then_asks_for_the_same_again() {
        let size = |layout: &str| wanted_size([parse_layout(layout)].iter());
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
        let row = format!("%2 /dev/ttys012 0 1 120 29 @0 {THREE} my title");
        let pane = PaneInfo::parse(&row).unwrap();
        assert_eq!((pane.id, pane.tty.as_str()), (PaneId(2), "/dev/ttys012"));
        assert_eq!(pane.title, "my title");
        assert_eq!(pane.layout.panes.len(), 3);
        assert!(pane.in_mode && !pane.dead);
        assert_eq!(PaneInfo::parse("%2 /dev/ttys012"), None);
    }

    fn rows(lines: &[&str]) -> Vec<Vec<u8>> {
        lines.iter().map(|l| l.as_bytes().to_vec()).collect()
    }

    #[test]
    fn paints_history_then_the_screen_then_the_cursor() {
        let (size, paint) = first_paint(
            &State::parse("0,1,80,2,3,1,1,0,0,1,0,1,0,0,0,0,0,0,0,1,claude-swarm"),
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
            &State::parse("0,1,80,2,0,0,0,1,0,0,0,1,0,1,0,0,0,1,1,0,claude-swarm"),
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
    fn turns_modes_on_and_counts_the_cursor_from_an_origin_mode_region() {
        let (_, paint) = first_paint(
            &State::parse("0,0,80,9,4,5,1,0,2,7,1,0,1,0,1,1,1,0,0,1,claude-swarm"),
            &rows(&["x"]),
            b"",
        )
        .unwrap();
        assert_eq!(
            text(&paint),
            "x\x1b[0m\x1b[3;8r\x1b[?7l\x1b[4h\x1b=\x1b[?1000h\x1b[?1002h\x1b[?2004h\x1b[?6h\x1b[4;5H"
        );
    }

    #[test]
    fn paints_with_fields_this_tmux_does_not_know_left_out() {
        let paint = |state: &str| first_paint(&State::parse(state), &rows(&["x"]), b"");
        let (_, painted) = paint("0,0,80,1,0,0,,,,,,,,,,,,,,,claude-swarm").unwrap();
        assert_eq!(text(&painted), "x\x1b[0m\x1b[?2004h\x1b[1;1H");
        assert!(paint("").is_none());
        // A dead pane, and one in another session on the same server.
        assert!(paint("1,0,80,1,0,0,,,,,,,,,,,,,,,claude-swarm").is_none());
        assert!(paint("0,0,80,1,0,0,,,,,,,,,,,,,,,claude-swarm,b").is_none());
    }
}
