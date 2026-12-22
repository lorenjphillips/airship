import Foundation

struct ConversationBinding: Codable, Equatable {
    var unitID: String?
    var launchID: String?
    var revision: UInt64?

    var identity: String { [unitID ?? "", launchID ?? "", revision.map(String.init) ?? ""].joined(separator: "|") }
    var sendArguments: [String] {
        guard unitID != nil else { return [] }
        return (launchID.map { ["--launch-id", $0] } ?? []) + (revision.map { ["--conversation-revision", String($0)] } ?? [])
    }
    func sameConversation(as other: Self) -> Bool { unitID == other.unitID && revision == other.revision }
    func isEarlierConversation(than other: Self) -> Bool {
        guard let unitID, unitID == other.unitID, let revision, let current = other.revision else { return false }
        return revision < current
    }
    func blocksInput(_ message: QueuedMessage) -> Bool {
        message.status == "delivering" && !Self(unitID: unitID, revision: message.conversation_revision).isEarlierConversation(than: self)
    }
}

extension Unit {
    var queueOmitted: Bool { queue == nil && fields_omitted?.contains("queue") == true }
}

struct MessageQueue: Codable, Equatable {
    var unit: String?
    var revision: Int? = 0
    var messages: [QueuedMessage]? = []

    func belongs(to name: String) -> Bool { unit == nil || unit == name }
}
