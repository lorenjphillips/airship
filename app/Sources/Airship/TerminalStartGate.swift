import SwiftUI

struct TerminalStartGate<Content: View>: View {
    let attachment: TerminalAttachment
    let generation: Int
    let unit: Unit?
    let bypass: Bool
    @ViewBuilder let content: () -> Content
    @State private var gate: TerminalGate
    @State private var seenProcess: String
    @State private var seenGeneration: Int
    @State private var opened: String?
    @State private var tick = 0

    init(attachment: TerminalAttachment, generation: Int, unit: Unit?, bypass: Bool, @ViewBuilder content: @escaping () -> Content) {
        self.attachment = attachment
        self.generation = generation
        self.unit = unit
        self.bypass = bypass
        self.content = content
        _gate = State(initialValue: TerminalGate(shown: Date().timeIntervalSince1970))
        _seenProcess = State(initialValue: attachment.process)
        _seenGeneration = State(initialValue: generation)
    }

    private var identity: String { attachment.process + "|" + String(generation) }

    private func observed(_ now: Double) -> TerminalGate {
        gate.observing(process: attachment.process, generation: generation, seenProcess: seenProcess, seenGeneration: seenGeneration, now: now)
    }

    private func state(_ now: Double) -> TerminalGate.State {
        if bypass || opened == identity { return .attach }
        return observed(now).state(started: unit?.started, activity: unit?.activity, now: now)
    }

    var body: some View {
        let state = tick >= 0 ? state(Date().timeIntervalSince1970) : .attach
        Group {
            if state == .attach { content() } else {
                HStack(spacing: Space.x6) {
                    ASpinner(size: 10, color: P.text3)
                    Text(state == .reconnecting ? "Reconnecting…" : "Starting " + (unit?.runtime.map(RuntimeName.label) ?? "session") + "…")
                        .textStyle(.caption).foregroundStyle(P.text3)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .accessibilityElement(children: .combine)
            }
        }
        .onChange(of: identity) {
            gate = observed(Date().timeIntervalSince1970)
            seenProcess = attachment.process
            seenGeneration = generation
        }
        .task(id: identity + "|" + String(state == .attach)) {
            if state == .attach { opened = identity; return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(200))
                tick += 1
            }
        }
    }
}
