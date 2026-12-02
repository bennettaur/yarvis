import Foundation

/// How often a socket is pinged, and how long a pong may take before the
/// socket counts as dead. A connection that died while the Mac slept never
/// reports an error on its own, so without this a terminal sits on it, and
/// typing goes nowhere, until the OS gives up on the TCP connection.
public struct KeepAlive: Sendable {
    public var interval: Duration
    public var timeout: Duration
    public var sleep: Sleeper

    public init(interval: Duration, timeout: Duration, sleep: @escaping Sleeper = realSleep) {
        self.interval = interval
        self.timeout = timeout
        self.sleep = sleep
    }

    /// The server writes a pong only after the frame it is sending, and a
    /// 1 MiB catch-up frame on a slow link can take several seconds, so the
    /// timeout is generous. Closing a busy socket would only start another
    /// catch-up.
    public static let standard = KeepAlive(interval: .seconds(10), timeout: .seconds(15))

    /// Pings `socket` every `interval` and closes it when neither a pong nor
    /// any message (counted in `activity`) arrives within `timeout`. Closing
    /// makes the pending `receive()` throw, which sends the client down its
    /// usual reconnect path. Returns when it closed the socket or the calling
    /// task was cancelled.
    public func watch(_ socket: any WebSocketConnection, activity: SocketActivity) async {
        while !Task.isCancelled {
            do { try await sleep(interval) } catch { return }
            let before = activity.received
            let answered = await pingAnswered(socket)
            if Task.isCancelled { return }
            if !answered && activity.received == before {
                socket.close()
                return
            }
        }
    }

    /// Races a ping against `timeout`. The ping isn't awaited past the
    /// deadline, since on a dead socket its pong handler may never run.
    func pingAnswered(_ socket: any WebSocketConnection) async -> Bool {
        let outcome = FirstOutcome()
        let timeout = self.timeout
        let sleep = self.sleep
        return await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                outcome.set(continuation)
                let ping = Task {
                    do {
                        try await socket.ping()
                        outcome.resolve(true)
                    } catch {
                        outcome.resolve(false)
                    }
                }
                let timer = Task {
                    try? await sleep(timeout)
                    outcome.resolve(false)
                }
                outcome.onResolve { ping.cancel(); timer.cancel() }
            }
        } onCancel: {
            outcome.resolve(false)
        }
    }
}

/// Counts the messages a socket has received, so `KeepAlive` can treat a
/// socket that is busy delivering output as alive.
public final class SocketActivity: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0

    public init() {}

    public var received: Int { lock.withLock { count } }

    public func touch() {
        lock.withLock { count += 1 }
    }
}

/// Resumes a continuation with whichever result arrives first.
private final class FirstOutcome: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Bool, Never>?
    private var result: Bool?
    private var cleanup: (@Sendable () -> Void)?

    func set(_ c: CheckedContinuation<Bool, Never>) {
        let early = lock.withLock { () -> Bool? in
            if result == nil { continuation = c }
            return result
        }
        if let early { c.resume(returning: early) }
    }

    func onResolve(_ f: @escaping @Sendable () -> Void) {
        let done = lock.withLock { () -> Bool in
            if result == nil { cleanup = f }
            return result != nil
        }
        if done { f() }
    }

    func resolve(_ value: Bool) {
        let (c, f) = lock.withLock { () -> (CheckedContinuation<Bool, Never>?, (@Sendable () -> Void)?) in
            guard result == nil else { return (nil, nil) }
            result = value
            defer { continuation = nil; cleanup = nil }
            return (continuation, cleanup)
        }
        c?.resume(returning: value)
        f?()
    }
}
