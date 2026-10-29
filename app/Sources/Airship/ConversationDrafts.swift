import Foundation

/// Local UI state, scoped by host and unit. Session changes advance the identity without
/// discarding an unsent draft. Mock stores never read or write durable preferences.
@MainActor final class ConversationDrafts {
    struct Draft: Codable {
        var text = ""
        var session: String?
        var slashSelection = 0
        var slashDismissed: String?
        var failure: Envelope?
        var command: [String] = []
        var deliveredIDs: [String]? = nil
        var attachments: [DraftAttachment]? = nil
        var attachmentFailure: Envelope? = nil
        var attachmentCommand: [String]? = nil
    }
    private let defaults: UserDefaults
    init(defaults: UserDefaults = .standard) { self.defaults = defaults }
    private var values: [String: Draft] = [:]
    private var durable = false
    func configure(durable: Bool) {
        guard self.durable != durable else { return }
        self.durable = durable
        if durable, let data = defaults.data(forKey: "conversationDrafts.v1"),
           let saved = try? JSONDecoder().decode([String: Draft].self, from: data) { values = saved }
    }
    func get(_ key: String) -> Draft { values[key] ?? Draft() }
    func put(_ value: Draft, key: String) {
        values[key] = value
        if durable, let data = try? JSONEncoder().encode(values) { defaults.set(data, forKey: "conversationDrafts.v1") }
    }
}
