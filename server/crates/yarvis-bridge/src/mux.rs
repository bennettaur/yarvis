//! Many byte streams over one pipe, each with its own flow control.
//!
//! Only the container side opens streams; the host side accepts them. Each
//! side may have at most [`WINDOW`] bytes of a stream sent and not yet
//! consumed by the other, and the receiver grants more as it hands bytes to
//! its reader. That bounds what the host buffers for a container that
//! floods the pipe: a peer that sends past its window, or breaks the
//! protocol any other way, ends the whole bridge.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream};
use tokio::io::{ReadHalf, WriteHalf};
use tokio::sync::{Notify, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::frame::{Channel, Frame, FrameError, MAX_PAYLOAD, VERSION};

/// Bytes of one stream a side may have in flight.
pub const WINDOW: usize = 256 * 1024;
/// Streams the host side keeps open at once. Past it, an open is reset.
pub const MAX_STREAMS: usize = 64;
/// Credit a peer may grant on one stream. A well-behaved peer never grants
/// more than [`WINDOW`] beyond what it was sent.
const MAX_CREDIT: usize = 2 * WINDOW;
/// The buffer between a stream's pumps and the code using it.
const DUPLEX_BUFFER: usize = 64 * 1024;
/// Frames queued for the writer. Senders wait when it's full.
const QUEUED_FRAMES: usize = 256;
/// Credit and resets, which the writer sends ahead of queued data so a
/// stream's credit never waits behind another stream's bulk transfer.
const QUEUED_CONTROL: usize = 1024;
/// The read buffer on the pipe, so a small frame costs no syscall of its own.
const READ_BUFFER: usize = 64 * 1024;
/// Opened streams waiting for the host to pick them up.
const QUEUED_OPENS: usize = 16;
/// What the writer gathers into one write.
const WRITE_BATCH: usize = 64 * 1024;
/// Bytes a stream may keep sending after its user stopped reading, before
/// it is reset. Enough for the rest of a request the host answered early
/// (a 413, say) to drain so the answer can be read.
const DISCARD_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Opens streams and says hello.
    Container,
    /// Accepts streams and waits for the hello.
    Host,
}

/// A stream the container side opened.
pub struct Incoming {
    pub channel: Channel,
    pub stream: DuplexStream,
}

#[derive(Default)]
struct Inbound {
    data: Vec<u8>,
    fin: bool,
    /// Bytes received and not yet credited back: buffered here, or taken by
    /// the receive pump and on their way to the user. The window bounds it.
    outstanding: usize,
}

struct StreamState {
    inbound: Arc<(Mutex<Inbound>, Notify)>,
    /// Bytes this side may still send.
    credit: Arc<Semaphore>,
    reset: watch::Sender<bool>,
}

struct Shared {
    /// Hello, open, data and fin, in order: a fin must follow its stream's
    /// last data.
    out: mpsc::Sender<Frame>,
    /// Window and reset frames, which may overtake data.
    control: mpsc::Sender<Frame>,
    streams: Mutex<HashMap<u32, StreamState>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// Drops a stream: both pumps stop, and its reader sees the end.
    fn reset(&self, id: u32) {
        if let Some(state) = lock(&self.streams).remove(&id) {
            state.credit.close();
            let _ = state.reset.send(true);
        }
    }

    fn reset_all(&self) {
        let ids: Vec<u32> = lock(&self.streams).keys().copied().collect();
        for id in ids {
            self.reset(id);
        }
    }

    /// Called as each pump of a stream ends; the second one removes it.
    fn half_done(&self, id: u32, halves: &AtomicU8) {
        if halves.fetch_add(1, Ordering::SeqCst) == 1 {
            lock(&self.streams).remove(&id);
        }
    }

    /// Registers a stream and starts its pumps. Returns the end its user
    /// reads and writes.
    fn attach(self: &Arc<Self>, id: u32) -> DuplexStream {
        let (user, ours) = tokio::io::duplex(DUPLEX_BUFFER);
        let inbound = Arc::new((Mutex::new(Inbound::default()), Notify::new()));
        let credit = Arc::new(Semaphore::new(WINDOW));
        let (reset, reset_rx) = watch::channel(false);
        lock(&self.streams).insert(
            id,
            StreamState {
                inbound: inbound.clone(),
                credit: credit.clone(),
                reset,
            },
        );
        let (from_user, to_user) = tokio::io::split(ours);
        let halves = Arc::new(AtomicU8::new(0));
        tokio::spawn(send_pump(
            self.clone(),
            id,
            from_user,
            credit,
            reset_rx.clone(),
            halves.clone(),
        ));
        tokio::spawn(receive_pump(
            self.clone(),
            id,
            to_user,
            inbound,
            reset_rx,
            halves,
        ));
        user
    }
}

/// Sends what the stream's user writes, as credit allows.
async fn send_pump(
    shared: Arc<Shared>,
    id: u32,
    mut from_user: ReadHalf<DuplexStream>,
    credit: Arc<Semaphore>,
    mut reset: watch::Receiver<bool>,
    halves: Arc<AtomicU8>,
) {
    let mut buf = vec![0u8; MAX_PAYLOAD];
    loop {
        let read = tokio::select! {
            read = from_user.read(&mut buf) => read,
            _ = reset.changed() => break,
        };
        let n = match read {
            Ok(0) | Err(_) => {
                let _ = shared.out.send(Frame::Fin { stream: id }).await;
                break;
            }
            Ok(n) => n,
        };
        // Closed when the stream is reset.
        match credit.acquire_many(n as u32).await {
            Ok(permits) => permits.forget(),
            Err(_) => break,
        }
        let frame = Frame::Data {
            stream: id,
            data: buf[..n].to_vec(),
        };
        if shared.out.send(frame).await.is_err() {
            break;
        }
    }
    shared.half_done(id, &halves);
}

/// Hands what the peer sent to the stream's user, and grants the peer
/// credit for it once the user's buffer took it.
///
/// A user that stops reading (an HTTP server answering early and closing)
/// may still have bytes on their way out. Resetting would let the reset
/// overtake them, so what arrives after is dropped instead, with credit,
/// until the peer finishes.
async fn receive_pump(
    shared: Arc<Shared>,
    id: u32,
    mut to_user: WriteHalf<DuplexStream>,
    inbound: Arc<(Mutex<Inbound>, Notify)>,
    mut reset: watch::Receiver<bool>,
    halves: Arc<AtomicU8>,
) {
    let mut discarding = false;
    let mut discarded = 0usize;
    loop {
        let (data, fin) = {
            let mut state = lock(&inbound.0);
            (std::mem::take(&mut state.data), state.fin)
        };
        if data.is_empty() && !fin {
            tokio::select! {
                _ = inbound.1.notified() => continue,
                _ = reset.changed() => break,
            }
        }
        if !data.is_empty() {
            if !discarding {
                let written = tokio::select! {
                    written = to_user.write_all(&data) => written,
                    _ = reset.changed() => break,
                };
                discarding = written.is_err();
            }
            if discarding {
                discarded = discarded.saturating_add(data.len());
                if discarded > DISCARD_LIMIT {
                    let _ = shared.control.send(Frame::Reset { stream: id }).await;
                    shared.reset(id);
                    break;
                }
            }
            lock(&inbound.0).outstanding -= data.len();
            let credit = Frame::Window {
                stream: id,
                credit: data.len() as u32,
            };
            if shared.control.send(credit).await.is_err() {
                break;
            }
        }
        if fin && lock(&inbound.0).data.is_empty() {
            let _ = to_user.shutdown().await;
            break;
        }
    }
    shared.half_done(id, &halves);
}

/// Opens streams on the container side.
#[derive(Clone)]
pub struct Opener {
    shared: Arc<Shared>,
    next_id: Arc<AtomicU32>,
}

impl Opener {
    pub async fn open(&self, channel: Channel) -> std::io::Result<DuplexStream> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        // Registered before the open goes out, so a reset that answers it
        // finds the stream. The user gets it only after, so no data can
        // precede the open.
        let stream = self.shared.attach(id);
        self.shared
            .out
            .send(Frame::Open {
                stream: id,
                channel,
            })
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the bridge closed")
            })?;
        Ok(stream)
    }
}

pub struct Mux {
    /// Opens streams; only the container side may use it.
    pub opener: Opener,
    /// Streams the container side opened; only the host side gets any.
    pub incoming: mpsc::Receiver<Incoming>,
    /// Fires on the host side when the container side said hello.
    pub ready: oneshot::Receiver<()>,
    /// Ends when the pipe closes or the peer breaks the protocol.
    pub done: JoinHandle<Result<(), FrameError>>,
}

impl Mux {
    pub fn start<R, W>(reader: R, writer: W, role: Role) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, out_rx) = mpsc::channel(QUEUED_FRAMES);
        let (control, control_rx) = mpsc::channel(QUEUED_CONTROL);
        let shared = Arc::new(Shared {
            out,
            control,
            streams: Mutex::new(HashMap::new()),
        });
        let (incoming_tx, incoming) = mpsc::channel(QUEUED_OPENS);
        let (ready_tx, ready) = oneshot::channel();
        if role == Role::Container {
            // The channel is empty, so this can't fail or wait.
            let _ = shared.out.try_send(Frame::Hello { version: VERSION });
        }
        let done = tokio::spawn(run(
            shared.clone(),
            role,
            reader,
            writer,
            Outgoing {
                frames: out_rx,
                control: control_rx,
            },
            incoming_tx,
            ready_tx,
        ));
        Self {
            opener: Opener {
                shared,
                next_id: Arc::new(AtomicU32::new(1)),
            },
            incoming,
            ready,
            done,
        }
    }
}

struct ResetOnDrop(Arc<Shared>);

impl Drop for ResetOnDrop {
    fn drop(&mut self) {
        self.0.reset_all();
    }
}

/// The writer's two queues: see [`Shared`].
struct Outgoing {
    frames: mpsc::Receiver<Frame>,
    control: mpsc::Receiver<Frame>,
}

async fn run<R, W>(
    shared: Arc<Shared>,
    role: Role,
    reader: R,
    writer: W,
    outgoing: Outgoing,
    incoming: mpsc::Sender<Incoming>,
    ready: oneshot::Sender<()>,
) -> Result<(), FrameError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    // Every stream ends with the mux, even when its task is aborted.
    let _reset = ResetOnDrop(shared.clone());
    let writing = write_frames(writer, outgoing);
    let reader = BufReader::with_capacity(READ_BUFFER, reader);
    let reading = read_frames(&shared, role, reader, incoming, ready);
    let result = tokio::select! {
        result = reading => result,
        result = writing => result.map_err(FrameError::Io),
    };
    match result {
        Err(FrameError::Closed) => Ok(()),
        other => other,
    }
}

async fn write_frames<W: AsyncWrite + Unpin>(
    mut writer: W,
    Outgoing {
        mut frames,
        mut control,
    }: Outgoing,
) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(WRITE_BATCH + MAX_PAYLOAD);
    loop {
        // Both senders live in `Shared`, so one closing means both have.
        let first = tokio::select! {
            biased;
            frame = control.recv() => frame,
            frame = frames.recv() => frame,
        };
        let Some(first) = first else {
            return Ok(());
        };
        buf.clear();
        first.encode(&mut buf);
        while let Ok(frame) = control.try_recv() {
            frame.encode(&mut buf);
        }
        while buf.len() < WRITE_BATCH {
            match frames.try_recv() {
                Ok(frame) => frame.encode(&mut buf),
                Err(_) => break,
            }
        }
        writer.write_all(&buf).await?;
        writer.flush().await?;
    }
}

async fn read_frames<R: AsyncRead + Unpin>(
    shared: &Arc<Shared>,
    role: Role,
    mut reader: R,
    incoming: mpsc::Sender<Incoming>,
    ready: oneshot::Sender<()>,
) -> Result<(), FrameError> {
    let mut ready = Some(ready);
    let mut last_opened = 0u32;
    loop {
        let frame = Frame::read(&mut reader).await?;
        if role == Role::Host && ready.is_some() && !matches!(frame, Frame::Hello { .. }) {
            return Err(FrameError::Invalid(
                "the container side didn't say hello".into(),
            ));
        }
        match frame {
            Frame::Hello { version } => {
                let Some(ready) = ready.take().filter(|_| role == Role::Host) else {
                    return Err(FrameError::Invalid("an unexpected hello".into()));
                };
                if version != VERSION {
                    return Err(FrameError::Invalid(format!(
                        "the container side speaks version {version}, the host {VERSION}"
                    )));
                }
                let _ = ready.send(());
            }
            Frame::Open { stream, channel } => {
                if role != Role::Host {
                    return Err(FrameError::Invalid("the host opened a stream".into()));
                }
                if stream <= last_opened {
                    return Err(FrameError::Invalid(format!("stream {stream} reused")));
                }
                last_opened = stream;
                if lock(&shared.streams).len() >= MAX_STREAMS {
                    let _ = shared.control.send(Frame::Reset { stream }).await;
                    continue;
                }
                let user = shared.attach(stream);
                if incoming
                    .try_send(Incoming {
                        channel,
                        stream: user,
                    })
                    .is_err()
                {
                    shared.reset(stream);
                    let _ = shared.control.send(Frame::Reset { stream }).await;
                }
            }
            Frame::Data { stream, data } => {
                let streams = lock(&shared.streams);
                // Data for a stream already reset here is dropped.
                let Some(state) = streams.get(&stream) else {
                    continue;
                };
                let mut inbound = lock(&state.inbound.0);
                if inbound.fin {
                    return Err(FrameError::Invalid(format!("data after fin on {stream}")));
                }
                if inbound.outstanding + data.len() > WINDOW {
                    return Err(FrameError::Invalid(format!(
                        "stream {stream} sent past its window"
                    )));
                }
                inbound.outstanding += data.len();
                inbound.data.extend_from_slice(&data);
                drop(inbound);
                state.inbound.1.notify_one();
            }
            Frame::Window { stream, credit } => {
                let streams = lock(&shared.streams);
                let Some(state) = streams.get(&stream) else {
                    continue;
                };
                if state.credit.available_permits() + credit as usize > MAX_CREDIT {
                    return Err(FrameError::Invalid(format!(
                        "stream {stream} was granted too much credit"
                    )));
                }
                state.credit.add_permits(credit as usize);
            }
            Frame::Fin { stream } => {
                let streams = lock(&shared.streams);
                if let Some(state) = streams.get(&stream) {
                    lock(&state.inbound.0).fin = true;
                    state.inbound.1.notify_one();
                }
            }
            Frame::Reset { stream } => shared.reset(stream),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    /// A container side and a host side joined by an in-memory pipe.
    fn pair() -> (Mux, Mux) {
        let (container_io, host_io) = duplex(64 * 1024);
        let (container_read, container_write) = tokio::io::split(container_io);
        let (host_read, host_write) = tokio::io::split(host_io);
        (
            Mux::start(container_read, container_write, Role::Container),
            Mux::start(host_read, host_write, Role::Host),
        )
    }

    #[tokio::test]
    async fn bytes_cross_both_ways_and_each_end_sees_the_other_finish() {
        let (container, mut host) = pair();
        host.ready.await.unwrap();
        let mut ours = container.opener.open(Channel::Session).await.unwrap();
        let incoming = host.incoming.recv().await.unwrap();
        assert_eq!(incoming.channel, Channel::Session);
        let mut theirs = incoming.stream;

        // More than a window each way, so credit has to come back.
        let sent: Vec<u8> = (0..(3 * WINDOW)).map(|i| (i % 251) as u8).collect();
        let to_host = sent.clone();
        let writer = tokio::spawn(async move {
            ours.write_all(&to_host).await.unwrap();
            ours.shutdown().await.unwrap();
            let mut back = Vec::new();
            ours.read_to_end(&mut back).await.unwrap();
            back
        });
        let mut got = Vec::new();
        theirs.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, sent);
        theirs.write_all(b"reply").await.unwrap();
        theirs.shutdown().await.unwrap();
        assert_eq!(writer.await.unwrap(), b"reply");
    }

    #[tokio::test]
    async fn streams_are_independent() {
        let (container, mut host) = pair();
        let mut a = container.opener.open(Channel::Model).await.unwrap();
        let mut b = container.opener.open(Channel::Egress).await.unwrap();
        let host_a = host.incoming.recv().await.unwrap();
        let mut host_b = host.incoming.recv().await.unwrap();
        assert_eq!(
            (host_a.channel, host_b.channel),
            (Channel::Model, Channel::Egress)
        );
        // Nothing reads a, so its writer stalls once the window and the
        // buffers are full. b still flows.
        let flood = tokio::spawn(async move {
            let _ = a.write_all(&vec![1u8; 4 * WINDOW]).await;
        });
        b.write_all(b"ping").await.unwrap();
        let mut four = [0u8; 4];
        host_b.stream.read_exact(&mut four).await.unwrap();
        assert_eq!(&four, b"ping");
        assert!(!flood.is_finished());
        flood.abort();
    }

    #[tokio::test]
    async fn the_host_refuses_a_peer_that_sends_past_its_window() {
        let (container_io, host_io) = duplex(1024 * 1024);
        let (host_read, host_write) = tokio::io::split(host_io);
        let host = Mux::start(host_read, host_write, Role::Host);
        let (_, mut raw) = tokio::io::split(container_io);
        let mut frames = Vec::new();
        Frame::Hello { version: VERSION }.encode(&mut frames);
        Frame::Open {
            stream: 1,
            channel: Channel::Session,
        }
        .encode(&mut frames);
        for _ in 0..=(WINDOW / MAX_PAYLOAD) {
            Frame::Data {
                stream: 1,
                data: vec![0; MAX_PAYLOAD],
            }
            .encode(&mut frames);
        }
        raw.write_all(&frames).await.unwrap();
        match host.done.await.unwrap() {
            Err(FrameError::Invalid(why)) => assert!(why.contains("window"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    /// What the host makes of a hello followed by `frames`.
    async fn host_answer(frames: Vec<Frame>) -> Result<(), FrameError> {
        let (container_io, host_io) = duplex(1024 * 1024);
        let (host_read, host_write) = tokio::io::split(host_io);
        let host = Mux::start(host_read, host_write, Role::Host);
        let (_, mut raw) = tokio::io::split(container_io);
        let mut bytes = Vec::new();
        Frame::Hello { version: VERSION }.encode(&mut bytes);
        for frame in frames {
            frame.encode(&mut bytes);
        }
        raw.write_all(&bytes).await.unwrap();
        host.done.await.unwrap()
    }

    #[tokio::test]
    async fn the_host_refuses_a_peer_that_breaks_the_protocol() {
        let open = |stream| Frame::Open {
            stream,
            channel: Channel::Session,
        };
        let cases = vec![
            (vec![open(2), open(2)], "reused"),
            (vec![open(2), open(1)], "reused"),
            (
                vec![
                    open(1),
                    Frame::Window {
                        stream: 1,
                        credit: MAX_CREDIT as u32,
                    },
                ],
                "too much credit",
            ),
            (
                vec![
                    open(1),
                    Frame::Fin { stream: 1 },
                    Frame::Data {
                        stream: 1,
                        data: vec![1],
                    },
                ],
                "data after fin",
            ),
            (vec![Frame::Hello { version: VERSION }], "unexpected hello"),
        ];
        for (frames, expected) in cases {
            match host_answer(frames).await {
                Err(FrameError::Invalid(why)) => assert!(why.contains(expected), "{why}"),
                other => panic!("{expected}: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn the_host_needs_a_hello_first_and_the_right_version() {
        for first in [
            Frame::Open {
                stream: 1,
                channel: Channel::Session,
            },
            Frame::Hello {
                version: VERSION + 1,
            },
        ] {
            let (container_io, host_io) = duplex(4096);
            let (host_read, host_write) = tokio::io::split(host_io);
            let host = Mux::start(host_read, host_write, Role::Host);
            let (_, mut raw) = tokio::io::split(container_io);
            first.write(&mut raw).await.unwrap();
            assert!(matches!(
                host.done.await.unwrap(),
                Err(FrameError::Invalid(_))
            ));
        }
    }

    #[tokio::test]
    async fn opens_past_the_limit_are_reset_and_the_rest_still_work() {
        let (container, mut host) = pair();
        let mut held = Vec::new();
        for _ in 0..MAX_STREAMS {
            container.opener.open(Channel::Session).await.unwrap();
            held.push(host.incoming.recv().await.unwrap());
        }
        let mut refused = container.opener.open(Channel::Session).await.unwrap();
        let mut buf = Vec::new();
        // The reset ends it with nothing to read.
        refused.read_to_end(&mut buf).await.unwrap();
        assert!(buf.is_empty());
        // Once the held streams close on both sides, their slots free up.
        drop(held);
        tokio::spawn(async move {
            while let Some(mut incoming) = host.incoming.recv().await {
                let _ = incoming.stream.write_all(b"pong").await;
                let _ = incoming.stream.shutdown().await;
            }
        });
        let reopened = async {
            loop {
                let mut stream = container.opener.open(Channel::Session).await.unwrap();
                let mut buf = Vec::new();
                stream.read_to_end(&mut buf).await.unwrap();
                if buf == b"pong" {
                    break;
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), reopened)
            .await
            .expect("a slot should free up once the held streams close");
    }

    #[tokio::test]
    async fn a_stream_nobody_reads_is_reset_past_the_discard_limit() {
        let (container, mut host) = pair();
        let mut ours = container.opener.open(Channel::Session).await.unwrap();
        drop(host.incoming.recv().await.unwrap());
        let chunk = vec![0u8; 1024 * 1024];
        let mut sent = 0usize;
        let writing = async {
            while ours.write_all(&chunk).await.is_ok() {
                sent += chunk.len();
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), writing)
            .await
            .expect("the stream should be reset");
        assert!(sent >= DISCARD_LIMIT, "{sent}");
        assert!(sent <= DISCARD_LIMIT + 2 * MAX_CREDIT + 2 * DUPLEX_BUFFER + chunk.len());
    }

    #[tokio::test]
    async fn closing_the_pipe_ends_every_stream() {
        let (container, mut host) = pair();
        let mut ours = container.opener.open(Channel::Session).await.unwrap();
        let _theirs = host.incoming.recv().await.unwrap();
        host.done.abort();
        drop(host);
        let mut buf = Vec::new();
        ours.read_to_end(&mut buf).await.unwrap();
        assert!(container.done.await.unwrap().is_ok());
    }
}
