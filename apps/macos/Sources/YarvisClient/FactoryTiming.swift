import Foundation

// How long work takes in each stage, as the web's `StageTimes.tsx` and the
// timing half of `factory/board.ts`.

/// A stage's name in the times. One a newer server added shows as it sent it.
func timedStageLabel(_ stage: String) -> String {
    switch stage {
    case "refine": return "Refine"
    case "criteria_review": return "Criteria review"
    case "gate_a": return "Gate A"
    case "breakdown": return "Breakdown"
    case "breakdown_review": return "Ticket review"
    case "gate_b": return "Gate B"
    case "build": return "Building"
    case "pr_review": return "PR review"
    case "shipping": return "Shipping"
    case "integration": return "Final check"
    case "gate_c": return "Gate C"
    case "your_answer": return "Waiting for your answer"
    default: return stage.replacingOccurrences(of: "_", with: " ")
    }
}

/// How long one line's work took in one stage lately.
public struct FactoryStageTime: Decodable, Sendable, Equatable {
    public var lineId: String
    public var lineName: String?
    public var stage: String
    /// How many times work went through the stage.
    public var stays: Int
    public var medianSeconds: Double
    public var longestSeconds: Double

    public var label: String { timedStageLabel(stage) }
    public var median: String { factoryDuration(Int(medianSeconds.rounded())) }
    public var longest: String { factoryDuration(Int(longestSeconds.rounded())) }
}

/// A run, or a ticket of it, that has been in its stage longer than any before it.
public struct FactorySlowStay: Decodable, Sendable, Equatable {
    public var runId: String
    public var ticketId: String?
    public var stage: String
    public var since: String
    public var longestSeconds: Double

    /// `Building for 2h 0m, longest before was 30m`.
    public func note(now: Date = Date()) -> String {
        let longest = factoryDuration(Int(longestSeconds.rounded()))
        guard let since = parseISODate(since) else { return "\(timedStageLabel(stage)), longest before was \(longest)" }
        let seconds = Int(now.timeIntervalSince(since).rounded())
        return "\(timedStageLabel(stage)) for \(factoryDuration(seconds)), longest before was \(longest)"
    }
}

public struct FactoryTiming: Decodable, Sendable, Equatable {
    public var stages: [FactoryStageTime]
    public var slow: [FactorySlowStay]

    /// One line's stages, in the server's order.
    public struct LineTimes: Sendable, Equatable, Identifiable {
        public var id: String
        public var name: String
        public var stages: [FactoryStageTime]
    }

    public var lines: [LineTimes] {
        var lines: [LineTimes] = []
        for stage in stages {
            if let i = lines.firstIndex(where: { $0.id == stage.lineId }) {
                lines[i].stages.append(stage)
            } else {
                lines.append(LineTimes(id: stage.lineId, name: stage.lineName ?? stage.lineId, stages: [stage]))
            }
        }
        return lines
    }
}
