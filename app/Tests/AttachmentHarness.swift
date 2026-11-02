import AppKit
import Foundation
import CryptoKit

@MainActor private final class RemoteAttachmentRunner: CLIRunner {
    nonisolated let path: String? = "/synthetic/airship"
    var calls: [[String]] = []
    var hosts: [String?] = []
    var uploadReply: Envelope = .success()
    var sendReply = Envelope.success(.object(["result": .string("queued"), "message_id": .string("message"), "operation_id": .string("send-operation")]))
    var suspend = false
    var pending: CheckedContinuation<Envelope, Never>?
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args); hosts.append(host)
        if args.first == "upload" {
            if suspend { return await withCheckedContinuation { pending = $0 } }
            return uploadReply
        }
        if args.first == "send" {
            if args.contains("--attach") || args.contains("--attach-range") {
                return .local("attachment_upload_failed", "Remote send requires attachments staged on the destination host")
            }
            return sendReply
        }
        return .success()
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached process") }
}

@MainActor private final class AttachmentRunner: CLIRunner {
    nonisolated let path: String? = "/synthetic/airship"
    var calls: [[String]] = []
    var response = Envelope.success(.object(["result": .string("sent")]))
    var pending: CheckedContinuation<Envelope, Never>?
    var uploads: [CheckedContinuation<Envelope, Never>] = []
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(args)
        if args.first == "send" { return await withCheckedContinuation { pending = $0 } }
        if args.first == "upload" { return await withCheckedContinuation { uploads.append($0) } }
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
        try await remote(preferences: prefs)
        let runner = AttachmentRunner()
        let store = AirshipStore(env: [:], runner: runner, preferences: prefs)
        store.inventory = [InventoryHost(id: "box-a", local: true)]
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
        try await ownership(preferences: prefs)
        chat.close(); mock.chat.close()
        print("12 production attachment routing, async send, failure, attachment-only, isolated paste/drop and mock-isolation checks passed")
    }
    @MainActor static func remote(preferences: UserDefaults) async throws {
        let directory = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"]!).appendingPathComponent("remote-attachments-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("notes: exact.md")
        let bytes = Data("First line\nSecond line\nThird line\n".utf8)
        try bytes.write(to: url)
        let text = "  Read this exactly\n\nincluding trailing spaces  "
        var checks = 0, failures: [String] = []
        func check(_ value: @autoclosure () -> Bool, _ label: String) { checks += 1; if !value() { failures.append(label) } }
        for runtime in ["claude", "codex"] {
            for range in [false, true] {
                for outcome in ["queued", "upload-failed", "upload-unknown", "malformed", "wrong-host", "send-failed", "send-unknown"] {
                    let runner = RemoteAttachmentRunner()
                    let store = AirshipStore(env: [:], runner: runner, preferences: preferences)
                    defer { store.shutdown() }
                    let target = TermTarget(host: "box-b", target: "remote", title: "remote")
                    var unit = Unit(name: target.target, role: "agent", runtime: runtime, activity: "idle")
                    unit.unit_id = "original-unit"; unit.launch_id = "original-launch"; unit.conversation_revision = 3
                    store.inventory = [InventoryHost(id: "box-b", local: false)]
                    store.frames[target.host] = HostStatus(id: target.host, units: [unit])
                    store.openTerminal(target.host, target.target)
                    let chat = store.chat
                    chat.draft = text
                    let file = DraftAttachment(path: url.path, name: url.lastPathComponent, size: bytes.count, kind: "file", lineStart: range ? 2 : nil, lineEnd: range ? 3 : nil)
                    chat.keepAttachment(file, target: target)
                    runner.uploadReply = .success(.object(["host": .string("box-b"), "dir": .string("/uploads/batch"), "paths": .array([.string("/uploads/batch/notes: exact.md")])]))
                    if outcome == "upload-failed" { runner.uploadReply = .local("unreachable", "Destination unavailable", hint: "Reconnect the destination.") }
                    if outcome == "upload-unknown" {
                        runner.uploadReply = .local("operation_outcome_unknown", "Upload outcome unknown")
                        runner.uploadReply.error?.details = .object(["operation_id": .string("upload-operation")])
                    }
                    if outcome == "malformed" { runner.uploadReply = .success(.object(["host": .string("box-b"), "paths": .array([])])) }
                    if outcome == "wrong-host" { runner.uploadReply = .success(.object(["host": .string("box-c"), "dir": .string("/uploads/batch"), "paths": .array([.string("/uploads/batch/notes.md")])])) }
                    if outcome == "send-failed" { runner.sendReply = .local("attachment_changed", "Uploaded contents changed", hint: "Attach again.") }
                    if outcome == "send-unknown" {
                        runner.sendReply = .local("operation_outcome_unknown", "Message outcome unknown")
                        runner.sendReply.error?.details = .object(["operation_id": .string("send-operation")])
                    }
                    check(runner.calls.isEmpty, "Draft edits never upload")
                    chat.send(target, store: store)
                    try await until { !chat.isSending(target) }
                    let upload = runner.calls.filter { $0.first == "upload" }, send = runner.calls.filter { $0.first == "send" }
                    check(upload == [["upload", url.path]], "Remote file and range must upload exactly once before Send: \(runtime)/\(range)/\(outcome)")
                    check(runner.hosts.allSatisfy { $0 == target.host }, "Upload and Send retain destination")
                    let uploadFailed = ["upload-failed", "upload-unknown", "malformed", "wrong-host"].contains(outcome)
                    check(send.count == (uploadFailed ? 0 : 1), "Upload refusal or malformed ownership cannot send")
                    if let args = send.first {
                        check(args[1] == unit.unit_id && args[3] == text && args.contains("--queue") && args.contains("--conversation-revision"), "Send retains bytes and immutable writer fences")
                        check(!args.contains("--attach") && !args.contains("--attach-range"), "Remote sends never forward local paths")
                        let raw = args.firstIndex(of: "--attachment").flatMap { args.indices.contains($0 + 1) ? args[$0 + 1] : nil }
                        let descriptor = raw.flatMap { try? JSONDecoder().decode(JSONValue.self, from: Data($0.utf8)) }
                        check(descriptor?["host"]?.string == target.host && descriptor?["host_path"]?.string == "/uploads/batch/notes: exact.md", "Descriptor uses verified upload ownership")
                        check(descriptor?["sha256"]?.string == SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined() && descriptor?["size"]?.number == Double(bytes.count) && descriptor?["name"]?.string == file.name, "Descriptor authenticates original bytes")
                        check(descriptor?["line_start"]?.number == file.lineStart.map(Double.init) && descriptor?["line_end"]?.number == file.lineEnd.map(Double.init), "Range survives remote staging")
                    }
                    check(chat.inputs.last?.text == text && chat.inputs.last?.attachments == [file], "Input keeps original bytes and attachment identity")
                    if uploadFailed || outcome == "send-failed" {
                        check(chat.draft == text && chat.draftAttachments == [file] && chat.inputs.last?.phase == .notAttempted && chat.inputs.last?.operationID == nil, "Known unsent failures restore original draft without accepting upload as input")
                        check(chat.sendFailure != nil && chat.canSubmit(target, store: store), "Unsent input has recovery and remains retryable")
                        let identity = chat.inputs.last?.id
                        runner.uploadReply = .success(.object(["host": .string("box-b"), "dir": .string("/uploads/retry"), "paths": .array([.string("/uploads/retry/notes.md")])]))
                        runner.sendReply = .success(.object(["result": .string("queued"), "message_id": .string("retry-message"), "operation_id": .string("retry-send")]))
                        chat.send(target, store: store)
                        try await until { !chat.isSending(target) }
                        check(chat.inputs.count == 1 && chat.inputs.last?.id == identity && chat.inputs.last?.messageID == "retry-message", "Explicit unsent retry retains local identity and accepts one message")
                        check(runner.calls.filter { $0.first == "send" }.count == (uploadFailed ? 1 : 2), "Upload may repeat but never duplicates an accepted Send")
                    } else if outcome == "send-unknown" {
                        check(chat.inputs.last?.phase == .unknown && chat.inputs.last?.operationID == "send-operation", "Unknown send preserves inspection identity")
                        chat.draft = "Next edit"
                        chat.send(target, store: store)
                        check(runner.calls.filter { $0.first == "send" }.count == 1 && !chat.canSubmit(target, store: store), "Unknown send never replays")
                    } else {
                        check(chat.inputs.last?.phase == .queued && chat.inputs.last?.messageID == "message" && chat.draft.isEmpty && chat.draftAttachments.isEmpty, "Only durable native acceptance settles composer")
                        check(chat.history.items.isEmpty, "Uploads never fabricate transcript chips or receipts")
                    }
                }
            }
            for outcome in ["queued", "upload-failed", "send-failed", "send-unknown"] {
                let runner = RemoteAttachmentRunner()
                runner.suspend = true
                let store = AirshipStore(env: [:], runner: runner, preferences: preferences)
                defer { store.shutdown() }
                let target = TermTarget(host: "box-b", target: "original", title: "original")
                var unit = Unit(name: target.target, role: "agent", runtime: runtime, activity: "idle")
                unit.unit_id = "held-unit"; unit.launch_id = "held-launch"; unit.conversation_revision = 7
                store.frames[target.host] = HostStatus(id: target.host, units: [unit])
                store.inventory = [InventoryHost(id: target.host, local: false)]
                store.openTerminal(target.host, target.target)
                let file = DraftAttachment(path: url.path, name: url.lastPathComponent, size: bytes.count, kind: "file")
                store.chat.draft = text; store.chat.keepAttachment(file, target: target)
                store.chat.send(target, store: store)
                try await until { runner.pending != nil || !store.chat.isSending(target) }
                check(runner.pending != nil && !runner.calls.contains { $0.first == "send" }, "Suspended upload cannot accept Send early")
                store.chat.draft = "Next original edit"
                store.openTerminal("box-c", "replacement"); store.chat.draft = "Replacement edit"
                if outcome == "send-failed" { runner.sendReply = .local("attachment_changed", "Changed attachment") }
                if outcome == "send-unknown" { runner.sendReply = .local("operation_outcome_unknown", "Send unknown") }
                let upload = outcome == "upload-failed" ? Envelope.local("unreachable", "Host unavailable") : .success(.object(["host": .string(target.host), "dir": .string("/uploads/held"), "paths": .array([.string("/uploads/held/notes.md")])]))
                runner.pending?.resume(returning: upload); runner.pending = nil
                try await until { !store.chat.isSending(target) }
                check(store.chat.draft == "Replacement edit" && store.chat.inputs.isEmpty && store.chat.draftAttachments.isEmpty, "Upload completion cannot alter replacement composer")
                store.openTerminal(target.host, target.target)
                check(store.chat.draft == "Next original edit" && store.chat.inputs.last?.text == text && store.chat.inputs.last?.attachments == [file], "Next edits and original attachment recovery survive all upload outcomes")
                let send = runner.calls.first { $0.first == "send" }
                check(outcome == "upload-failed" ? send == nil : send?[1] == "held-unit", "Only original immutable unit receives completed upload")
                check(runner.hosts.allSatisfy { $0 == "box-b" }, "Selection changes never retarget upload or Send")
            }
        }
        precondition(failures.isEmpty, failures.joined(separator: "\n"))
        print("\(checks) production remote attachment file/range, upload/send failure and non-replay checks passed")
    }
    @MainActor static func ownership(preferences: UserDefaults) async throws {
        let directory = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"]!).appendingPathComponent("attachment-ownership-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("exact notes.md")
        try Data("Ordinary text\n  with spacing".utf8).write(to: url)
        for runtime in ["claude", "codex"] {
            let runner = AttachmentRunner()
            let store = AirshipStore(env: [:], runner: runner, preferences: preferences)
            store.chat = ChatSession(draftPreferences: preferences, attachmentDirectory: directory)
            let target = TermTarget(host: "box-a", target: "drop-" + runtime, title: "drop-" + runtime)
            var original = Unit(name: target.target, role: "agent", runtime: runtime, activity: "idle")
            original.unit_id = "original-" + runtime; original.launch_id = "original-launch"; original.conversation_revision = 0
            var replacement = original
            replacement.unit_id = "replacement-" + runtime; replacement.launch_id = "replacement-launch"
            let replacementKey = target.host + "|unit:" + replacement.unit_id!
            let originalKey = target.host + "|unit:" + original.unit_id!
            let drafts = ConversationDrafts(defaults: preferences); drafts.configure(durable: true)
            let savedFile = DraftAttachment(path: "/synthetic/replacement.md", name: "replacement.md", size: 1, kind: "file")
            drafts.put(.init(text: "Replacement next text", attachments: [savedFile]), key: replacementKey)
            store.frames[target.host] = HostStatus(id: target.host, units: [original])
            store.openTerminal(target.host, target.target)
            store.chat.draft = "Original next text"
            var input = ConversationInput(text: "Original unknown text", command: [], unitID: original.unit_id, launchID: original.launch_id, conversationRevision: 0, draftKey: originalKey)
            input.phase = .unknown; input.operationID = "original-operation-" + runtime
            store.chat.inputs = [input]
            let requested = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
            let bytes = try JSONEncoder().encode([url.path])
            let provider = NSItemProvider()
            provider.registerDataRepresentation(forTypeIdentifier: FileDropProviders.selectionType, visibility: .ownProcess) { completion in
                DispatchQueue.global().async {
                    requested.signal()
                    guard release.wait(timeout: .now() + 10) == .success else { completion(nil, NSError(domain: "fixture", code: 1)); return }
                    completion(bytes, nil)
                }
                return nil
            }
            let held = store.receiveFiles([provider], target: target, destination: .chat)
            var waiting = false
            try await until { if requested.wait(timeout: .now()) == .success { waiting = true }; return waiting }
            store.frames[target.host] = HostStatus(id: target.host, units: [replacement])
            store.openTerminal(target.host, target.target)
            release.signal(); await held.value
            precondition(store.chat.draft == "Replacement next text" && store.chat.draftAttachments == [savedFile] && store.chat.inputs.isEmpty, "Held file provider must not attach to a same-name replacement draft")
            drafts.configure(durable: false); drafts.configure(durable: true)
            precondition(drafts.get(originalKey).text == "Original next text" && drafts.get(originalKey).attachments?.map(\.path) == [url.path] && drafts.get(originalKey).inputs?.first?.operationID == input.operationID, "Held file provider preserves original draft and unknown ownership")
            precondition(runner.calls.isEmpty, "Attaching never sends input or reads a runtime")
            store.frames[target.host] = HostStatus(id: target.host, units: [original])
            store.openTerminal(target.host, target.target)
            let pickerScope = store.chat.attachmentScope(target, store: store)
            let picked = directory.appendingPathComponent("picked-" + runtime + ".md")
            try Data("Picked text".utf8).write(to: picked)
            store.frames[target.host] = HostStatus(id: target.host, units: [replacement])
            store.openTerminal(target.host, target.target)
            store.chat.attachFiles([picked, directory.appendingPathComponent("missing")], target: target, store: store, scope: pickerScope)
            precondition(store.chat.draftAttachments == [savedFile] && store.chat.attachmentFailure == nil, "Captured picker completion and failure cannot touch a replacement draft")
            drafts.configure(durable: false); drafts.configure(durable: true)
            precondition(drafts.get(originalKey).attachments?.map(\.path) == [url.path, picked.path] && drafts.get(originalKey).attachmentFailure != nil, "Captured picker files and validation failure remain in the original scope")
            store.frames[target.host] = HostStatus(id: target.host, units: [original])
            store.openTerminal(target.host, target.target)
            let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 1, pixelsHigh: 1, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 4, bitsPerPixel: 32)!
            bitmap.setColor(.red, atX: 0, y: 0)
            let png = bitmap.representation(using: .png, properties: [:])!
            let imageRequested = DispatchSemaphore(value: 0), imageRelease = DispatchSemaphore(value: 0)
            let imageProvider = NSItemProvider()
            imageProvider.registerDataRepresentation(forTypeIdentifier: FileDropProviders.selectionType, visibility: .ownProcess) { completion in completion(Data("[]".utf8), nil); return nil }
            imageProvider.registerDataRepresentation(forTypeIdentifier: "public.png", visibility: .ownProcess) { completion in
                DispatchQueue.global().async {
                    imageRequested.signal()
                    guard imageRelease.wait(timeout: .now() + 10) == .success else { completion(nil, NSError(domain: "fixture", code: 1)); return }
                    completion(png, nil)
                }
                return nil
            }
            let imageTask = store.receiveFiles([imageProvider], target: target, destination: .chat)
            var imageWaiting = false
            try await until { if imageRequested.wait(timeout: .now()) == .success { imageWaiting = true }; return imageWaiting }
            store.frames[target.host] = HostStatus(id: target.host, units: [replacement])
            store.openTerminal(target.host, target.target)
            imageRelease.signal(); await imageTask.value
            precondition(store.chat.draftAttachments == [savedFile] && store.chat.attachmentFailure == nil, "Suspended image decoding preserves replacement draft")
            drafts.configure(durable: false); drafts.configure(durable: true)
            let image = drafts.get(originalKey).attachments?.last
            precondition(image?.kind == "image" && (try? Data(contentsOf: URL(fileURLWithPath: image!.path))) == png, "Suspended image decoding preserves exact image in its original draft: \(drafts.get(originalKey).attachmentFailure?.code ?? "none")")
            var pastes: [String] = []
            let observer = NotificationCenter.default.addObserver(forName: .airshipPasteTerminal, object: nil, queue: .main) { note in
                if let value = note.object as? String { pastes.append(value) }
            }
            defer { NotificationCenter.default.removeObserver(observer) }
            for change in ["replacement", "launch", "revision", "mode", "selection", "visibility", "reconnect", "late-id"] {
                store.frames[target.host] = HostStatus(id: target.host, units: [original])
                store.openTerminal(target.host, target.target)
                store.terminalModes[target.id] = true
                store.fileTransfers[target.id] = nil; pastes = []
                let first = store.stageFiles([url], target: target, destination: .terminal)
                try await until { runner.uploads.count == 1 }
                await store.stageFiles([picked], target: target, destination: .terminal).value
                precondition(store.queuedFileDrops[target.id]?.count == 1, "Second upload retains captured ownership while queued")
                var changed = original
                switch change {
                case "replacement": changed = replacement
                case "launch": changed.launch_id = "next-launch"
                case "revision": changed.conversation_revision = 1
                case "mode": store.terminalModes[target.id] = false; store.terminalModes[target.id] = true
                case "selection": store.openTerminal("box-b", "other"); store.openTerminal(target.host, target.target)
                case "visibility": store.chatVisible = false; store.chatVisible = true
                case "reconnect": store.reconnectTerminal()
                default: changed.session_id = "late-native-" + runtime
                }
                if ["replacement", "launch", "revision"].contains(change) {
                    store.apply(.host(id: target.host, status: HostStatus(id: target.host, units: [changed]), ts: nil))
                    if change == "replacement" { store.openTerminal(target.host, target.target) }
                } else if change == "late-id" {
                    store.apply(.host(id: target.host, status: HostStatus(id: target.host, units: [changed]), ts: nil))
                }
                runner.uploads.removeFirst().resume(returning: .success(.object(["paths": .array([.string("/uploads/first")])])))
                await first.value
                try await until { runner.uploads.count == 1 }
                precondition(pastes.count == (change == "late-id" ? 1 : 0), "Suspended upload must not paste after an ownership or surface change")
                runner.uploads.removeFirst().resume(returning: .success(.object(["paths": .array([.string("/uploads/second")])])))
                try await until { store.fileTransfers[target.id]?.busy == false }
                if change == "late-id" {
                    precondition(pastes == [DropPaths.typed(["/uploads/first"]), DropPaths.typed(["/uploads/second"])], "Unchanged late native identity preserves original upload admission")
                } else {
                    precondition(pastes.isEmpty && store.fileTransfers[target.id]?.readyPaths == ["/uploads/first", "/uploads/second"] && store.fileTransfers[target.id]?.command == "/uploads/first /uploads/second", "Queued uploads never recapture replacement ownership and all completed paths stay copyable")
                }
            }
            store.fileTransfers[target.id] = nil; pastes = []
            var revised = store.unitForDisplay(target)!
            let firstOwner = store.chat.projectionIdentity(target, store: store)
            let firstRecovery = store.stageFiles([url], target: target, destination: .terminal)
            try await until { runner.uploads.count == 1 }
            revised.conversation_revision = 1
            store.apply(.host(id: target.host, status: HostStatus(id: target.host, units: [revised]), ts: nil))
            runner.uploads.removeFirst().resume(returning: .success(.object(["paths": .array([.string("/uploads/old")])])))
            await firstRecovery.value
            let secondOwner = store.chat.projectionIdentity(target, store: store)
            let secondRecovery = store.stageFiles([picked], target: target, destination: .terminal)
            try await until { runner.uploads.count == 1 }
            revised.conversation_revision = 2
            store.apply(.host(id: target.host, status: HostStatus(id: target.host, units: [revised]), ts: nil))
            runner.uploads.removeFirst().resume(returning: .success(.object(["paths": .array([.string("/uploads/newer")])])))
            await secondRecovery.value
            let ready = store.fileTransfers[target.id]?.readyBatches ?? []
            precondition(ready.map(\.id) == [firstOwner, secondOwner] && ready.map(\.paths) == [["/uploads/old"], ["/uploads/newer"]] && pastes.isEmpty, "Different conversation upload recoveries retain separate original ownership")
            let failed = store.stageFiles([url], target: target, destination: .terminal)
            try await until { runner.uploads.count == 1 }
            runner.uploads.removeFirst().resume(returning: .local("attachment_upload_failed", "Synthetic upload failure"))
            await failed.value
            precondition(store.fileTransfers[target.id]?.failed == true && store.fileTransfers[target.id]?.readyBatches.map(\.id) == [firstOwner, secondOwner] && store.fileTransfers[target.id]?.readyPaths == ["/uploads/old", "/uploads/newer"] && pastes.isEmpty, "Later upload failure preserves every completed recovery without paste")
            precondition(runner.calls.allSatisfy { $0.first == "upload" }, "File routing never sends user input")
            store.shutdown()
        }
        print("68 production suspended-provider, picker-scope and serialized-upload ownership checks passed")
    }
    @MainActor static func until(_ predicate: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while !predicate() && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        precondition(predicate(), "Suspended attachment fixture did not reach its checkpoint")
    }
}
