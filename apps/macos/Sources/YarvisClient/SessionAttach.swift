/// What a page does with the terminal of a session it watches.
public enum SessionAttach: Sendable, Equatable {
    case keep, attach, detach

    /// `running` says whether the session exists. A terminal goes up only when
    /// it does, since attaching to an id with no session starts a plain shell under it.
    /// `shown` is the terminal on screen, if any.
    public init(sessionId: String, running: Result<Bool, any Error>, shown: (sessionId: String, ended: Bool)?) {
        switch running {
        // A failed check says nothing about the session.
        case .failure: self = .keep
        case .success(false): self = .detach
        case .success(true):
            // A terminal whose session ended never attaches again, so a session
            // started since needs its own.
            self = shown.map { $0.sessionId == sessionId && !$0.ended } == true ? .keep : .attach
        }
    }
}
