import SwiftUI

struct ChatQueue: View {
    @Environment(AirshipStore.self) private var store
    let target: TermTarget
    let unit: Unit?
    @Bindable var chat: ChatSession
    private var snapshot: MessageQueue { chat.queue(unit) }
    private var pending: [QueuedMessage] { (snapshot.messages ?? []).filter { $0.status == "pending" } }
    private var visible: [QueuedMessage] { chat.visibleQueueMessages(unit) }
    private var sending: Bool { (snapshot.messages ?? []).contains { $0.status == "delivering" } }
    private var rowHeight: CGFloat { Space.scaled(30) }
    var body: some View {
        if !visible.isEmpty {
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: Space.x8) {
                    Text("Queue · \(visible.filter { $0.status != "delivered" }.count)").textStyle(.captionMedium).foregroundStyle(P.text2).monospacedDigit().help("Messages are sent in order at the next ready point. Tab reaches Edit, Earlier, Later and Remove; Space activates a control.")
                    Spacer(minLength: 0)
                    if visible.count > 4 { Text("Scroll for \(visible.count - 4) more").textStyle(.caption).foregroundStyle(P.text3) }
                }.padding(.horizontal, Space.x8).frame(height: rowHeight)
                Hairline()
                ScrollView {
                    VStack(spacing: 0) {
                        ForEach(Array(visible.enumerated()), id: \.element.id) { index, message in
                            row(message, index: index)
                        }
                    }
                }.frame(height: min(CGFloat(visible.count), 4) * rowHeight)
                if let message = chat.editingMessage {
                    Hairline()
                    VStack(alignment: .leading, spacing: Space.x4) {
                        ATextArea(text: $chat.queueEditText, placeholder: "Message").frame(height: Space.scaled(60))
                        HStack(spacing: Space.x4) {
                            Spacer()
                            AButton("Cancel", kind: .quiet, size: .sm) { chat.editingMessage = nil }
                            AButton("Save", kind: .secondary, size: .sm) {
                                chat.changeQueue("edit", message: message, revision: chat.queueEditRevision, target: target, store: store)
                            }.disabled(chat.queueBusy || !(snapshot.messages ?? []).contains { $0.id == message.id && $0.status == "pending" } || chat.queueEditText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }
                    }.padding(Space.x6)
                }
            }.background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r3)).stroked(P.border, radius: Radius.r3)
        }
    }
    @ViewBuilder private func row(_ message: QueuedMessage, index: Int) -> some View {
        let current = chat.isCurrentConversation(message)
        let state = message.queueState(current: current)
        let reason = message.waitReason(unit: unit, ahead: (pending.firstIndex { $0.id == message.id } ?? 0) + (sending ? 1 : 0), current: current)
        HStack(spacing: Space.x8) {
            AChip(state.label, tone: state.tone, hint: reason, loading: state == .sending).frame(width: Space.scaled(72), alignment: .leading)
            Text(message.text.replacingOccurrences(of: "\n", with: " ")).textStyle(.small).foregroundStyle(P.text).lineLimit(1).truncationMode(.tail).help(message.text)
            if let attachments = message.attachments, !attachments.isEmpty { QueueAttachments(items: attachments) }
            Spacer(minLength: Space.x4)
            let failure = state == .attention || state == .kept ? message.error : nil
            if failure == nil || state == .kept {
                Text(reason).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.tail).layoutPriority(-1)
                    .help(message.error?.sentence(reason) ?? reason)
            }
            if let failure {
                AButton(state == .kept ? "Details" : reason, kind: .quiet, size: .sm, help: failure.sentence("Queued input needs attention")) {
                    chat.queueFailure = Envelope(ok: false, error: failure)
                    chat.queueCommand = ["queue", "ls", chat.requestTarget(target, store: store)]
                }
            }
            HStack(spacing: Space.x2) {
                if message.status == "pending" {
                    AIconButton("pencil", size: .sm, help: "Edit queued message") {
                        chat.editingMessage = message; chat.queueEditText = message.text; chat.queueEditRevision = snapshot.revision
                    }.disabled(!current)
                    AIconButton("arrow.up", size: .sm, help: "Move queued message earlier") { move(message, by: -1) }
                        .disabled(pending.first?.id == message.id || !current)
                    AIconButton("arrow.down", size: .sm, help: "Move queued message later") { move(message, by: 1) }
                        .disabled(pending.last?.id == message.id || !current)
                    AIconButton("xmark", size: .sm, help: "Remove queued message") {
                        chat.changeQueue("cancel", message: message, target: target, store: store)
                    }
                } else if message.status == "delivery_unknown" {
                    AButton("Dismiss", kind: .quiet, size: .sm, help: "Remove this entry without sending it again") {
                        chat.changeQueue("cancel", message: message, target: target, store: store)
                    }
                }
            }
        }.padding(.horizontal, Space.x8).frame(height: rowHeight)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Queued message \(index + 1) of \(visible.count), \(reason)")
        .disabled(chat.queueBusy)
    }
    private func move(_ message: QueuedMessage, by delta: Int) {
        var ids = pending.map(\.id)
        guard let index = ids.firstIndex(of: message.id), ids.indices.contains(index + delta) else { return }
        ids.swapAt(index, index + delta)
        chat.changeQueue("reorder", order: ids, target: target, store: store)
    }
}

private extension QueuedMessage.QueueState {
    var label: String {
        switch self {
        case .queued: "Queued"
        case .sending: "Sending"
        case .uncertain: "Uncertain"
        case .placed: "Placed"
        case .kept: "Kept"
        case .attention: "Attention"
        case .other: "Unknown"
        }
    }
    var tone: Tone {
        switch self {
        case .sending: .info
        case .uncertain, .attention: .warn
        case .placed: .ok
        case .queued, .kept, .other: .neutral
        }
    }
}
