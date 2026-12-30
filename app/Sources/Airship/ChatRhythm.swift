import SwiftUI

struct UserBubble<Attachments: View>: View {
    let text: String
    var query = ""
    var active: FeedMatch?
    @ViewBuilder let attachments: () -> Attachments

    var body: some View {
        HStack {
            Spacer(minLength: 64)
            VStack(alignment: .leading, spacing: 6) {
                if !text.isEmpty { MessageText(content: .attributed(MessageRender.plain(text)), query: query, active: active, hugs: true) }
                attachments()
            }.padding(.horizontal, 14).padding(.vertical, 10)
                .background(P.inset, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
    }
}

struct PendingInputRow: View {
    let text: String
    let attachments: [String]
    let label: String
    var edit: (() -> Void)?
    var remove: (() -> Void)?
    var body: some View {
        VStack(alignment: .trailing, spacing: Space.x6) {
            UserBubble(text: text) {
                if !attachments.isEmpty {
                    Text(attachments.joined(separator: ", ")).textStyle(.caption).foregroundStyle(P.text3).lineLimit(2)
                }
            }
            HStack(spacing: Space.x4) {
                Text(label).textStyle(.caption).foregroundStyle(P.text3)
                if let edit { AIconButton("pencil", size: .sm, help: "Edit queued message", action: edit) }
                if let remove { AIconButton("xmark", size: .sm, help: "Remove queued message", action: remove) }
            }.frame(minHeight: Space.scaled(24))
        }
    }
}

struct PendingMessage: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    let unit: Unit?
    let chat: ChatSession
    let input: ConversationInput
    let queue: QueueProjection

    var body: some View {
        VStack(alignment: .trailing, spacing: 6) {
            let inline = queue.inline.flatMap { input.matches($0) ? $0 : nil }
            let pending = inline?.status == "pending" && !input.fenced ? inline : nil
            let label = queueLabel(inline)
            let revision = queue.revision
            PendingInputRow(text: input.queuedText ?? input.text, attachments: input.attachments.map(\.name), label: label,
                            edit: pending.map { message in {
                                chat.beginQueueEdit(message, revision: revision)
                            } }, remove: pending.map { message in {
                                chat.changeQueue("cancel", message: message, target: term, store: store)
                            } })
                .disabled(chat.queueBusy || !store.canCompose(term) || !store.canSend(term))
            if let failure = input.failure {
                let args = input.fenced ? chat.inspectionArguments(for: input, target: term, store: store)
                    : input.id == chat.inputs.last?.id ? chat.failedSendCommand : input.command
                ErrorBlock(message: failure.sentence("Message was not sent"), hint: failure.sendHint(uncertain: input.fenced), command: "airship " + Shell.join(CLIArgs.full(args, host: term.host)))
            }
            if input.canRecoverDraft {
                HStack {
                    if !input.text.isEmpty {
                        AButton("Copy text", kind: .quiet, size: .sm) { copyText(input.text) }
                    }
                    if !input.attachments.isEmpty {
                        AButton("Copy paths", kind: .quiet, size: .sm) { copyText(Shell.join(input.attachments.map(\.path))) }
                    }
                    let canRestore = chat.canRestoreInput(input, target: term, store: store)
                    AButton("Restore draft", kind: .quiet, size: .sm, help: "Restore this input to an empty composer in its original conversation") {
                        chat.restoreInput(input, target: term, store: store)
                    }.disabled(!canRestore)
                }
            }
            if inline == nil && input.fenced && input.phase != .submitting {
                HStack {
                    AButton("Check delivery", kind: .quiet, size: .sm, loading: chat.inspecting) {
                        Task { await chat.inspectInput(input, target: term, store: store) }
                    }.disabled(chat.inspecting)
                    AButton("Check Terminal", kind: .link, size: .sm) { store.terminalModes[term.id] = true }
                }
            }
        }
    }

    private func queueLabel(_ inline: QueuedMessage?) -> String {
        guard let inline else {
            return input.phase == .queued ? chat.inputLabel(input) + " · unconfirmed in queue" : chat.inputLabel(input)
        }
        if input.fenced { return chat.inputLabel(input) }
        let reason = inline.waitReason(unit: unit, ahead: 0, current: true, available: store.canSend(term))
        return inline.status == "pending" ? "Waiting · " + reason : reason
    }
}
