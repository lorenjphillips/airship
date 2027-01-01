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
        chat.keepAttachment(file, target: a)
        await finishSend(a)
        precondition(chat.draft == "Other conversation" && chat.draftAttachments.isEmpty)
        store.terminal = a; chat.selectDraft(a, store: store)
        precondition(chat.draft.isEmpty && chat.draftAttachments == [file] && chat.inputs.last?.attachments == [file] && chat.inputs.last?.text == "Read carefully")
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
        mock.chat.prepareAttachments(DroppedFiles(images: [Data([0])]), target: a, store: mock)
        precondition(mock.chat.draftAttachments.isEmpty && (mock.cli as? MockCLI)?.calls.isEmpty == true)
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let syntheticURL = URL(fileURLWithPath: "/synthetic/a file.md")
        board.writeObjects([syntheticURL as NSURL])
        precondition(FileDropDecoder.accepts(board) && FileDropDecoder.read(board) == DroppedFiles(urls: [syntheticURL]))
        board.clearContents(); board.setData(Data([137, 80, 78, 71]), forType: .png)
        precondition(FileDropDecoder.read(board) == DroppedFiles(images: [Data([137, 80, 78, 71])]))
        board.clearContents(); board.setString("Ordinary prose", forType: .string)
        precondition(!FileDropDecoder.accepts(board) && FileDropDecoder.read(board).isEmpty)
        board.clearContents()
        board.declareTypes([FileDropDecoder.selectionType], owner: nil)
        board.setData(try JSONEncoder().encode(["/synthetic/a.md", "/synthetic/b.md"]), forType: FileDropDecoder.selectionType)
        precondition(FileDropDecoder.read(board).urls.map(\.path) == ["/synthetic/a.md", "/synthetic/b.md"])
        try await routing(preferences: prefs)
        chat.close(); mock.chat.close()
        print("12 production attachment routing, async send, failure, attachment-only, shared decoder and mock-isolation checks passed")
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
    @MainActor static func routing(preferences: UserDefaults) async throws {
        let directory = URL(fileURLWithPath: ProcessInfo.processInfo.environment["AIRSHIP_CHECK_BUILD"]!).appendingPathComponent("attachment-routing-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("exact notes.md")
        try Data("Ordinary text\n  with spacing".utf8).write(to: url)
        let runner = AttachmentRunner()
        let store = AirshipStore(env: [:], runner: runner, preferences: preferences)
        store.chat = ChatSession(draftPreferences: preferences, attachmentDirectory: directory.appendingPathComponent("copies"))
        let target = TermTarget(host: "box-a", target: "drop", title: "drop")
        var original = Unit(name: target.target, role: "agent", runtime: "codex", activity: "idle")
        original.unit_id = "drop-original"; original.launch_id = "drop-launch"; original.conversation_revision = 0
        var replacement = original
        replacement.unit_id = "drop-replacement"; replacement.launch_id = "drop-replacement-launch"
        store.frames[target.host] = HostStatus(id: target.host, units: [original])
        store.openTerminal(target.host, target.target)
        var pastes: [String] = []
        var accepted = true
        var surface = TerminalDropSurface(attachment: store.terminalAttachment(target)) { text in
            pastes.append(text)
            return accepted
        }
        store.fileDrops.surface = { $0 == target.id ? surface : nil }
        store.terminalModes[target.id] = false
        store.dropFiles(DroppedFiles(urls: [url]), on: target)
        try await until { !store.chat.preparingAttachments }
        precondition(store.chat.draftAttachments.map(\.path) == [url.path] && pastes.isEmpty && runner.calls.isEmpty, "Chat mode stages a chip and uploads nothing before Send")
        store.terminalModes[target.id] = true
        for change in ["revision", "session", "none"] {
            store.dropFiles(DroppedFiles(urls: [url]), on: target)
            try await until { runner.uploads.count == 1 }
            var changed = store.unitForDisplay(target)!
            if change == "revision" { changed.conversation_revision = (changed.conversation_revision ?? 0) + 1 }
            if change == "session" { changed.session_id = "late-native" }
            store.apply(.host(id: target.host, status: HostStatus(id: target.host, units: [changed]), ts: nil))
            runner.uploads.removeFirst().resume(returning: .success(.object(["paths": .array([.string("/uploads/" + change)])])))
            try await until { store.fileTransfers[target.id]?.busy == false }
        }
        precondition(pastes == ["revision", "session", "none"].map { DropPaths.typed(["/uploads/" + $0]) }, "An upload pastes into the same unit after its conversation binding changes")
        for change in ["selection", "mode", "launch", "surface", "replacement"] {
            store.fileTransfers[target.id] = nil
            store.dropFiles(DroppedFiles(urls: [url]), on: target)
            try await until { runner.uploads.count == 1 }
            switch change {
            case "selection": store.openTerminal("box-b", "other")
            case "mode": store.terminalModes[target.id] = false
            case "launch": store.frames[target.host]?.units?[0].launch_id = "new-launch"
            case "surface": surface.id = UUID()
            default:
                store.frames[target.host] = HostStatus(id: target.host, units: [replacement])
                store.openTerminal(target.host, target.target)
            }
            runner.uploads.removeFirst().resume(returning: .success(.object(["paths": .array([.string("/uploads/late")])])))
            try await until { store.fileTransfers[target.id]?.busy == false }
            precondition(pastes.count == 3 && store.fileTransfers[target.id]?.command == "/uploads/late" && store.fileTransfers[target.id]?.copyLabel == "Copy paths", "An upload that outlives its thread, mode or unit keeps copyable paths and pastes nowhere: " + change)
            store.frames[target.host] = HostStatus(id: target.host, units: [original])
            store.openTerminal(target.host, target.target)
            store.terminalModes[target.id] = true
        }
        accepted = false
        store.dropFiles(DroppedFiles(urls: [url]), on: target)
        try await until { runner.uploads.count == 1 }
        let remote = "/uploads/late notes.md"
        runner.uploads.removeFirst().resume(returning: .success(.object(["paths": .array([.string(remote)])])))
        try await until { store.fileTransfers[target.id]?.busy == false }
        precondition(pastes.count == 4 && pastes.last == DropPaths.typed([remote]) && store.fileTransfers[target.id]?.failed == true
                     && store.fileTransfers[target.id]?.command == Shell.join([remote]), "A rejected paste leaves the uploaded path for manual recovery")

        store.inventory = [InventoryHost(id: target.host, local: true)]
        accepted = true
        surface.ready = false
        var ticks = 0
        store.fileDrops.waitForMount = {
            ticks += 1
            if ticks == 3 { surface.ready = true }
        }
        store.dropFiles(DroppedFiles(urls: [url]), on: target)
        precondition(pastes.count == 4 && store.fileTransfers[target.id]?.busy == true, "An unmounted terminal cannot accept a drop")
        try await until { store.fileTransfers[target.id]?.busy == false }
        precondition(pastes.count == 5 && pastes.last == DropPaths.typed([url.path]) && store.fileTransfers[target.id]?.failed == false,
                     "A slow mount accepts the escaped paths once")
        precondition(pastes.allSatisfy { !$0.contains(where: \.isNewline) } && runner.calls.allSatisfy { $0.first == "upload" }, "File routing never submits user input")
        store.shutdown()
        print("Production drop routing checks passed")
    }
    @MainActor static func until(_ predicate: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while !predicate() && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        precondition(predicate(), "Suspended attachment fixture did not reach its checkpoint")
    }
}
