import SwiftUI

/// The feed owns delivery state; the transcript owns user messages, so queued sends
/// never create a second optimistic copy of a transcript event.
struct ChatQueue: View {
    @Environment(AirshipStore.self) private var store
    let target: TermTarget
    let unit: Unit?
    @Bindable var chat: ChatSession
    private var snapshot: MessageQueue { chat.queue(unit) }
    private var pending: [QueuedMessage] { (snapshot.messages ?? []).filter { $0.status != "delivered" } }
    private var visible: [QueuedMessage] {
        (snapshot.messages ?? []).filter { message in
            guard !message.id.isEmpty else { return false }
            if message.status != "delivered" { return true }
            if chat.deliveredQueueIDs.contains(message.id) { return false }
            if let session = message.session_id, let current = unit?.session_id, session != current { return false }
            // Native transcript arrivals own the feed row. Retain Delivered until it arrives.
            return !chat.history.items.contains { $0.event.kind == "user" && $0.event.text == message.text && ($0.event.ts ?? message.delivered_at ?? message.created ?? 0) >= (message.created ?? 0) }
        }
    }
    var body: some View {
        if !visible.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    Text("Queue · \(pending.count)").textStyle(.captionMedium).foregroundStyle(P.text2).monospacedDigit().help("Messages are sent at the next ready point. Tab reaches Edit, Earlier, Later and Remove; Space activates a control.")
                    Spacer()
                    Text(visible.count > 4 ? "Scroll for \(visible.count - 4) more" : "Sent when ready").textStyle(.caption).foregroundStyle(P.text3)
                }.padding(.horizontal, 8).padding(.top, 6)
                ScrollView {
                    VStack(spacing: 0) {
                        ForEach(visible) { message in
                            HStack(spacing: 4) {
                                Text(message.text.replacingOccurrences(of: "\n", with: " ")).textStyle(.small).foregroundStyle(P.text2).lineLimit(1).help(message.text)
                                if let attachments = message.attachments, !attachments.isEmpty {
                                    QueueAttachments(items: attachments)
                                }
                                Spacer(minLength: 4)
                                if let failure = message.error, failure.code?.hasPrefix("attachment") == true {
                                    AButton("Needs file", kind: .quiet, size: .sm, help: failure.message ?? "Attachment unavailable") {
                                        chat.queueFailure = Envelope(ok: false, error: failure)
                                        chat.queueCommand = ["queue", "ls", target.target]
                                    }
                                } else { Text(label(message.status)).textStyle(.caption).foregroundStyle(P.text3) }
                                if message.status == "pending" {
                                    AIconButton("pencil", size: .sm, help: "Edit queued message") {
                                        chat.editingMessage = message; chat.queueEditText = message.text; chat.queueEditRevision = snapshot.revision
                                    }
                                    AIconButton("arrow.up", size: .sm, help: "Move queued message earlier") { move(message, by: -1) }
                                        .disabled(pending.first?.id == message.id)
                                    AIconButton("arrow.down", size: .sm, help: "Move queued message later") { move(message, by: 1) }
                                        .disabled(pending.last?.id == message.id)
                                    AIconButton("xmark", size: .sm, help: "Remove queued message") {
                                        chat.changeQueue("cancel", message: message, target: target, store: store)
                                    }
                                } else if message.status == "delivery_unknown" {
                                    AButton("Check delivery", kind: .quiet, size: .sm) { Task { await chat.inspectQueue(target, store: store) } }
                                    AButton("Open Terminal", kind: .link, size: .sm) { store.terminalModes[target.id] = true }
                                }
                            }.padding(.horizontal, 6).frame(height: 28)
                            .accessibilityElement(children: .contain)
                            .accessibilityLabel("Queued message \((visible.firstIndex(where: { $0.id == message.id }) ?? 0) + 1) of \(visible.count)")
                            .disabled(chat.queueBusy)
                        }
                    }
                }.frame(height: min(CGFloat(visible.count) * 28, 112))
                if let message = chat.editingMessage {
                    VStack(alignment: .leading, spacing: 4) {
                        ATextArea(text: $chat.queueEditText, placeholder: "Message").frame(height: 60)
                        HStack {
                            Spacer()
                            AButton("Cancel", kind: .quiet, size: .sm) { chat.editingMessage = nil }
                            AButton("Save", kind: .secondary, size: .sm) {
                                chat.changeQueue("edit", message: message, revision: chat.queueEditRevision, target: target, store: store)
                            }.disabled(chat.queueBusy || !(snapshot.messages ?? []).contains { $0.id == message.id && $0.status == "pending" } || chat.queueEditText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }
                    }.padding(6)
                }
            }.padding(.bottom, 4).background(P.surface, in: RoundedRectangle(cornerRadius: 8)).stroked(P.border, radius: 8)
        }
    }
    private func label(_ status: String) -> String {
        switch status { case "delivered": return "Delivered"; case "delivering": return "Sending…"; case "delivery_unknown": return "Check Terminal"; case "pending": return "Pending"; default: return "Unavailable" }
    }
    private func move(_ message: QueuedMessage, by delta: Int) {
        var ids = pending.map(\.id)
        guard let index = ids.firstIndex(of: message.id), ids.indices.contains(index + delta) else { return }
        ids.swapAt(index, index + delta)
        chat.changeQueue("reorder", order: ids, target: target, store: store)
    }
}
