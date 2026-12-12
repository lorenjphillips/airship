import Foundation
@testable import AirshipMobileCore

private let launch = "0123456789abcdef0123456789abcdef"
private let working = """
{"hosts":[{"id":"workshop","reachable":true,"units":[{"name":"build-search","unit_id":"u-\(launch)",
"launch_id":"\(launch)","conversation_revision":2,"activity":"working","runtime":"stub",
"since":100,"session_id":"first","turn_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
"process_kind":"session","dir":"/demo/Garden","interrupt_supported":true}]}]}
"""
private let emptyPage = #"{"host":"workshop","unit":"build-search","runtime":"stub","cwd":"/demo/Garden","commands":[]}"#

@MainActor
final class ComposerTests {
    let owner = UUID()
    let groups = LockedBox<String?>(#"["unit-commands","interrupt"]"#)
    let snapshot = LockedBox(working)
    let page = LockedBox(emptyPage)
    let gate = GatedTransport()
    let timedOut = LockedBox(false)

    func connect() async throws -> (MobileStore, ConversationReference, RecordingTransport) {
        let transport = RecordingTransport { [groups, snapshot, gate, page, timedOut] request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: snapshot.get(), groups: groups.get())
            case "unit-commands":
                _ = try await gate.data(for: request)
                return reply(request, payload: page.get())
            case "interrupt":
                let result = try await gate.data(for: request)
                if timedOut.get() {
                    return reply(request, payload: "null", ok: false, error: #"{"kind":"not_ready","code":"interrupt_timeout"}"#)
                }
                return result
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        let target = try UnitReference(host: "workshop", unit: "build-search", unitID: "u-" + launch)
        await store.selectUnit(target, owner: owner)
        return (store, try require(store.conversation(for: target)), transport)
    }

    func testInsertion() async throws {
        let (store, source, transport) = try await connect()
        let key = WriteKey.send(source)
        let text = "👩🏽‍💻e\u{301}終"
        store.setDraft(text, for: key)
        func point(_ range: NSRange? = nil) -> DraftSelection { store.selection(source, owner: owner, range: range) }
        try expectThrows(try store.insert(.paste("x"), at: point(NSRange(location: 1, length: 0))))
        try expectThrows(try store.insert(.paste("x"), at: point(NSRange(location: 999, length: 1))))
        try expectThrows(try store.insert(.paste("x"), at: point(NSRange(location: 0, length: 8))))
        let anchor = point(NSRange(try require(text.range(of: "é")), in: text))
        let caret = try store.insert(.paste("λ\n  🪴"), at: anchor)
        try expectEqual(store.draft(for: key), "👩🏽‍💻λ\n  🪴終")
        try expectEqual(String(store.draft(for: key)[caret...]), "終")
        try expectThrows(try store.insert(.paste("late"), at: anchor))
        for path in ["relative", "file:///tmp/private", "other:/folder", "/a\nb"] {
            try expectThrows(try store.insert(.path(path), at: point()))
        }
        _ = try store.insert(.path("/demo/My File"), at: point())
        try expectTrue(store.draft(for: key).hasSuffix("workshop:/demo/My File"))
        store.setDraft("", for: key)
        let full = String(repeating: "λ", count: 8192)
        _ = try store.insert(.paste(full), at: point())
        try expectThrows(try store.insert(.paste("x"), at: point()))
        try expectEqual(store.draft(for: key), full)
        store.setDraft("é", for: key)
        try expectThrows(try store.insert(.paste("\0"), at: point()))
        let saved = point()
        store.setDraft("e\u{301}", for: key)
        try expectThrows(try store.insert(.paste("late"), at: saved))
        let previous = point()
        await store.selectUnit(source.target, owner: UUID())
        try expectThrows(try store.insert(.path("/demo"), at: previous))
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
    }

    func testCommands() async throws {
        let (store, source, transport) = try await connect()
        let key = WriteKey.send(source)
        store.setDraft("/RE  λ\n", for: key)
        let point = store.selection(source, owner: owner, range: NSRange(location: 3, length: 0))
        let scope = try require(store.commandScope(point))
        await store.loadCommands(scope)
        try expectEqual(store.commandState(scope), .available)
        try expectTrue(store.suggestions(point).isEmpty)
        await store.loadCommands(scope)
        let reads = await transport.requests.filter { $0.url?.lastPathComponent == "unit-commands" }
        try expectEqual(reads.count, 1)
        try expectEqual(reads.first?.url?.query, "target=workshop%3Au-" + launch)
        func row(_ name: String, _ behavior: String = "send") -> ComposerCommand {
            ComposerCommand(name: name, description: "Review", argument_hint: "[path]", group: "skill",
                            behavior: behavior, invocation: "$" + name)
        }
        let commands = [row("review"), row("re"), row("re"), row("reset","terminal"), row("other")] + (1...600).map { row("test-\($0)") }
        let data = CommandPage(host: "workshop", unit: "build-search", cwd: "/demo/Garden", runtime: "stub", commands: commands)
        store.commandIndex = CommandIndex(scope, page: data, now: .now - .seconds(31))
        try expectEqual(store.commandState(scope), .stale)
        try expectEqual(store.commandIndex?.rows.count, 511)
        try expectEqual(store.commandIndex?.matches("").count, 8)
        try expectThrows(try store.insert(.command(row("re")), at: point))
        page.set(String(decoding: try JSONEncoder().encode(data), as: UTF8.self))
        await store.loadCommands(scope)
        try expectEqual(store.suggestions(point).map(\.id), ["re","review","reset"])
        try expectThrows(try store.insert(.command(row("reset","terminal")), at: point))
        _ = try store.insert(.command(row("review")), at: point)
        try expectEqual(store.draft(for: key), "$review  λ\n")
        store.setDraft("/reset now", for: key)
        try expectFalse(store.canSubmit(source))
        try expectFalse(await store.send(to: source, text: "/reset now"))
        groups.set(#"["interrupt"]"#)
        await store.refresh()
        try expectNil(store.commandIndex)
        try expectNil(store.commandScope(point))
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
    }

    func testGates() async throws {
        let (store, source, transport) = try await connect()
        store.setDraft("/", for: .send(source))
        let scope = try require(store.commandScope(store.selection(source, owner: owner, range: nil)))
        await gate.hold("unit-commands")
        let read = Task { await store.loadCommands(scope) }
        await gate.waitFor("unit-commands")
        let review = try require(store.reviewInterrupt(source, owner: owner))
        groups.set(nil)
        await store.refresh()
        try await gate.release("unit-commands")
        await read.value
        try expectNil(store.commandIndex)
        try expectFalse(await store.interrupt(review))
        try expectFalse(store.canInterrupt(source, owner: owner))
        groups.set(#"["interrupt"]"#)
        for (field, value) in [("working", "idle"), ("first", "second"), ("aaaa", "bbbb"), (#"launch_id":"0"#, #"launch_id":"1"#),
                               (#"supported":true"#, #"supported":false"#), (#"revision":2"#, #"revision":3"#)] {
            snapshot.set(working)
            await store.refresh()
            let review = try require(store.reviewInterrupt(source, owner: owner))
            snapshot.set(working.replacingOccurrences(of: field, with: value))
            await store.refresh()
            try expectNil(store.interruptReview)
            if field != "first" && field != "aaaa" { try expectFalse(store.canInterrupt(source, owner: owner)) }
            try expectTrue(store.writeStates[.interrupt(source.target)]?.error != nil)
            try expectFalse(await store.interrupt(review))
        }
        try expectFalse(await transport.requests.contains { $0.httpMethod == "POST" })
    }

    func testConcurrentReads() async throws {
        let blocked = working.replacingOccurrences(of: #""activity":"working""#, with: #""blocked":{"kind":"permission"}"#)
        snapshot.set(blocked)
        groups.set(#"["unit-commands","dialog-read","launch-read"]"#)
        let (store, source, _) = try await connect()
        store.setDraft("/", for: .send(source))
        let scope = try require(store.commandScope(store.selection(source, owner: owner, range: nil)))
        await gate.hold("unit-commands")
        let read = Task { await store.loadCommands(scope) }
        await gate.waitFor("unit-commands")
        try await eventually { !store.warmingCatalog }
        store.warmLaunchCatalog()
        store.reviewDialog(source.target, owner: owner)
        let admitted = store.reads.loading
        try await gate.release("unit-commands")
        await read.value
        try expectEqual(admitted, [.commands(scope), .dialog(source.target)])
        try expectEqual(store.commandState(scope), .available)
    }

    func testInterrupt() async throws {
        let (store, source, transport) = try await connect()
        let key = WriteKey.interrupt(source.target)
        store.setDraft("Keep this", for: .send(source))
        let review = try require(store.reviewInterrupt(source, owner: owner))
        for since in [101, 102] {
            snapshot.set(working.replacingOccurrences(of: #""since":100"#, with: #""since":\#(since)"#))
            await store.refresh()
            try expectEqual(store.unit(source.target)?.since, Double(since))
            try expectEqual(store.interruptReview, review)
        }
        await gate.hold("interrupt")
        let action = Task { await store.interrupt(review) }
        await gate.waitFor("interrupt")
        try expectFalse(await store.interrupt(review))
        try expectNil(store.reviewInterrupt(source, owner: owner))
        try await gate.release("interrupt", payload: #"{"unit":"build-search","result":"not_working"}"#)
        try expectTrue(await action.value)
        try expectEqual(store.writeStates[key], .succeeded("Turn already finished"))
        try expectFalse(await store.interrupt(review))
        timedOut.set(true)
        let next = try require(store.reviewInterrupt(source, owner: owner))
        try expectFalse(await store.interrupt(next))
        try expectTrue(store.writeStates[key]?.isUncertain == true)
        try expectNil(store.reviewInterrupt(source, owner: owner))
        try expectEqual(store.draft(for: .send(source)), "Keep this")
        let posts = await transport.requests.filter { $0.httpMethod == "POST" }
        try expectEqual(posts.count, 2)
        let body = try JSONDecoder().decode([String:String].self, from: require(posts.first?.httpBody))
        try expectEqual(body, ["target":source.target.id, "launch_id":launch, "conversation_revision":"2", "turn_id":String(repeating: "a", count: 32)])
        store.acknowledgeUncertain(key)
        try expectTrue(store.canInterrupt(source, owner: owner))
        await store.startDemo()
        await store.selectUnit(source.target, owner: owner)
        try expectFalse(store.canInterrupt(source, owner: owner))
        store.takeOver(source)
        store.setDraft("/re", for: .send(source))
        let point = store.selection(source, owner: owner, range: nil)
        await store.loadCommands(try require(store.commandScope(point)))
        let skill = try require(store.suggestions(point).first)
        try expectTrue(skill.label.contains("Skill") && skill.label.contains("[path]"))
        _ = try store.insert(.command(skill), at: point)
        try expectEqual(store.draft(for: .send(source)), "$review ")
        let demo = try require(store.reviewInterrupt(source, owner: owner))
        try expectTrue(await store.interrupt(demo))
        try expectEqual(store.unit(source.target)?.activity, "idle")
    }
}
