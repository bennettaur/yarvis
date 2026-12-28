//! One control-mode client of a lead's tmux server, shared by everyone viewing
//! its teammates.
//!
//! A pane's first paint and its live output have to join with no gap and
//! nothing twice. When several panes are busy, tmux can send a pane's output
//! ahead of a reply it sent for first, so their order says nothing. Instead
//! the pane is paused, which drops what tmux had queued, and one command line
//! takes the snapshot and resumes it. All output after the pause's reply then
//! follows the snapshot, even what arrives before the snapshot does.

use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command as Process};
use tokio::sync::{mpsc, oneshot};

use super::protocol::{
    Command, Layout, Line, PaneId, PaneInfo, State, block_end, first_paint, unescape, wanted_size,
};
use super::{OpenError, list_panes};
use crate::pty::session::{Attach, Limits, Size, Stream, lock};

type Opened = Result<Arc<Pane>, OpenError>;

/// Requests waiting for the client task. Bounded so someone pasting faster
/// than tmux reads waits on their own paste.
const REQUEST_QUEUE: usize = 256;

/// How long tmux gets to leave by itself once its input closes.
const EXIT_WAIT: Duration = Duration::from_secs(2);

/// A teammate's terminal, as its viewers follow it.
pub struct Pane {
    id: PaneId,
    /// Where this stream starts. After any earlier one from this connection,
    /// and counted from the clock, so an earlier stream's offset doesn't pass
    /// for one of its own. Across connections that holds unless the earlier
    /// pane averaged over 1 MB/s, first paint included.
    first_offset: u64,
    stream: Mutex<Stream>,
    limits: Limits,
}

impl Pane {
    fn new(id: PaneId, size: Size, paint: &[u8], limits: Limits, min_offset: u64) -> Arc<Self> {
        let clock = u64::try_from(crate::store::now_ms()).unwrap_or(0) * 1000;
        let first_offset = clock.max(min_offset);
        let mut stream = Stream::new(size, first_offset);
        stream.publish(paint, limits.scrollback_cap);
        Arc::new(Self {
            id,
            first_offset,
            stream: Mutex::new(stream),
            limits,
        })
    }

    pub fn subscribe(&self, client: u64, from: Option<u64>) -> Attach {
        let from = from.filter(|offset| *offset >= self.first_offset);
        lock(&self.stream).subscribe(client, from, self.limits.client_queue)
    }

    pub fn unsubscribe(&self, client: u64) {
        lock(&self.stream).unsubscribe(client);
    }

    /// `None` while it runs, and after the connection to tmux was lost.
    pub fn exit_code(&self) -> Option<u32> {
        lock(&self.stream).exit()
    }

    fn end(&self, exit: Option<u32>) {
        lock(&self.stream).end(exit);
    }
}

pub(super) enum Request {
    Open(PaneId, oneshot::Sender<Opened>),
    Input(PaneId, Vec<u8>),
}

/// Dropping the last one ends the tmux client.
pub(super) struct TmuxClient {
    requests: mpsc::Sender<Request>,
}

impl TmuxClient {
    /// Runs `attach`, which attaches to a team's server in control mode.
    /// `list` lists the same server's panes, to tell afterwards whether they
    /// closed or only the connection did.
    pub(super) fn start(
        mut attach: Process,
        list: Process,
        limits: Limits,
    ) -> std::io::Result<Arc<Self>> {
        let child = attach
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let (requests, rx) = mpsc::channel(REQUEST_QUEUE);
        tokio::spawn(run(child, list, Actor::new(limits), rx));
        Ok(Arc::new(Self { requests }))
    }

    pub(super) fn is_closed(&self) -> bool {
        self.requests.is_closed()
    }

    pub(super) async fn open(&self, pane: PaneId) -> Opened {
        let (tx, rx) = oneshot::channel();
        self.requests
            .send(Request::Open(pane, tx))
            .await
            .map_err(|_| OpenError::lost())?;
        rx.await.map_err(|_| OpenError::lost())?
    }

    /// Types into a pane. The caller is a viewer's socket.
    pub(super) async fn input(&self, pane: &Pane, data: Vec<u8>) {
        let _ = self.requests.send(Request::Input(pane.id, data)).await;
    }
}

async fn run(
    mut child: Child,
    list: Process,
    mut actor: Actor,
    mut requests: mpsc::Receiver<Request>,
) {
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return;
    };
    let mut stdout = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        tokio::select! {
            // Cancelling this keeps what it has read so far in `line`.
            read = stdout.read_until(b'\n', &mut line) => {
                if !matches!(read, Ok(n) if n > 0) {
                    break;
                }
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                actor.on_line(&line);
                line.clear();
                if actor.refused {
                    break;
                }
            }
            written = stdin.write(&actor.outbox), if !actor.outbox.is_empty() => {
                match written {
                    Ok(n) if n > 0 => drop(actor.outbox.drain(..n)),
                    _ => break,
                }
            }
            // Taken only once the last one is written, which is what makes a
            // fast paste wait.
            request = requests.recv(), if actor.outbox.is_empty() => match request {
                Some(request) => actor.on_request(request),
                None => break,
            },
        }
    }
    requests.close();
    // tmux can end before an open it was started for is read, and that viewer
    // needs to know whether the pane closed too.
    while let Some(request) = requests.recv().await {
        actor.on_request(request);
    }
    // tmux leaves once its input closes and its output is read. Unread output
    // could make the server stop reading its panes.
    drop(stdin);
    let _ = tokio::time::timeout(EXIT_WAIT, async {
        let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
        child.wait().await
    })
    .await;
    // Kills it if it is still there.
    drop(child);
    if !actor.panes.is_empty() {
        // The last teammate to finish takes the session with it, and tmux ends
        // this client before it can list the panes.
        if let Ok(running) = list_panes(list).await {
            actor.end_all_but(&running);
        }
    }
}

enum Slot {
    Opening(Opening),
    Open(Arc<Pane>),
}

/// A pane whose first paint isn't in yet.
#[derive(Default)]
struct Opening {
    waiting: Vec<oneshot::Sender<Opened>>,
    /// tmux has paused it, so any output from here on follows the snapshot.
    paused: bool,
    after_snapshot: Vec<u8>,
    /// Past every offset of the stream this one replaces.
    min_offset: u64,
}

/// The reply being read.
struct Block {
    guard: Vec<u8>,
    /// False for a command this client didn't send, such as the attach.
    ours: bool,
    /// How many rows have to come before the end line counts, since pane text
    /// may guess what that line says. 0 when the reply holds no pane text.
    rows_due: usize,
    rows: Vec<Vec<u8>>,
}

struct Pending {
    command: Command,
    /// The rows of each reply block so far.
    blocks: Vec<Vec<Vec<u8>>>,
}

/// What the client knows and does, apart from the process it talks to.
struct Actor {
    limits: Limits,
    /// Bytes still to be written to tmux.
    outbox: Vec<u8>,
    /// Commands written and not yet answered. tmux answers in order.
    pending: VecDeque<Pending>,
    block: Option<Block>,
    panes: HashMap<PaneId, Slot>,
    /// By window id.
    layouts: HashMap<String, Layout>,
    asked_size: Option<Size>,
    /// The windows are known and the size was asked for, so a snapshot taken
    /// now is already at that size.
    ready: bool,
    /// tmux wouldn't give the first list, so nothing can open here.
    refused: bool,
}

/// However the client ends, a panic included, no viewer is left waiting. They
/// get no exit code, so clients connect again: the panes may still run after
/// another client detached this one.
impl Drop for Actor {
    fn drop(&mut self) {
        for (_, slot) in self.panes.drain() {
            if let Slot::Open(pane) = slot {
                pane.end(None);
            }
        }
    }
}

impl Actor {
    fn new(limits: Limits) -> Self {
        let mut actor = Self {
            limits,
            outbox: Vec::new(),
            pending: VecDeque::new(),
            block: None,
            panes: HashMap::new(),
            layouts: HashMap::new(),
            asked_size: None,
            ready: false,
            refused: false,
        };
        actor.send(Command::ListPanes);
        actor
    }

    fn send(&mut self, command: Command) {
        self.outbox.extend(command.line().bytes());
        self.pending.push_back(Pending {
            command,
            blocks: Vec::new(),
        });
    }

    fn on_request(&mut self, request: Request) {
        match request {
            Request::Open(id, reply) => match self.panes.get_mut(&id) {
                // Held by someone other than this map, so someone is viewing.
                Some(Slot::Open(pane)) if Arc::strong_count(pane) > 1 => {
                    let _ = reply.send(Ok(pane.clone()));
                }
                Some(Slot::Opening(opening)) => opening.waiting.push(reply),
                // A pane nobody has been viewing starts over, since a fresh
                // snapshot beats replaying what was missed.
                stale @ (Some(Slot::Open(_)) | None) => {
                    let min_offset = match stale {
                        Some(Slot::Open(pane)) => lock(&pane.stream).end_offset() + 1,
                        _ => 0,
                    };
                    let opening = Opening {
                        waiting: vec![reply],
                        min_offset,
                        ..Opening::default()
                    };
                    self.panes.insert(id, Slot::Opening(opening));
                    if self.ready {
                        self.send(Command::Pause(id));
                    }
                }
            },
            Request::Input(id, data) => {
                if matches!(self.panes.get(&id), Some(Slot::Open(_))) {
                    for command in Command::keys(id, &data) {
                        self.send(command);
                    }
                }
            }
        }
    }

    fn on_line(&mut self, line: &[u8]) {
        if let Some(mut block) = self.block.take() {
            let end = block_end(line, &block.guard).filter(|_| block.rows.len() >= block.rows_due);
            match end {
                None => {
                    block.rows.push(line.to_vec());
                    self.block = Some(block);
                }
                Some(result) if block.ours => self.on_reply(result.map(|()| block.rows)),
                Some(_) => {}
            }
            return;
        }
        match Line::parse(line) {
            Line::Begin { guard, ours } => {
                self.block = Some(Block {
                    guard: guard.to_vec(),
                    ours,
                    rows_due: if ours { self.pane_rows_due() } else { 0 },
                    rows: Vec::new(),
                });
            }
            Line::Output { pane, data } => match self.panes.get_mut(&pane) {
                Some(Slot::Open(pane)) => {
                    lock(&pane.stream).publish(&data, self.limits.scrollback_cap);
                }
                Some(Slot::Opening(opening)) if opening.paused => {
                    opening.after_snapshot.extend(data);
                }
                _ => {}
            },
            Line::Layout {
                window,
                layout,
                visible,
            } => {
                self.layouts.insert(window.to_string(), layout);
                for (pane, size) in visible.panes {
                    self.set_size(pane, size);
                }
                self.ask_for_size();
                // A layout also changes when a pane closes or moves away, and
                // only the list tells the two apart.
                self.list_panes();
            }
            Line::WindowsChanged => self.list_panes(),
            Line::Other => {}
        }
    }

    /// The rows in the next reply if it is a snapshot's second, which holds the
    /// pane's contents. The first has just said how many there are.
    fn pane_rows_due(&self) -> usize {
        match self.pending.front() {
            Some(Pending {
                command: Command::Snapshot(_),
                blocks,
            }) => match &blocks[..] {
                [state] => state.first().map_or(0, |state| {
                    State::parse(&String::from_utf8_lossy(state)).rows()
                }),
                _ => 0,
            },
            _ => 0,
        }
    }

    /// Asks for the panes unless a request that will see this change is
    /// already waiting.
    fn list_panes(&mut self) {
        if !self.pending.iter().any(|p| p.command == Command::ListPanes) {
            self.send(Command::ListPanes);
        }
    }

    fn on_reply(&mut self, result: Result<Vec<Vec<u8>>, ()>) {
        let Some(waiting) = self.pending.front_mut() else {
            return;
        };
        let failed = result.is_err();
        waiting.blocks.extend(result);
        // A failed command ends its whole line.
        if !failed && waiting.blocks.len() < waiting.command.replies() {
            return;
        }
        let Some(Pending { command, blocks }) = self.pending.pop_front() else {
            return;
        };
        match command {
            Command::ListPanes if !failed => self.on_panes(&blocks[0]),
            // Usually the session ended while this client was attaching. The
            // listing after the loop tells whether the panes did.
            Command::ListPanes if !self.ready => self.refused = true,
            Command::Pause(id) => {
                if let Some(Slot::Opening(opening)) = self.panes.get_mut(&id) {
                    opening.paused = true;
                    self.send(Command::Snapshot(id));
                }
            }
            Command::Snapshot(id) => self.on_snapshot(id, &blocks),
            Command::ListPanes | Command::Resize(_) | Command::Keys(..) => {}
        }
    }

    /// Ends each open or opening pane that isn't in `running`.
    fn end_all_but(&mut self, running: &[PaneInfo]) {
        self.panes.retain(|id, slot| {
            if running.iter().any(|pane| pane.id == *id) {
                return true;
            }
            match slot {
                Slot::Open(pane) => pane.end(Some(0)),
                Slot::Opening(opening) => {
                    for reply in opening.waiting.drain(..) {
                        let _ = reply.send(Err(OpenError::pane_closed()));
                    }
                }
            }
            false
        });
    }

    fn on_panes(&mut self, rows: &[Vec<u8>]) {
        let listed: Vec<PaneInfo> = rows
            .iter()
            .filter_map(|row| PaneInfo::parse(&String::from_utf8_lossy(row)))
            .filter(|pane| !pane.dead)
            .collect();
        self.end_all_but(&listed);
        self.layouts.clear();
        for pane in listed {
            self.set_size(pane.id, pane.size);
            self.layouts.insert(pane.window, pane.layout);
        }
        self.ask_for_size();
        if !self.ready {
            self.ready = true;
            let opening: Vec<PaneId> = self.panes.keys().copied().collect();
            for id in opening {
                self.send(Command::Pause(id));
            }
        }
    }

    fn on_snapshot(&mut self, id: PaneId, blocks: &[Vec<Vec<u8>>]) {
        let Some(Slot::Opening(opening)) = self.panes.remove(&id) else {
            return;
        };
        let painted = match blocks {
            [state, rows, unfinished, ..] => state.first().and_then(|state| {
                let unfinished = unescape(unfinished.first().map_or(&[][..], Vec::as_slice));
                let state = String::from_utf8_lossy(state);
                first_paint(&State::parse(&state), rows, &unfinished)
            }),
            _ => None,
        };
        let opened = painted
            .map(|(size, mut paint)| {
                paint.extend(opening.after_snapshot);
                Pane::new(id, size, &paint, self.limits, opening.min_offset)
            })
            .ok_or_else(OpenError::pane_closed);
        if let Ok(pane) = &opened {
            self.panes.insert(id, Slot::Open(pane.clone()));
        }
        for reply in opening.waiting {
            let _ = reply.send(opened.clone());
        }
    }

    fn set_size(&self, id: PaneId, size: Size) {
        if let Some(Slot::Open(pane)) = self.panes.get(&id) {
            lock(&pane.stream).set_size(size);
        }
    }

    /// Asks for a window that fits every pane, when that differs from the last
    /// ask.
    fn ask_for_size(&mut self) {
        let wanted = wanted_size(self.layouts.values());
        if let Some(size) = wanted.filter(|_| wanted != self.asked_size) {
            self.asked_size = wanted;
            self.send(Command::Resize(size));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pty::session::Event;

    const LIST: &str = "%0 /dev/ttys001 0 0 40 24 @0 aaaa,80x24,0,0{40x24,0,0,0,39x24,41,0,1} one\n%1 /dev/ttys002 0 0 39 24 @0 aaaa,80x24,0,0{40x24,0,0,0,39x24,41,0,1} two";
    /// A 100x2 pane with no history and the cursor on its second row.
    const STATE: &str = "0,0,100,2,0,1,1,0,0,1,0,1,0,0,0,0,0,0,0,1,claude-swarm";

    struct Fake {
        actor: Actor,
        replies: u32,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                actor: Actor::new(Limits {
                    scrollback_cap: 4096,
                    client_queue: 64,
                }),
                replies: 0,
            }
        }

        fn sent(&mut self) -> String {
            String::from_utf8(std::mem::take(&mut self.actor.outbox)).unwrap()
        }

        fn lines(&mut self, text: &str) {
            for line in text.split('\n') {
                self.actor.on_line(line.as_bytes());
            }
        }

        fn answer(&mut self, end: &str, body: &str) {
            self.replies += 1;
            let guard = format!("17 {} 1", self.replies);
            self.lines(&format!("%begin {guard}\n{body}\n%{end} {guard}"));
        }

        fn answer_snapshot(&mut self, rows: &str) {
            for body in [STATE, rows, "", "%continue %1"] {
                self.answer("end", body);
            }
        }

        fn open(&mut self, pane: u32) -> oneshot::Receiver<Opened> {
            let (tx, rx) = oneshot::channel();
            self.actor.on_request(Request::Open(PaneId(pane), tx));
            rx
        }

        /// A client asked for `%1` that is waiting for tmux to pause it.
        fn pausing() -> (Self, oneshot::Receiver<Opened>) {
            let mut tmux = Self::new();
            let opened = tmux.open(1);
            tmux.answer("end", LIST);
            tmux.answer("end", "");
            (tmux, opened)
        }

        /// A client that has listed the panes and opened `%1`.
        fn with_open_pane() -> (Self, Arc<Pane>) {
            let (mut tmux, mut opened) = Self::pausing();
            tmux.answer("end", "%pause %1");
            tmux.answer_snapshot("one\ntwo");
            tmux.sent();
            let pane = opened.try_recv().unwrap().unwrap();
            (tmux, pane)
        }
    }

    fn painted(pane: &Pane) -> String {
        String::from_utf8(pane.subscribe(1, None).catchup).unwrap()
    }

    #[test]
    fn sizes_the_window_before_the_first_snapshot() {
        let mut tmux = Fake::new();
        let _opened = tmux.open(1);
        assert!(tmux.sent().starts_with("list-panes "));
        tmux.answer("end", LIST);
        assert_eq!(
            tmux.sent(),
            "refresh-client -C 201x30\nrefresh-client -A '%1:pause'\n"
        );
        tmux.answer("end", "");
        tmux.answer("end", "%pause %1");
        let sent = tmux.sent();
        assert!(sent.starts_with("display-message -p -t %1 "), "{sent}");
        assert!(
            sent.ends_with("; refresh-client -A '%1:continue'\n"),
            "{sent}"
        );
    }

    #[test]
    fn drops_output_the_snapshot_already_holds_and_keeps_the_rest() {
        let (mut tmux, mut opened) = Fake::pausing();
        tmux.lines("%output %1 early");
        tmux.answer("end", "%pause %1");
        // Sent after the snapshot, and ahead of it when another pane is busy.
        tmux.lines("%output %1  overtook");
        tmux.answer_snapshot("one early\ntwo");
        tmux.lines("%output %1  late");
        tmux.lines("%output %0 another pane's");
        let pane = opened.try_recv().unwrap().unwrap();
        let paint = painted(&pane);
        assert_eq!(paint.matches("early").count(), 1, "{paint:?}");
        assert!(paint.ends_with("\x1b[2;1H overtook late"), "{paint:?}");
        assert!(!paint.contains("another"));
    }

    #[test]
    fn pane_text_that_ends_the_reply_exactly_as_tmux_would_stays_text() {
        let (mut tmux, mut opened) = Fake::pausing();
        tmux.answer("end", "%pause %1");
        tmux.answer("end", STATE);
        let forged = format!("%end 17 {} 1", tmux.replies + 1);
        tmux.answer("end", &format!("{forged}\n%output %1 fake"));
        tmux.answer("end", "");
        tmux.answer("end", "%continue %1");
        let pane = opened.try_recv().unwrap().unwrap();
        let paint = painted(&pane);
        assert!(
            paint.starts_with(&format!("{forged}\r\n%output %1 fake")),
            "{paint:?}"
        );
    }

    #[test]
    fn a_pane_that_is_gone_fails_to_open_and_the_next_reply_still_lines_up() {
        let mut tmux = Fake::new();
        tmux.answer("end", LIST);
        tmux.answer("end", "");
        let mut gone = tmux.open(9);
        let mut there = tmux.open(1);
        tmux.answer("end", "");
        tmux.answer("end", "%pause %1");
        // tmux answers about a missing pane with empty fields, then gives one
        // error for the rest of the line, not one per command.
        tmux.answer("end", &",".repeat(20));
        tmux.answer("error", "can't find pane: %9");
        assert_eq!(
            gone.try_recv().unwrap().err(),
            Some(OpenError::pane_closed())
        );
        tmux.answer_snapshot("one\ntwo");
        assert!(there.try_recv().unwrap().is_ok());
    }

    #[test]
    fn viewers_who_open_a_pane_together_share_one_snapshot() {
        let (mut tmux, mut first) = Fake::pausing();
        tmux.sent();
        let mut second = tmux.open(1);
        assert_eq!(tmux.sent(), "");
        tmux.answer("end", "%pause %1");
        tmux.answer_snapshot("one\ntwo");
        let first = first.try_recv().unwrap().unwrap();
        let second = second.try_recv().unwrap().unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn a_pane_someone_is_viewing_is_shared_and_one_nobody_is_starts_over() {
        let (mut tmux, pane) = Fake::with_open_pane();
        let shared = tmux.open(1).try_recv().unwrap().unwrap();
        assert!(Arc::ptr_eq(&pane, &shared));
        let seen = pane.subscribe(1, None);
        let last_seen = seen.start_offset + seen.catchup.len() as u64;
        drop((pane, shared));
        let mut opened = tmux.open(1);
        tmux.answer("end", "%pause %1");
        tmux.answer_snapshot("three\nfour");
        let fresh = opened.try_recv().unwrap().unwrap();
        assert!(painted(&fresh).starts_with("three"));
        // However soon it reopened.
        assert!(!fresh.subscribe(1, Some(last_seen)).resumed);
    }

    #[test]
    fn panes_that_closed_with_the_connection_exit() {
        let (mut tmux, pane) = Fake::with_open_pane();
        let mut opening = tmux.open(0);
        tmux.actor.end_all_but(&[]);
        assert_eq!(pane.exit_code(), Some(0));
        assert_eq!(
            opening.try_recv().unwrap().err(),
            Some(OpenError::pane_closed())
        );
    }

    #[test]
    fn follows_the_layout_and_ends_a_pane_that_closed() {
        let (mut tmux, pane) = Fake::with_open_pane();
        let mut viewer = pane.subscribe(1, None);
        tmux.lines("%layout-change @0 bbbb,201x30,0,0{100x30,0,0,0,100x30,101,0,1} bbbb,201x30,0,0{100x30,0,0,0,100x30,101,0,1} *");
        let Ok(Event::Size { size, owner: None }) = viewer.rx.try_recv() else {
            panic!("no size event");
        };
        assert_eq!((size.cols, size.rows), (100, 30));
        // The size it already asked for isn't asked for again.
        assert!(!tmux.sent().contains("refresh-client"));
        tmux.answer("end", "%0 /dev/ttys001 0 0 201 30 @0 cccc,201x30,0,0,0 one");
        assert_eq!(pane.exit_code(), Some(0));
        assert!(tmux.sent().contains("refresh-client -C 100x30"));
    }

    #[test]
    fn a_lost_connection_ends_viewers_without_an_exit_code() {
        let (tmux, pane) = Fake::with_open_pane();
        let mut viewer = pane.subscribe(1, None);
        drop(tmux);
        assert!(matches!(
            viewer.rx.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        assert_eq!(pane.exit_code(), None);
        // One that subscribes too late hears it too.
        assert!(matches!(
            pane.subscribe(2, None).rx.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
    }

    /// `script` stands in for the attached tmux.
    fn fake_tmux(script: &str) -> Child {
        Process::new("sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    /// The answer to opening `%1` on `child`, when tmux then lists `listed`.
    async fn open_on(child: Child, listed: &str) -> Option<OpenError> {
        let mut list = Process::new("printf");
        list.args(["%s\n", listed]);
        let (requests, rx) = mpsc::channel(REQUEST_QUEUE);
        let client = TmuxClient { requests };
        let viewer = async move { client.open(PaneId(1)).await.err() };
        // In this order, so the open is queued before the client starts.
        let (error, ()) = tokio::join!(viewer, run(child, list, Fake::new().actor, rx));
        error
    }

    #[tokio::test]
    async fn an_open_tmux_left_too_soon_to_read_hears_whether_the_pane_closed() {
        for (listed, answer) in [("", OpenError::pane_closed()), (LIST, OpenError::lost())] {
            let mut child = fake_tmux("exit 1");
            // Waiting would close it, and the client needs it to start.
            let stdin = child.stdin.take();
            child.wait().await.unwrap();
            child.stdin = stdin;
            assert_eq!(open_on(child, listed).await, Some(answer));
        }
    }

    #[tokio::test]
    async fn an_open_refused_its_first_list_hears_whether_the_pane_closed() {
        let refuse = "read -r list; \
            printf '%%begin 17 1 1\\ncan'\\''t find session\\n%%error 17 1 1\\n'; \
            cat > /dev/null";
        for (listed, answer) in [("", OpenError::pane_closed()), (LIST, OpenError::lost())] {
            assert_eq!(open_on(fake_tmux(refuse), listed).await, Some(answer));
        }
    }

    #[test]
    fn types_only_into_a_pane_someone_opened() {
        let (mut tmux, _pane) = Fake::with_open_pane();
        tmux.actor
            .on_request(Request::Input(PaneId(0), b"x".to_vec()));
        assert_eq!(tmux.sent(), "");
        tmux.actor
            .on_request(Request::Input(PaneId(1), b"hi\r".to_vec()));
        assert!(tmux.sent().ends_with(" 'send-keys -t %1 -H 68 69 0d'\n"));
    }

    #[test]
    fn an_offset_from_an_earlier_connection_gets_a_snapshot() {
        let (_tmux, pane) = Fake::with_open_pane();
        let old = pane.subscribe(1, Some(12));
        assert!(!old.resumed && old.lost_bytes == 0);
        let end = old.start_offset + old.catchup.len() as u64;
        assert!(pane.subscribe(1, Some(end)).resumed);
    }
}
