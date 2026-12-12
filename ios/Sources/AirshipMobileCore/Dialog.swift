import Foundation

struct DialogPrompt: Codable, Sendable {
    let kind, source, fingerprint, text: String
    let options: [String]
}

struct DialogPage: Codable, Sendable {
    let unit_id: String
    let blocked: DialogPrompt?
    let screen_tail: String?
    let choices: [Int]

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        unit_id = try fields.decode(String.self, forKey: .unit_id)
        blocked = try fields.decode(DialogPrompt?.self, forKey: .blocked)
        screen_tail = try fields.decode(String?.self, forKey: .screen_tail)
        choices = try fields.decode([Int].self, forKey: .choices)
    }

    func valid(for target: UnitReference) -> Bool {
        guard target.unitID == unit_id else { return false }
        guard let prompt = blocked else { return choices.isEmpty }
        return ["permission", "question"].contains(prompt.kind) && prompt.source == "screen"
            && prompt.fingerprint.utf8.count == 40 && prompt.fingerprint.allSatisfy { "0123456789abcdef".contains($0) }
            && !prompt.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && (screen_tail?.unicodeScalars.count ?? 0) <= 4000
            && (1...32).contains(prompt.options.count) && (1...prompt.options.count).contains(choices.count)
            && choices.count == Set(choices).count && choices.allSatisfy { (1...prompt.options.count).contains($0) }
            && prompt.options.allSatisfy { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    }
}

struct DialogReceipt: Codable, Sendable {
    let unit_id, fingerprint, result: String
    let chose: Int
    let cleared: Bool
}

public struct DialogOption: Identifiable, Equatable, Sendable {
    public let id = UUID()
    public let index: Int
    public let label: String
    public let allowed: Bool
}

public struct DialogReview: Sendable {
    public let owner: UUID
    let conversation: ConversationReference
    let blocker: Blocked
    public let canReply: Bool
    fileprivate var prompt: DialogPrompt?
    public fileprivate(set) var context: String?
    public fileprivate(set) var options: [DialogOption] = []
    public fileprivate(set) var selection: DialogOption?
    public fileprivate(set) var changed = false
    public fileprivate(set) var notice: String?
    public var target: UnitReference { conversation.target }
    public var text: String? { prompt?.text }
    public var permission: Bool { prompt?.kind == "permission" }
}

extension MobileStore {
    public func canReviewDialog(_ target: UnitReference) -> Bool {
        guard let id = target.unitID, id.hasPrefix("u-"), id.utf8.count == 34,
              id.dropFirst(2).allSatisfy({ "0123456789abcdef".contains($0) }),
              let status = unit(target), status.readOnlyReason == nil, let blocker = status.blocked,
              blocker.source == nil || blocker.source == "screen",
              ["permission", "question"].contains(blocker.kind ?? "") else { return false }
        return availability(of: .dialogRead, on: target.host) == .available
    }

    public func dismissDialog() {
        guard let target = dialog?.target else { return }
        reads.cancel(host: target.host, kind: .dialog, request: .dialog(target))
        dialog = nil
    }

    func reconcileDialog() {
        guard let review = dialog else { return }
        let target = review.target
        guard canReviewDialog(target), conversation(for: target) == review.conversation,
              let blocker = unit(target)?.blocked else {
            dismissDialog()
            return
        }
        let promptChanged: Bool
        if let prompt = review.prompt {
            promptChanged = blocker.fingerprint.map { $0 != prompt.fingerprint } ?? false
        } else {
            promptChanged = blocker != review.blocker
        }
        if promptChanged || review.canReply != capabilities.contains(.dialogReply) {
            dismissDialog()
            reviewDialog(target, owner: review.owner)
            dialog?.changed = true
        }
    }

    public func reviewDialog(_ target: UnitReference, owner: UUID) {
        guard let conversation = conversation(for: target), isSelected(conversation, owner: owner),
              canReviewDialog(target), let blocker = unit(target)?.blocked, let client,
              maySubmit(.dialog(target)) else { return }
        dismissDialog()
        dialog = DialogReview(owner: owner, conversation: conversation, blocker: blocker,
                              canReply: capabilities.contains(.dialogReply))
        let ticket = reads.start(host: target.host, kind: .dialog, request: .dialog(target), scheduled: true) { [weak self] in
            do {
                let result = try await client.request(.dialog(target))
                guard let self, !Task.isCancelled, self.dialog?.owner == owner else { return }
                guard result.partial == nil, result.value.valid(for: target) else {
                    throw MobileError(.invalidResponse, "Invalid dialog response.")
                }
                guard let prompt = result.value.blocked else {
                    self.dialog?.notice = "This dialog has closed."
                    return
                }
                self.dialog?.prompt = prompt
                self.dialog?.context = result.value.screen_tail
                self.dialog?.options = prompt.options.enumerated().map { offset, label in
                    DialogOption(index: offset + 1, label: label, allowed: result.value.choices.contains(offset + 1))
                }
            } catch {
                guard let self, !Task.isCancelled, self.dialog?.owner == owner else { return }
                if (error as? MobileError)?.code == "dialog_unanswerable" {
                    self.dialog?.notice = "Answer this dialog on the computer. \(blocker.guidance)"
                } else {
                    self.dialog?.notice = "Dialog unavailable. Tap Refresh dialog to try again."
                }
            }
        }
        if ticket == nil { dialog?.notice = "Other reads are in progress. Refresh again shortly." }
    }

    public func selectDialogOption(_ option: DialogOption) {
        guard let review = dialog, review.canReply, option.allowed, review.options.contains(option),
              maySubmit(.dialog(review.target)) else { return }
        dialog?.selection = option
    }

    public func confirmDialogOption(_ option: DialogOption) async {
        guard !Task.isCancelled, let review = dialog, review.selection == option, let prompt = review.prompt,
              isSelected(review.conversation, owner: review.owner), canReviewDialog(review.target),
              capabilities.contains(.dialogReply), maySubmit(.dialog(review.target)) else { return }
        let target = review.target
        let key = WriteKey.dialog(target)
        let ticket = generation
        dialog?.selection = nil
        let success = await write(key) { client in
            let receipt = try await client.request(.reply(target, prompt: prompt, index: option.index)).value
            guard receipt.unit_id == target.unitID, receipt.fingerprint == prompt.fingerprint,
                  receipt.chose == option.index, receipt.result == "chosen", receipt.cleared else {
                throw MobileError.uncertain
            }
            return "Choice confirmed"
        }
        guard generation == ticket else { return }
        if dialog?.owner == review.owner {
            if !Task.isCancelled, case .failed(let issue) = writeStates[key],
               ["dialog_changed", "dialog_closed"].contains(issue.code ?? "") {
                reviewDialog(target, owner: review.owner)
                dialog?.changed = true
            } else {
                dismissDialog()
            }
        }
        if success { await refresh() }
    }
}
