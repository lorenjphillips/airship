import Foundation

struct Activity { init?(rawValue: String) { return nil }; var title: String { "" } }

@main struct DraftHarness {
    @MainActor static func main() throws {
        let name = "airship-draft-tests-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: name)!
        defer { defaults.removePersistentDomain(forName: name) }
        let first = ConversationDrafts(defaults: defaults)
        first.configure(durable: true)
        let failure = Envelope.local("busy", "Still working", hint: "Retry the send")
        let a = ConversationDrafts.Draft(text: "/review docs/", session: "session-a", slashSelection: 3,
                                         slashDismissed: "/review docs/", failure: failure, command: ["send", "worker", "--text", "/review docs/"], deliveredIDs: ["delivered-message"])
        first.put(a, key: "studio|worker")
        first.put(.init(text: "Other host", session: "session-b"), key: "box-a|worker")
        first.put(.init(text: "Other unit"), key: "studio|other")
        let relaunched = ConversationDrafts(defaults: defaults)
        relaunched.configure(durable: true)
        precondition(relaunched.get("studio|worker").text == a.text)
        precondition(relaunched.get("studio|worker").slashSelection == 3)
        precondition(relaunched.get("studio|worker").slashDismissed == a.slashDismissed)
        precondition(relaunched.get("studio|worker").failure == failure)
        precondition(relaunched.get("studio|worker").command == a.command)
        precondition(relaunched.get("studio|worker").deliveredIDs == ["delivered-message"])
        var refreshed = relaunched.get("studio|worker"); refreshed.session = "new-session"
        relaunched.put(refreshed, key: "studio|worker")
        precondition(relaunched.get("studio|worker").text == a.text)
        relaunched.put(.init(), key: "studio|worker")
        precondition(relaunched.get("box-a|worker").text == "Other host")
        precondition(relaunched.get("studio|other").text == "Other unit")
        let mock = ConversationDrafts(defaults: defaults)
        mock.configure(durable: false)
        precondition(mock.get("box-a|worker").text.isEmpty)
        mock.put(.init(text: "Synthetic"), key: "box-a|worker")
        let returning = ConversationDrafts(defaults: defaults); returning.configure(durable: true)
        precondition(returning.get("box-a|worker").text == "Other host")
        let missing = try JSONDecoder().decode(MessageQueue.self, from: Data(#"{"messages":[{"id":"x","extra":true},{"text":44}]}"#.utf8))
        precondition(missing.messages?.first?.id == "x")
        precondition(missing.messages?.last?.id == "")
        let delivered = QueuedMessage(id: "first", text: "Same prompt", status: "delivered", created: 1, delivered_at: 3)
        let repeated = QueuedMessage(id: "second", text: "Same prompt", status: "delivered", created: 4, delivered_at: 6)
        let pending = QueuedMessage(id: "pending", text: "Same prompt", status: "pending", created: 1)
        let queue = MessageQueue(revision: 3, messages: [delivered, repeated, pending])
        let seen = queue.acknowledgedIDs(known: [], userMessages: [("Same prompt", 2)], oldest: 1)
        precondition(seen == ["first"])
        precondition(queue.acknowledgedIDs(known: seen, userMessages: [], oldest: nil) == seen)
        precondition(queue.acknowledgedIDs(known: seen, userMessages: [], oldest: 10) == ["first", "second"])
        precondition(queue.acknowledgedIDs(known: [], userMessages: [("Different", 2)], oldest: 1).isEmpty)
        precondition(MessageQueue().acknowledgedIDs(known: seen, userMessages: [], oldest: nil) == seen)
        precondition(MessageQueue(messages: [pending]).acknowledgedIDs(known: seen, userMessages: [], oldest: nil).isEmpty)
        precondition(queue.acknowledgedIDs(known: [], userMessages: [("Same prompt", nil)], oldest: nil) == ["first", "second"])
        let file = DraftAttachment(path: "/example/notes.md", name: "notes.md", size: 24, kind: "file", thumbnail: Data([1, 2]), lineStart: 2, lineEnd: 4)
        let files = ConversationDrafts.Draft(text: "Read", attachments: [file], attachmentFailure: failure, attachmentCommand: ["send", "worker", "--attach", file.path])
        relaunched.put(files, key: "studio|worker")
        let filesRelaunched = ConversationDrafts(defaults: defaults); filesRelaunched.configure(durable: true)
        precondition(filesRelaunched.get("studio|worker").attachments == [file])
        precondition(filesRelaunched.get("studio|worker").attachmentFailure == failure)
        precondition(filesRelaunched.get("studio|worker").attachmentCommand == files.attachmentCommand)
        precondition(file.arguments == ["--attach-range", "/example/notes.md:2:4"])
        precondition(DraftAttachment(path: "/example/a b.png", name: "a b.png", size: 1, kind: "image").arguments == ["--attach", "/example/a b.png"])
        let descriptors = try JSONDecoder().decode(MessageQueue.self, from: Data(#"{"messages":[{"id":"files","attachments":[{"name":"notes.md","host_path":"/host/notes.md","size":24,"kind":"file","extra":true}]}]}"#.utf8))
        precondition(descriptors.messages?.first?.attachments?.first?.name == "notes.md")
        let sparse = try JSONDecoder().decode(ChatAttachment.self, from: Data("{}".utf8))
        precondition(sparse.name == nil && sparse.size == nil)
        print("27 draft, attachment, delivery acknowledgement, paging and tolerance checks passed")
    }
}
