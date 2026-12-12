import Foundation
@testable import AirshipMobileCore

private let unitID = "u-0123456789abcdef0123456789abcdef"
private let fingerprint = String(repeating: "a", count: 40)
private let next = String(repeating: "b", count: 40)
private let groups = #"["dialog-read","dialog-reply"]"#
private let status = """
{"hosts":[{"id":"workshop","reachable":true,"units":[{"name":"review","unit_id":"\(unitID)",
"blocked":{"kind":"permission","fingerprint":"\(fingerprint)"}},{"name":"other"}]}]}
"""
private let page = """
{"unit_id":"\(unitID)","screen_tail":"Preview","choices":[1,3],"blocked":{
"source":"screen","kind":"permission","fingerprint":"\(fingerprint)","text":"Replace the file?",
"options":["Yes, proceed","Always allow","No,\\ncancel"]}}
"""
private let receipt = """
{"unit_id":"\(unitID)","result":"chosen","cleared":true,"chose":3,"fingerprint":"\(fingerprint)"}
"""

@MainActor
final class DialogTests {
    let target = try! UnitReference(host: "workshop", unit: "review", unitID: unitID)
    let owner = UUID()
    let snapshot = LockedBox(status), features = LockedBox(groups), menu = LockedBox(page)
    let host = LockedBox("workshop"), response = LockedBox(receipt), refusal = LockedBox<String?>(nil)
    let readRefusal = LockedBox<String?>(nil)
    let gate = GatedTransport(), held = LockedBox(""), cancelled = LockedBox(false)
    lazy var transport = RecordingTransport { [snapshot, features, menu, host, response, refusal, readRefusal, gate, held, cancelled] request in
        let route = request.url?.lastPathComponent
        if held.get() == route {
            let result = try await gate.data(for: request)
            cancelled.set(Task.isCancelled)
            if route == "dialog" { return result }
        }
        switch route {
        case "status": return reply(request, payload: snapshot.get(), groups: features.get())
        case "dialog":
            if let error = readRefusal.get() { return reply(request, payload: "null", ok: false, error: error) }
            return reply(request, payload: menu.get(), host: host.get())
        case "reply": return reply(request, payload: response.get(), ok: refusal.get() == nil,
                                   error: refusal.get(), command: "dialog", host: host.get())
        default: return statusReply(request)
        }
    }
    lazy var store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false) { [transport] in transport }

    private func connect() async {
        await store.connect(serverURL: "https://controller.example", token: "fixture-secret")
        await store.selectUnit(target, owner: owner)
    }

    private func open() async throws -> DialogOption {
        store.reviewDialog(target, owner: owner)
        try await eventually { store.dialog?.text != nil }
        return try require(store.dialog?.options.last)
    }

    private func posts() async -> [URLRequest] {
        await transport.requests.filter { $0.httpMethod == "POST" }
    }

    func testChoice() async throws {
        await connect()
        let option = try await open()
        let review = try require(store.dialog)
        try expectTrue(review.permission)
        try expectEqual(review.context, "Preview")
        try expectEqual(review.options.map(\.index), [1, 2, 3])
        try expectEqual(option.label, "No,\ncancel")
        try expectEqual(await transport.requests.last?.url?.query, "target=workshop%3A\(unitID)")
        store.selectDialogOption(review.options[1])
        try expectNil(store.dialog?.selection)
        await store.confirmDialogOption(option)
        store.selectDialogOption(review.options[0])
        try expectEqual(store.dialog?.selection, review.options[0])
        await store.confirmDialogOption(option)
        try expectTrue(await posts().isEmpty)
        store.selectDialogOption(option)
        held.set("reply")
        await gate.hold("reply")
        let writing = Task { await store.confirmDialogOption(option) }
        await gate.waitFor("reply")
        await store.confirmDialogOption(option)
        try await gate.release("reply")
        await writing.value
        await store.confirmDialogOption(option)
        let sent = await posts()
        try expectEqual(sent.count, 1)
        try expectEqual(sent.first?.url?.path, "/v1/dialog/reply")
        let fields = try JSONDecoder().decode([String: String].self, from: require(sent.first?.httpBody))
        try expectEqual(fields, ["target": target.id, "choose": "3", "kind": "permission", "fingerprint": fingerprint])
        try expectEqual(store.writeStates[.dialog(target)], .succeeded("Choice confirmed"))
        try expectNil(store.dialog)
    }

    func testChanges() async throws {
        await connect()
        let option = try await open()
        store.selectDialogOption(option)
        let changed = page.replacingOccurrences(of: fingerprint, with: next).replacingOccurrences(of: "permission", with: "question")
            .replacingOccurrences(of: "Yes, proceed", with: "Delete the file")
        menu.set(changed)
        refusal.set(#"{"kind":"not_ready","code":"dialog_changed"}"#)
        await store.confirmDialogOption(option)
        try await eventually { self.store.dialog?.options.first?.label == "Delete the file" }
        try expectNil(store.dialog?.selection)
        try expectTrue(store.dialog?.changed == true)
        let destructive = try require(store.dialog?.options.first)
        store.selectDialogOption(destructive)
        try expectFalse(try require(store.dialog).permission)
        snapshot.set(status.replacingOccurrences(of: ",\"fingerprint\":\"\(fingerprint)\"", with: ""))
        await store.refresh()
        try expectEqual(store.dialog?.selection, destructive)
        snapshot.set(status.replacingOccurrences(of: fingerprint, with: next))
        await store.refresh()
        try expectEqual(store.dialog?.selection, destructive)

        let latest = String(repeating: "c", count: 40)
        menu.set(changed.replacingOccurrences(of: next, with: latest))
        snapshot.set(status.replacingOccurrences(of: fingerprint, with: latest))
        await store.refresh()
        try expectNil(store.dialog?.selection)
        await store.confirmDialogOption(destructive)
        try expectEqual(await posts().count, 1)
        try await eventually { store.dialog?.text != nil }
        let fresh = try require(store.dialog?.options.first)
        store.selectDialogOption(fresh)
        menu.set(#"{"unit_id":"\#(unitID)","blocked":null,"choices":[],"screen_tail":null}"#)
        refusal.set(#"{"kind":"not_ready","code":"dialog_closed"}"#)
        await store.confirmDialogOption(fresh)
        try await eventually { store.dialog?.notice == "This dialog has closed." }
        try expectNil(store.dialog?.selection)
        await store.confirmDialogOption(fresh)
        let sent = await posts()
        try expectEqual(sent.count, 2)
        let fields = try JSONDecoder().decode([String: String].self, from: require(sent.last?.httpBody))
        try expectEqual(fields, ["target": target.id, "choose": "1", "kind": "question", "fingerprint": latest])
    }

    func testHandoff() async throws {
        features.set(#"["dialog-reply"]"#)
        await connect()
        store.reviewDialog(target, owner: owner)
        try expectNil(store.dialog)
        features.set(#"["dialog-read"]"#)
        await store.refresh()
        let option = try await open()
        store.selectDialogOption(option)
        try expectNil(store.dialog?.selection)
        features.set(groups)
        await store.refresh()
        for invalid in ["trust", "login", "picker", "bypass_confirm", "unknown"] {
            snapshot.set(status.replacingOccurrences(of: "permission", with: invalid))
            await store.refresh()
            try expectFalse(store.canReviewDialog(target))
            try expectNil(store.dialog)
        }
        snapshot.set(status)
        await store.refresh()
        for (key, value) in [("permission","trust"), ("screen\"","hook\""), (unitID,"other"), (fingerprint,"bad"),
                             ("[1,3]","[0,3]"), ("[1,3]","[1,4]"), ("[1,3]","[1,1]"), ("\"Always allow\"","null"),
                             ("Preview",String(repeating: "x", count: 4001)), ("workshop","different")] {
            menu.set(page.replacingOccurrences(of: key, with: value))
            if key == "workshop" { host.set(value) }
            store.reviewDialog(target, owner: owner)
            try await eventually { store.dialog?.notice != nil }
            try expectNil(store.dialog?.text)
        }
        try expectTrue(await posts().isEmpty)
    }

    func testReadFailures() async throws {
        snapshot.set(status.replacingOccurrences(of: "permission", with: "question"))
        await connect()
        readRefusal.set(#"{"kind":"not_ready","code":"dialog_unanswerable"}"#)
        store.reviewDialog(target, owner: owner)
        try await eventually { store.dialog?.notice != nil }
        try expectEqual(store.dialog?.notice,
                        "Answer this dialog on the computer. Read the question and choose a response in Terminal on the Mac.")

        readRefusal.set(#"{"kind":"not_ready","code":"timeout"}"#)
        store.reviewDialog(target, owner: owner)
        try await eventually { store.dialog?.notice != nil }
        try expectEqual(store.dialog?.notice, "Dialog unavailable. Tap Refresh dialog to try again.")
        readRefusal.set(nil)
        menu.set(page.replacingOccurrences(of: "permission", with: "question"))
        _ = try await open()
        try expectNil(store.dialog?.notice)
    }

    func testUncertain() async throws {
        await connect()
        for (key, value) in [(unitID,"wrong"), (fingerprint,next), ("true","false"), ("chosen","ok"),
                             ("\"chose\":3","\"chose\":1"), ("host","wrong"), ("error","dialog_unconfirmed")] {
            let option = try await open()
            response.set(receipt.replacingOccurrences(of: key, with: value))
            if key == "host" { host.set(value) }
            if key == "error" { refusal.set(#"{"kind":"not_ready","code":"dialog_unconfirmed"}"#) }
            store.selectDialogOption(option)
            await store.confirmDialogOption(option)
            host.set("workshop")
            try expectTrue(store.writeStates[.dialog(target)]?.isUncertain == true)
            await store.refresh()
            store.reviewDialog(target, owner: owner)
            try expectNil(store.dialog)
            store.acknowledgeUncertain(.dialog(target))
            await store.confirmDialogOption(option)
        }
        try expectEqual(await posts().count, 7)
    }

    func testLifetime() async throws {
        await connect()
        held.set("dialog")
        await gate.hold("dialog")
        store.reviewDialog(target, owner: owner)
        await gate.waitFor("dialog")
        await store.selectUnit(try UnitReference(host: "workshop", unit: "other"), owner: UUID())
        try await gate.release("dialog", payload: page)
        try await eventually { cancelled.get() }
        try expectNil(store.dialog)
        held.set("")
        await store.selectUnit(target, owner: owner)
        let dismissed = try await open()
        store.selectDialogOption(dismissed)
        store.dismissDialog()
        let old = try await open()
        store.selectDialogOption(old)
        await store.confirmDialogOption(dismissed)
        await connect()
        await store.confirmDialogOption(old)
        try expectTrue(await posts().isEmpty)
        let choice = try await open()
        store.selectDialogOption(choice)
        held.set("reply")
        await gate.hold("reply")
        let writing = Task { await store.confirmDialogOption(choice) }
        await gate.waitFor("reply")
        store.setForeground(false)
        store.setForeground(true)
        try await eventually { store.phase == .online }
        try await gate.release("reply")
        await writing.value
        try expectTrue(store.writeStates[.dialog(target)]?.isUncertain == true)
        try expectNil(store.dialog)
        try expectEqual(await posts().count, 1)
    }

    func testDemo() async throws {
        await store.startDemo()
        let session = try require(store.inbox(matching: "review-ui").blocked.first?.id)
        await store.selectUnit(session, owner: owner)
        try await eventually { !store.warmingCatalog }
        store.warmLaunchCatalog()
        try expectEqual(store.reads.loading, [.catalog(.options), .catalog(.projects)])
        store.reviewDialog(session, owner: owner)
        try expectTrue(store.reads.loading.contains(.dialog(session)))
        try await eventually { store.dialog?.options.count == 3 }
        let approval = try require(store.dialog?.options.first)
        store.selectDialogOption(approval)
        try expectEqual(store.directory.blocked.count, 1)
        await store.confirmDialogOption(approval)
        try expectEqual(store.writeStates[.dialog(session)], .succeeded("Choice confirmed"))
        try expectTrue(store.directory.blocked.isEmpty)
    }
}
