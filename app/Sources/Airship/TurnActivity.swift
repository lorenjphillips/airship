import SwiftUI
import Observation

@MainActor @Observable final class ActivityPresentation {
    private(set) var value: String?
    private(set) var since: Double?
    private(set) var turnStart: Date?
    private(set) var blocked: String?
    @ObservationIgnored private var identity: String
    @ObservationIgnored private var expiry: Task<Void, Never>?

    init(_ unit: Unit) {
        identity = unit.conversationBinding.identity
        value = unit.activity; since = unit.since; blocked = unit.blocked?.kind
        if Self.active(unit.activity) { turnStart = unit.since.map(Date.init(timeIntervalSince1970:)) ?? Date() }
    }

    deinit { expiry?.cancel() }

    static func active(_ activity: String?) -> Bool { ["working", "starting", "refreshing", "needs_you", "asked"].contains(activity ?? "") }

    func update(_ unit: Unit) {
        if identity != unit.conversationBinding.identity {
            expiry?.cancel(); expiry = nil; turnStart = nil; value = nil
            identity = unit.conversationBinding.identity
        }
        if unit.activity == "unknown", let value, value != "unknown", !unit.isFinished {
            guard expiry == nil else { return }
            expiry = Task { [weak self] in
                do { try await Task.sleep(for: .seconds(1)) } catch { return }
                guard let self else { return }
                self.blocked = nil; self.value = "unknown"; self.since = unit.since; self.turnStart = nil; self.expiry = nil
            }
            return
        }
        expiry?.cancel(); expiry = nil
        if Self.active(unit.activity) {
            if turnStart == nil { turnStart = unit.since.map(Date.init(timeIntervalSince1970:)) ?? Date() }
        } else { turnStart = nil }
        value = unit.activity; since = unit.since; blocked = unit.blocked?.kind
    }
}


struct TurnActivityLine: View {
    let activity: String?
    let blocked: String?
    let started: Date?
    var toolCalls = 0
    var outputTokens: Int?
    var context: String?
    private var waiting: Bool { blocked != nil || activity == "needs_you" || activity == "asked" }
    private var label: String {
        if waiting { return blocked == "permission" ? "Waiting for approval" : "Waiting for input" }
        return activity == "starting" ? "Starting" : activity == "refreshing" ? "Refreshing context" : "Working"
    }
    var body: some View {
        HStack(spacing: 6) {
            if waiting { Image(systemName: "pause.circle").font(.appSystem(size: 11)).foregroundStyle(P.text3) }
            else { WorkingMark() }
            Text(label).textStyle(.caption).foregroundStyle(P.text3)
            if let started, !waiting {
                TimelineView(.periodic(from: started.addingTimeInterval(1), by: 1)) { context in
                    let seconds = max(0, Int(context.date.timeIntervalSince(started)))
                    if seconds >= 1 { Text(seconds < 60 ? "\(seconds)s" : "\(seconds / 60)m \(seconds % 60)s").monospacedDigit().textStyle(.caption).foregroundStyle(P.text3) }
                }
            }
            if toolCalls >= 2, ActivityPresentation.active(activity) {
                Text("· \(toolCalls) tool calls").monospacedDigit().textStyle(.caption).foregroundStyle(P.text3)
            }
            if let output = TurnFigures.output(outputTokens), ActivityPresentation.active(activity) {
                Text("· " + output).monospacedDigit().textStyle(.caption).foregroundStyle(P.text3)
                    .accessibilityLabel(output.dropFirst(2) + " received")
            }
            Spacer()
            if let context {
                Text(context).monospacedDigit().textStyle(.caption).foregroundStyle(P.text3)
                    .accessibilityLabel("Context used: " + context).help("Context used")
            }
        }.lineLimit(1)
    }
}
