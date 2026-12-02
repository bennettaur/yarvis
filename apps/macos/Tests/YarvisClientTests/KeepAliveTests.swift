import Foundation
import Testing
@testable import YarvisClient

private let interval = Duration.seconds(10)
private let timeout = Duration.seconds(5)

/// A socket whose pong never comes, as after the Mac slept: `receive` waits
/// until the socket is closed, then reports a dropped connection.
private final class DeadSocket: WebSocketConnection, @unchecked Sendable {
    enum Ping { case hangs, fails, answers }

    private let lock = NSLock()
    private let pingBehaviour: Ping
    private var _pings = 0
    private var _closed = false
    private var receivers: [CheckedContinuation<Void, Never>] = []

    init(ping: Ping = .hangs) {
        pingBehaviour = ping
    }

    var pings: Int { lock.withLock { _pings } }
    var closed: Bool { lock.withLock { _closed } }

    func send(_ message: WebSocketMessage) async throws {}

    func receive() async throws -> WebSocketMessage {
        await withCheckedContinuation { c in
            let done = lock.withLock { () -> Bool in
                if _closed { return true }
                receivers.append(c)
                return false
            }
            if done { c.resume() }
        }
        throw URLError(.networkConnectionLost)
    }

    func ping() async throws {
        lock.withLock { _pings += 1 }
        switch pingBehaviour {
        case .answers: return
        case .fails: throw URLError(.networkConnectionLost)
        case .hangs: try await Task.sleep(for: .seconds(3600))
        }
    }

    func close() {
        let waiting = lock.withLock { () -> [CheckedContinuation<Void, Never>] in
            _closed = true
            defer { receivers = [] }
            return receivers
        }
        waiting.forEach { $0.resume() }
    }
}

/// Lets the first `intervals` waits between pings pass at once, then parks
/// the next wait until the task is cancelled. Pong deadlines pass at once
/// when `pongsExpire`, after running `atDeadline`; otherwise they park too.
private final class KeepAliveClock: @unchecked Sendable {
    private let lock = NSLock()
    private var intervalsLeft: Int
    private let pongsExpire: Bool
    private let atDeadline: @Sendable () -> Void
    private var _intervalWaits = 0

    init(intervals: Int, pongsExpire: Bool = true, atDeadline: @escaping @Sendable () -> Void = {}) {
        intervalsLeft = intervals
        self.pongsExpire = pongsExpire
        self.atDeadline = atDeadline
    }

    var intervalWaits: Int { lock.withLock { _intervalWaits } }

    var sleeper: Sleeper {
        { [self] d in
            if d == timeout {
                guard pongsExpire else {
                    try await Task.sleep(for: .seconds(3600))
                    return
                }
                atDeadline()
                return
            }
            let pass = lock.withLock { () -> Bool in
                _intervalWaits += 1
                guard intervalsLeft > 0 else { return false }
                intervalsLeft -= 1
                return true
            }
            if !pass { try await Task.sleep(for: .seconds(3600)) }
        }
    }

    var keepAlive: KeepAlive { KeepAlive(interval: interval, timeout: timeout, sleep: sleeper) }
}

/// Hands out `sockets` in order, any kind of `WebSocketConnection`.
private final class SequenceOpener: WebSocketOpener, @unchecked Sendable {
    private let lock = NSLock()
    private var sockets: [any WebSocketConnection]

    init(_ sockets: [any WebSocketConnection]) {
        self.sockets = sockets
    }

    func open(_ url: URL) -> any WebSocketConnection {
        lock.withLock { sockets.isEmpty ? FakeSocket([.close(4400)]) : sockets.removeFirst() }
    }
}

@Suite(.timeLimit(.minutes(1))) struct KeepAliveTests {
    @Test func closesASocketWhosePongNeverComes() async {
        let socket = DeadSocket(ping: .hangs)
        await KeepAliveClock(intervals: 1).keepAlive.watch(socket, activity: SocketActivity())
        #expect(socket.closed)
        #expect(await until { socket.pings == 1 })
    }

    @Test func closesASocketWhosePingFails() async {
        let socket = DeadSocket(ping: .fails)
        await KeepAliveClock(intervals: 1, pongsExpire: false).keepAlive
            .watch(socket, activity: SocketActivity())
        #expect(socket.closed)
    }

    @Test func keepsPingingWhileTheServerAnswers() async {
        let socket = DeadSocket(ping: .answers)
        let clock = KeepAliveClock(intervals: 3, pongsExpire: false)
        let watch = Task { await clock.keepAlive.watch(socket, activity: SocketActivity()) }
        #expect(await until { clock.intervalWaits == 4 })
        #expect(socket.pings == 3)
        watch.cancel()
        await watch.value
        #expect(!socket.closed)
    }

    /// The server sends a pong only after the frame it is writing, so a
    /// socket still delivering output past the deadline is alive.
    @Test func aBusySocketStaysOpenUntilItGoesQuiet() async {
        let socket = DeadSocket(ping: .hangs)
        let activity = SocketActivity()
        let deadlines = SocketActivity()
        let clock = KeepAliveClock(intervals: 3) {
            // A message arrives before the first deadline only.
            if deadlines.received == 0 { activity.touch() }
            deadlines.touch()
        }
        await clock.keepAlive.watch(socket, activity: activity)
        #expect(socket.closed)
        #expect(deadlines.received == 2)
        #expect(clock.intervalWaits == 2)
    }

    @Test func stoppingMidPingLeavesTheSocketOpen() async {
        let socket = DeadSocket(ping: .hangs)
        let watch = Task {
            await KeepAliveClock(intervals: 1, pongsExpire: false).keepAlive
                .watch(socket, activity: SocketActivity())
        }
        #expect(await until { socket.pings == 1 })
        watch.cancel()
        await watch.value
        #expect(!socket.closed)
    }

    @Test func aTerminalOnADeadSocketReconnectsAndResumes() async {
        let dead = DeadSocket(ping: .hangs)
        let next = FakeSocket([
            .message(.text(#"{"type":"attached","clientId":1,"mode":"resume","startOffset":0,"endOffset":2,"lostBytes":0,"cols":80,"rows":24,"owner":1}"#)),
            .message(.data(PtyFrame(offset: 0, bytes: Data("hi".utf8)).encoded)),
            .message(.text(#"{"type":"exit","code":0}"#)), .close(1000),
        ])
        let pty = PtyConnection(baseURL: base, token: "t", sessionId: "x", cols: 80, rows: 24,
                                opener: SequenceOpener([dead, next]), sleep: RecordingSleeper().sleeper,
                                keepAlive: KeepAliveClock(intervals: 1).keepAlive)
        await pty.start()
        let updates = await collect(pty.updates)

        #expect(dead.closed)
        #expect(updates.contains(.reconnecting))
        #expect(updates.contains(.output(Data("hi".utf8))))
        #expect(updates.last == .exit(code: 0))
    }

    @Test func theEventStreamOnADeadSocketReconnectsAndResumes() async {
        let dead = DeadSocket(ping: .hangs)
        let next = FakeSocket([.message(eventText(seq: 1)), .close(4400)])
        let stream = EventStream(baseURL: base, token: "t", opener: SequenceOpener([dead, next]),
                                 sleep: RecordingSleeper().sleeper,
                                 keepAlive: KeepAliveClock(intervals: 1).keepAlive)
        await stream.start()
        let updates = await collect(stream.updates)

        #expect(dead.closed)
        #expect(updates.first == .disconnected(retryIn: .seconds(1)))
        #expect(updates.contains { if case .event(let e) = $0 { e.seq == 1 } else { false } })
        #expect(updates.last == .refused(code: 4400))
    }
}
