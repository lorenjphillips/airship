import SwiftUI

struct ChatQueue: View {
    @Environment(AirshipStore.self) private var store
    let target: TermTarget
    let unit: Unit?
    @Bindable var chat: ChatSession
    private var snapshot: MessageQueue { chat.queue(unit) }
    private var pending: [QueuedMessage] { (snapshot.messages ?? []).filter { $0.status == "pending" } }
    private var visible: [QueuedMessage] { chat.visibleQueueMessages(unit) }
    var body: some View {
        if !visible.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    Text("Queue · \(visible.filter { $0.status != "delivered" }.count)").textStyle(.captionMedium).foregroundStyle(P.text2).monospacedDigit().help("Messages are sent at the next ready point. Tab reaches Edit, Earlier, Later and Remove; Space activates a control.")
                    Spacer()
                    Text(visible.count > 4 ? "Scroll for \(visible.count - 4) more" : visible.contains(where: { !chat.isCurrentConversation($0) }) ? "Previous input preserved" : visible.contains(where: { $0.draft == true && $0.status == "delivered" }) ? "Placed in Terminal" : visible.contains(where: { $0.status == "pending" }) ? "Sent when ready" : visible.contains(where: { $0.status == "delivering" }) ? "Sending…" : "Not sent again").textStyle(.caption).foregroundStyle(P.text3)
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
                                if message.status == "delivery_unknown" {
                                    Text("Delivery uncertain").textStyle(.caption).foregroundStyle(P.text3).help(message.error?.message ?? "Delivery has not been confirmed. You can continue sending messages.")
                                } else if let failure = message.error {
                                    if !chat.isCurrentConversation(message) { Text("Previous conversation").textStyle(.caption).foregroundStyle(P.text3) }
                                    AButton(failure.code?.hasPrefix("attachment") == true ? "Needs file" : "Needs attention", kind: .quiet, size: .sm, help: failure.message ?? "Queued input needs attention") {
                                        chat.queueFailure = Envelope(ok: false, error: failure)
                                        chat.queueCommand = ["queue", "ls", chat.requestTarget(target, store: store)]
                                    }
                                } else { Text(chat.isCurrentConversation(message) ? message.deliveryLabel : "Previous conversation · " + (message.status == "pending" ? "Preserved" : message.deliveryLabel)).textStyle(.caption).foregroundStyle(P.text3) }
                                if message.status == "pending" {
                                    AIconButton("pencil", size: .sm, help: "Edit queued message") {
                                        chat.editingMessage = message; chat.queueEditText = message.text; chat.queueEditRevision = snapshot.revision
                                    }.disabled(!chat.isCurrentConversation(message))
                                    AIconButton("arrow.up", size: .sm, help: "Move queued message earlier") { move(message, by: -1) }
                                        .disabled(pending.first?.id == message.id || !chat.isCurrentConversation(message))
                                    AIconButton("arrow.down", size: .sm, help: "Move queued message later") { move(message, by: 1) }
                                        .disabled(pending.last?.id == message.id || !chat.isCurrentConversation(message))
                                    AIconButton("xmark", size: .sm, help: "Remove queued message") {
                                        chat.changeQueue("cancel", message: message, target: target, store: store)
                                    }
                                } else if message.status == "delivery_unknown" {
                                    AButton("Dismiss", kind: .quiet, size: .sm, help: "Remove this entry without sending it again") {
                                        chat.changeQueue("cancel", message: message, target: target, store: store)
                                    }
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
    private func move(_ message: QueuedMessage, by delta: Int) {
        var ids = pending.map(\.id)
        guard let index = ids.firstIndex(of: message.id), ids.indices.contains(index + delta) else { return }
        ids.swapAt(index, index + delta)
        chat.changeQueue("reorder", order: ids, target: target, store: store)
    }
}
