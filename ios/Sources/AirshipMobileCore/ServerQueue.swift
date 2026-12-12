import Foundation

struct QueueSnapshot: Codable, Equatable, Sendable {
    struct Message: Codable, Equatable, Sendable {
        struct Attachment: Codable, Equatable, Sendable {}
        var id: String?
        var text: String?
        var status: String?
        var conversation_revision: UInt64?
        var attachments: [Attachment]?
        var draft: Bool?
    }

    var unit: String?
    var host: String?
    var revision: UInt64?
    var messages: [Message]

    var pending: [Message] { messages.filter { $0.status == "pending" } }

    func valid(for target: UnitReference) -> Bool {
        let ids = messages.compactMap(\.id)
        return target.matchesResponse(unit: unit, host: host, allowName: true)
            && revision != nil && messages.count <= 60 && ids.count == messages.count
            && Set(ids).count == ids.count
            && ids.allSatisfy { $0.range(of: "^[A-Za-z0-9][A-Za-z0-9_-]{0,63}\\z", options: .regularExpression) != nil }
            && messages.allSatisfy { $0.text != nil && ["pending", "delivering", "delivered", "delivery_unknown"].contains($0.status) }
    }
}

public enum QueueAction: Equatable, Sendable {
    case edit(String), earlier, later, cancel
}

public struct QueueRow: Identifiable, Sendable {
    public let id: String
    public let index: Int
    let generation: UUID
    let conversation: ConversationReference
    let snapshot: QueueSnapshot
    let writable: Bool

    private var message: QueueSnapshot.Message { snapshot.messages[index] }
    public var text: String { message.text ?? "" }
    public var hasAttachments: Bool { message.attachments?.isEmpty == false }
    public var uncertain: Bool { message.status == "delivery_unknown" }
    private var current: Bool { message.conversation_revision == conversation.revision }
    private var pending: Bool { message.status == "pending" }
    public var label: String {
        if uncertain { return "Delivery uncertain · Check output before dismissing" }
        switch message.status {
        case "pending" where !current && message.conversation_revision != nil: return "Kept from a previous conversation"
        case "pending": return "Pending"
        case "delivering": return "Delivering"
        case "delivered": return message.draft == true ? "Placed in Terminal" : "Delivered"
        default: return "Unknown status"
        }
    }

    public var canEdit: Bool {
        writable && pending && current && message.attachments?.isEmpty == true && message.draft != true
    }
    public var canRemove: Bool { writable && (pending || uncertain) }
    public var canMoveEarlier: Bool { order(-1) != nil }
    public var canMoveLater: Bool { order(1) != nil }

    private func order(_ offset: Int) -> [String]? {
        guard writable, current, pending, !snapshot.messages.contains(where: { $0.status == "delivering" }) else { return nil }
        let rows = snapshot.pending
        var ids = rows.compactMap(\.id)
        let indices = rows.indices.filter { rows[$0].conversation_revision == conversation.revision }
        guard ids.count <= 20, let index = indices.firstIndex(where: { ids[$0] == message.id }),
              indices.indices.contains(index + offset) else { return nil }
        ids.swapAt(indices[index], indices[index + offset])
        return ids
    }

    func request(_ action: QueueAction, confirmed: Bool) throws -> CompanionRequest<QueueSnapshot>? {
        guard let revision = snapshot.revision, let id = message.id else { return nil }
        let target = conversation.target
        switch action {
        case .edit(let text):
            guard canEdit, !text.utf8.elementsEqual(self.text.utf8) else { return nil }
            return try .edit(target, revision, id, text)
        case .cancel:
            guard canRemove, confirmed else { return nil }
            return try .cancel(target, revision, id)
        case .earlier, .later:
            guard let ids = order(action == .earlier ? -1 : 1) else { return nil }
            return try .reorder(target, revision, ids)
        }
    }

    func accepts(_ result: QueueSnapshot, action: QueueAction) -> Bool {
        guard result.valid(for: conversation.target), let revision = snapshot.revision,
              let next = result.revision, next > revision else { return false }
        let row = result.messages.first { $0.id == message.id }
        switch action {
        case .edit(let text): return row?.text?.utf8.elementsEqual(text.utf8) == true
        case .cancel: return row == nil
        case .earlier: return result.pending.compactMap(\.id) == order(-1)
        case .later: return result.pending.compactMap(\.id) == order(1)
        }
    }
}

extension MobileStore {
    public func queue(for target: UnitReference) -> [QueueRow] {
        guard let conversation = conversation(for: target), let snapshot = unit(target)?.queue else { return [] }
        let writable = canChangeQueue(conversation) && snapshot.valid(for: conversation.target)
        let messages = snapshot.messages.prefix(60)
        let ids = Set(messages.compactMap(\.id))
        return messages.indices.map { index in
            let identity = ids.count == messages.count ? messages[index].id : nil
            return QueueRow(id: identity ?? "#\(index)", index: index, generation: generation,
                            conversation: conversation, snapshot: snapshot, writable: writable)
        }
    }

    @discardableResult
    public func changeQueue(_ row: QueueRow, _ action: QueueAction, confirmed: Bool = false) async -> Bool {
        let target = row.conversation.target
        let key = WriteKey.queue(target)
        guard generation == row.generation, !Task.isCancelled else { return false }
        guard isCurrent(row) else {
            if maySubmit(key) {
                reportChange(key, "Queue changed. Review the current queue and try again.")
            }
            return false
        }
        guard canChangeQueue(row.conversation),
              let request = try? row.request(action, confirmed: confirmed) else { return false }
        let success = await write(key, text: nil) { client in
            let result = try await client.request(request)
            guard row.accepts(result.value, action: action) else { throw MobileError.uncertain }
            return "Queue updated"
        }
        guard generation == row.generation else { return false }
        mutationRefreshPending = true
        await refresh()
        return success
    }

    public func isCurrent(_ row: QueueRow) -> Bool {
        let target = row.conversation.target
        return generation == row.generation && conversation(for: target) == row.conversation
            && unit(target)?.queue == row.snapshot
    }

    private func canChangeQueue(_ conversation: ConversationReference) -> Bool {
        availability(of: .queueWrite, on: conversation.target.host) == .available
            && maySubmit(.queue(conversation.target)) && !mutationRefreshPending && conversation.supportsGuard
            && composerMode(for: conversation) == .editable
    }

    public func canSave(_ row: QueueRow, text: String) -> Bool {
        isCurrent(row) && canChangeQueue(row.conversation)
            && (try? row.request(.edit(text), confirmed: false)) != nil
    }
}
