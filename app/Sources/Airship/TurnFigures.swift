import Foundation

extension TranscriptTool {
    func state(live: Bool) -> String? {
        guard category == "task" else { return status }
        var state = status
        if let agent = progress?.status {
            if agent == "running" { state = agent }
            else if ["ok", "error", "interrupted"].contains(agent), !["error", "interrupted"].contains(status ?? "") { state = agent }
        }
        return state == "running" && !live ? "stopped" : state
    }

    var progressLine: String? {
        guard category == "task", let progress else { return nil }
        let parts = [progress.steps.map { "\($0) tool call\($0 == 1 ? "" : "s")" }, progress.latest].compactMap { $0 }.filter { !$0.isEmpty }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }
}

extension TranscriptEvent {
    func isNewer(thanPaged page: TranscriptEvent) -> Bool {
        guard page.tool?.state(live: true) == "running", let state = tool?.state(live: true) else { return false }
        return state != "running" || (tool?.progress?.steps ?? 0) >= (page.tool?.progress?.steps ?? 0)
    }
}

enum TurnFigures {
    static func tokens(_ count: Int) -> String {
        func rounded(_ unit: Int) -> Int { count / unit + (count % unit >= unit / 2 ? 1 : 0) }
        func scaled(_ tenths: Int, _ suffix: String) -> String { "\(tenths / 10).\(tenths % 10)\(suffix)" }
        guard count >= 1000 else { return String(count) }
        return rounded(100) < 10_000 ? scaled(rounded(100), "k") : scaled(rounded(100_000), "M")
    }

    static func output(_ count: Int?) -> String? {
        guard let count, count > 0 else { return nil }
        return "↓ \(tokens(count)) token\(count == 1 ? "" : "s")"
    }

    static func context(_ used: Int?, of window: Int?) -> String? {
        guard let used, let window, used > 0, window > 0 else { return nil }
        let percent = min((Double(used) / Double(window) * 100).rounded(), 999)
        return (percent < 1 ? "<1%" : "\(Int(percent))%") + " of " + tokens(window)
    }
}

@MainActor extension ChatSession {
    func agentsLive(_ unit: Unit?) -> Bool {
        contextSession == nil && unit.map { !$0.isFinished } == true
    }
}
