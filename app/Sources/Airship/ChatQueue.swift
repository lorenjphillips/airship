import SwiftUI

struct ChatQueue: View {
    @Environment(AirshipStore.self) private var store
    let target: TermTarget
    let unit: Unit?
    @Bindable var chat: ChatSession
    private var available: Bool { store.canSend(target) }
    private var editable: Bool { Self.canEdit(target, store: store) }
    @State private var refreshing = false
    @State private var overflows = false
    private var rowHeight: CGFloat { Space.scaled(30) }
    var body: some View {
        let visible = chat.visibleQueueMessages(unit)
        let inline = chat.inlineMessage(unit)
        if !visible.isEmpty || inline != nil || chat.editingMessage != nil || chat.inputs.contains(where: { !$0.settled && $0.phase == .queued }) {
            let hasUncertain = visible.contains { $0.status == "delivery_unknown" }
            let summary = QueueSummary(visible: visible, inline: inline, current: chat.isCurrentConversation)
            let snapshot = chat.queue(unit)
            let pending = (snapshot.messages ?? []).filter { $0.status == "pending" }
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: Space.x8) {
                    Text((available ? "Queue · " : "Saved queue · ") + summary.label).textStyle(.captionMedium).foregroundStyle(P.text2).monospacedDigit()
                        .fixedSize(horizontal: false, vertical: true)
                        .help("Waiting counts sends for this conversation. Tab reaches queue controls. Space activates a control.")
                    Spacer(minLength: 0)
                    if visible.count > 4 || (hasUncertain && overflows) {
                        Text(hasUncertain ? "Scroll for more" : "Scroll for \(visible.count - 4) more").textStyle(.caption).foregroundStyle(P.text3)
                    }
                    AButton("Refresh queue", kind: .quiet, size: .sm, loading: refreshing, help: "Check this session’s queue without sending anything") {
                        refreshing = true
                        Task {
                            defer { refreshing = false }
                            await Self.refresh(target, chat: chat, store: store)
                        }
                    }.fixedSize().disabled(refreshing || chat.queueBusy || chat.inspecting)
                }.padding(.horizontal, Space.x8).frame(minHeight: rowHeight)
                if !visible.isEmpty {
                    Hairline()
                    ScrollView {
                        VStack(spacing: 0) {
                            ForEach(Array(visible.enumerated()), id: \.element.id) { index, message in
                                row(message, index: index, total: visible.count, ahead: summary.ahead(of: message), pending: pending, revision: snapshot.revision)
                            }
                        }
                    }
                    .onScrollGeometryChange(for: Bool.self) { $0.contentSize.height > $0.containerSize.height + 1 } action: { _, value in overflows = value }
                    .frame(height: min(CGFloat(visible.count + (hasUncertain ? 2 : 0)), 4) * rowHeight)
                }
                if let message = chat.editingMessage {
                    let current = pending.contains { $0.id == message.id && chat.isCurrentConversation($0) }
                    Hairline()
                    VStack(alignment: .leading, spacing: Space.x4) {
                        ATextArea(text: $chat.queueEditText, placeholder: "Message").frame(height: Space.scaled(60)).disabled(chat.queueBusy)
                        HStack(spacing: Space.x4) {
                            Spacer()
                            AButton("Cancel", kind: .quiet, size: .sm) { chat.cancelQueueEdit() }.disabled(chat.queueBusy)
                            AButton("Save", kind: .secondary, size: .sm) {
                                chat.changeQueue("edit", message: message, revision: chat.queueEditRevision, target: target, store: store)
                            }.disabled(chat.queueBusy || !editable || !current || chat.queueEditText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }
                    }.padding(Space.x6)
                }
            }.background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r3)).stroked(P.border, radius: Radius.r3)
        }
    }
    static func canEdit(_ target: TermTarget, store: AirshipStore) -> Bool { store.canSend(target) && store.canCompose(target) }
    static func refresh(_ target: TermTarget, chat: ChatSession, store: AirshipStore) async {
        guard store.active, store.terminal?.id == target.id, store.chat === chat,
              chat.contextSession == nil, !chat.queueBusy, !chat.inspecting else { return }
        chat.queueBusy = true
        defer { chat.queueBusy = false }
        if chat.queueCommand == ["queue", "ls", chat.requestTarget(target, store: store)] { chat.queueFailure = nil }
        await chat.inspectQueue(target, store: store)
    }

    @ViewBuilder private func row(_ message: QueuedMessage, index: Int, total: Int, ahead: Int, pending: [QueuedMessage], revision: Int?) -> some View {
        let current = chat.isCurrentConversation(message)
        let state = message.queueState(current: current)
        let reason = message.waitReason(unit: unit, ahead: ahead, current: current, available: available)
        VStack(alignment: .leading, spacing: 0) {
            entry(message, state: state, current: current, reason: reason, pending: pending, revision: revision)
            if state == .uncertain {
                Text(reason).textStyle(.caption).foregroundStyle(P.text2)
                    .lineLimit(nil).fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, Space.x8).padding(.bottom, Space.x6)
                    .accessibilityHidden(true)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Queue entry \(index + 1) of \(total), \(state.label), \(reason)")
        .disabled(chat.queueBusy)
    }
    private func entry(_ message: QueuedMessage, state: QueuedMessage.QueueState, current: Bool, reason: String, pending: [QueuedMessage], revision: Int?) -> some View {
        HStack(spacing: Space.x8) {
            AChip(state.label, tone: state.tone, hint: reason, loading: state == .sending || state == .placing).frame(width: Space.scaled(72), alignment: .leading)
            Text(message.text.replacingOccurrences(of: "\n", with: " ")).textStyle(.small).foregroundStyle(P.text).lineLimit(1).truncationMode(.tail).help(message.text)
            if let attachments = message.attachments, !attachments.isEmpty { QueueAttachments(items: attachments) }
            Spacer(minLength: Space.x4)
            let failure = state == .attention || state == .kept ? message.error : nil
            if state != .uncertain {
                Text(reason).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.tail).layoutPriority(-1)
                    .help(message.error?.sentence(reason) ?? reason)
            }
            if let failure {
                AButton("Details", kind: .quiet, size: .sm, help: failure.sentence("Queued input needs attention")) {
                    chat.queueFailure = Envelope(ok: false, error: failure)
                    chat.queueCommand = ["queue", "ls", chat.requestTarget(target, store: store)]
                }.fixedSize()
            }
            HStack(spacing: Space.x2) {
                if message.status == "pending" {
                    AIconButton("pencil", size: .sm, help: "Edit queued message") {
                        chat.beginQueueEdit(message, revision: revision)
                    }.disabled(!current || chat.queueEditDirty)
                    AIconButton("arrow.up", size: .sm, help: "Move queued message earlier") { move(message, in: pending, by: -1, revision: revision) }
                        .disabled(pending.first?.id == message.id || !current)
                    AIconButton("arrow.down", size: .sm, help: "Move queued message later") { move(message, in: pending, by: 1, revision: revision) }
                        .disabled(pending.last?.id == message.id || !current)
                    AIconButton("xmark", size: .sm, help: "Remove queued message") {
                        chat.changeQueue("cancel", message: message, target: target, store: store)
                    }
                } else if message.status == "delivery_unknown" {
                    AButton("Dismiss from queue", kind: .quiet, size: .sm, help: QueuedMessage.dismissHelp) {
                        chat.changeQueue("cancel", message: message, target: target, store: store)
                    }.fixedSize()
                }
            }.disabled(!editable)
        }.padding(.horizontal, Space.x8).frame(height: rowHeight)
    }

    private func move(_ message: QueuedMessage, in pending: [QueuedMessage], by delta: Int, revision: Int?) {
        let original = pending.map(\.id)
        guard let index = original.firstIndex(of: message.id), original.indices.contains(index + delta) else { return }
        var order = original
        order.swapAt(index, index + delta)
        chat.changeQueue("reorder", order: order, originalOrder: original, revision: revision ?? 0, target: target, store: store)
    }
}

private extension QueuedMessage.QueueState {
    var label: String {
        switch self {
        case .queued: "Waiting"
        case .draft: "Draft"
        case .placing: "Placing"
        case .sending: "Sending"
        case .uncertain: "Uncertain"
        case .placed: "Placed"
        case .kept: "Held"
        case .attention: "Attention"
        case .other: "Unknown"
        }
    }
    var tone: Tone {
        switch self {
        case .sending, .placing: .info
        case .uncertain, .attention: .warn
        case .placed: .ok
        case .queued, .draft, .kept, .other: .neutral
        }
    }
}

struct ChatQueueFailure: View {
    let failure: Envelope
    let target: TermTarget
    let chat: ChatSession
    let store: AirshipStore

    var body: some View {
        ErrorBlock(message: failure.sentence("Could not change the queue"), hint: failure.error?.hint ?? "Reload the queue and try again.", command: "airship " + Shell.join(CLIArgs.full(chat.queueCommand, host: target.host)))
        AButton("Reload queue", kind: .quiet, size: .sm, loading: chat.queueBusy, help: "Read this session’s queue again without sending anything") {
            Task { await ChatQueue.refresh(target, chat: chat, store: store) }
        }.disabled(chat.queueBusy)
    }
}
