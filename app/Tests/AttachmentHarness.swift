import AppKit
import Foundation

@MainActor private final class AttachmentRunner: CLIRunner {
    nonisolated let path: String? = "/synthetic/airship"
    var calls: [[String]] = []
    var response = Envelope.success(.object(["result": .string("sent")]))
    var pending: CheckedContinuation<Envelope, Never>?
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args)
        if args.first == "send" { return await withCheckedContinuation { pending = $0 } }
        return .success()
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached process") }
}
@main struct AttachmentHarness {
    @MainActor static func main() async throws {
        _ = NSApplication.shared; NSApp.setActivationPolicy(.prohibited)
        let suite = "airship-attachments-" + UUID().uuidString
        let prefs = UserDefaults(suiteName: suite)!
        defer { prefs.removePersistentDomain(forName: suite) }
        let runner = AttachmentRunner()
        let store = AirshipStore(env: [:], runner: runner, preferences: prefs)
        store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "first", role: "agent", runtime: "stub", activity: "idle")])
        let chat = store.chat
        func finishSend(_ target: TermTarget) async {
            for _ in 0..<1000 where runner.pending == nil { await Task.yield() }
            precondition(runner.pending != nil, "Send never reached the injected CLI")
            runner.pending?.resume(returning: runner.response); runner.pending = nil
            for _ in 0..<1000 where chat.isSending(target) { await Task.yield() }
            precondition(!chat.isSending(target), "Send completion did not settle")
        }
        let a = TermTarget(host: "box-a", target: "first", title: "first")
        let b = TermTarget(host: "box-b", target: "second", title: "second")
        let file = DraftAttachment(path: "/synthetic/notes with spaces.md", name: "notes.md", size: 24, kind: "file", lineStart: 2, lineEnd: 4)
        store.terminal = a; chat.selectDraft(a, store: store); chat.draft = "Read carefully"; chat.keepAttachment(file, target: a)
        chat.send(a, store: store)
        store.terminal = b; chat.selectDraft(b, store: store); chat.draft = "Other conversation"
        chat.keepAttachment(file, target: a) // Simulate a provider finishing after selection changed.
        await finishSend(a)
        precondition(chat.draft == "Other conversation" && chat.draftAttachments.isEmpty)
        store.terminal = a; chat.selectDraft(a, store: store)
        precondition(chat.draft.isEmpty && chat.draftAttachments == [file] && chat.inputs.last?.attachments == [file] && chat.inputs.last?.text == "Read carefully") // Changed draft cannot be cleared by old send.
        let sends = runner.calls.filter { $0.first == "send" }
        precondition(sends.count == 1 && sends[0].contains("/synthetic/notes with spaces.md:2:4") && sends[0].contains("--queue"))
        runner.response = .local("attachment_upload_failed", "Upload failed", hint: "Check the host and retry")
        chat.send(a, store: store)
        await finishSend(a)
        precondition(chat.draftAttachments.count == 1 && chat.sendFailure?.error?.code == "attachment_upload_failed")
        store.terminal = b; chat.selectDraft(b, store: store)
        store.terminal = a; chat.selectDraft(a, store: store)
        precondition(chat.draftAttachments.count == 1 && chat.sendFailure != nil)
        chat.draft = ""; runner.response = .success(.object(["result": .string("sent")]))
        chat.send(a, store: store)
        await finishSend(a)
        precondition(chat.draftAttachments.isEmpty && chat.draft.isEmpty)
        let mock = AirshipStore(env: ["AIRSHIP_MOCK": "1"], preferences: prefs)
        mock.terminal = a; mock.chat.selectDraft(a, store: mock)
        mock.chat.attachFiles([URL(fileURLWithPath: "/must-not-read")], target: a, store: mock)
        mock.chat.attachImage(Data([0]), target: a, store: mock)
        precondition(mock.chat.draftAttachments.isEmpty && (mock.cli as? MockCLI)?.calls.isEmpty == true)
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let editor = PromptTextView(); editor.isEditable = true
        var pastedFiles: [URL] = []; var pastedImage: Data?
        editor.onFiles = { pastedFiles = $0 }; editor.onImage = { pastedImage = $0 }
        let syntheticURL = URL(fileURLWithPath: "/synthetic/a file.md")
        board.writeObjects([syntheticURL as NSURL])
        precondition(editor.pasteAttachment(board) && pastedFiles == [syntheticURL])
        board.clearContents(); board.setData(Data([137, 80, 78, 71]), forType: .png)
        precondition(editor.pasteAttachment(board) && pastedImage == Data([137, 80, 78, 71]))
        board.clearContents(); board.setString("Ordinary prose", forType: .string)
        precondition(!editor.pasteAttachment(board))
        let provider = FileDropProviders.provider(path: "/synthetic/b.md", selection: ["/synthetic/a.md", "/synthetic/b.md"])
        let loaded = await FileDropProviders.urls(from: [provider])
        precondition(loaded.map(\.path) == ["/synthetic/a.md", "/synthetic/b.md"])
        chat.close(); mock.chat.close()
        print("12 production attachment routing, async send, failure, attachment-only, isolated paste/drop and mock-isolation checks passed")
    }
}
