import Foundation
import Observation
@testable import AirshipMobileCore

private let inventory = """
{"hosts":[{"id":"workshop","reachable":true,"units":[
 {"name":"design","dir":"/Shared","title":"Design","started":10,"session_id":"open"},
 {"name":"copy","started":9,"session_id":"open"},
 {"name":"build","role":"lane","owns_worktree":true,"dir":"/scratch"}],
 "history":[
 {"id":"again","session_id":"open","closed":99},
 {"id":"latest","session_id":"closed","closed":1700000000000},
 {"id":"older","session_id":"closed","closed":1699999999},
 {"id":"moved","session_id":"gone","moved_to":"studio"},
 {"id":"expired","session_id":"expired","resumable":false},
 {"id":"missing"},{"session_id":"unknown"},{"id":"foreign","host":"studio","session_id":"wrong"}]},
 {"id":"studio","reachable":true,"history":[{"id":"latest","session_id":"open","closed":1700000001}]}]}
"""

private func roster(_ host: String) -> String {
    """
    {"host":"\(host)","reachable":true,"accepts":["agent"],"capacity":{"slots":3,"used":1},
     "last":{"cwd":"/\(host)","runtime":"sample","account":"sample:work"},"agents":[
       {"runtime":"sample","account":"sample:work","installed":true,"signed_in":true,"models":[]},
       {"runtime":"other","account":"other:work","installed":true,"models":[],"default":true},
       {"runtime":"absent","account":"absent:work","installed":false,"models":[]}]}
    """
}

private let options = """
{"hosts":[\(roster("workshop")),\(roster("studio"))],"truncated_hosts":[]}
"""
private let projects = """
{"projects":[{"host":"workshop","path":"/Shared","last_used":1},
 {"host":"workshop","path":"/Shared","last_used":4,
  "last":{"runtime":"other","account":"other:work","model":"sample","effort":"high"}},
 {"host":"studio","path":"/Shared","last_used":3},
 {"host":"studio","path":"/shared","last_used":2}],"truncated_hosts":[]}
"""
private func accounts(signedIn: Bool = true, until: Int = 0) -> String {
    """
    {"accounts":[
      {"id":"sample:work","runtime":"sample","name":"work","default":false,"exhausted_until":\(until)},
      {"id":"other:work","runtime":"other","name":"work","default":true,"signed_in":\(signedIn)},
      {"id":"absent:work","runtime":"absent","name":"work","default":true}]}
    """
}

private func snapshot<T: Codable & Sendable>(_ json: String, failed: String? = nil) throws -> ReadResult<T> {
    let error = failed.map { WireError(kind: "partial", details: WireErrorDetails(hosts: [$0: WireError()])) }
    return ReadResult(value: try JSONDecoder().decode(T.self, from: Data(json.utf8)), warnings: [], partial: error, capabilities: [])
}

@MainActor
final class LaunchTests {
    private func directory(_ json: String = inventory) throws -> SessionDirectory {
        let status: ReadResult<StatusData> = try snapshot(json)
        return SessionDirectory(try require(status.value.hosts))
    }

    private func catalog() throws -> LaunchCatalog {
        var catalog = LaunchCatalog()
        catalog.sync(try directory(), enabled: true)
        try catalog.merge(snapshot(options) as ReadResult<LaunchOptions>)
        try catalog.merge(snapshot(projects) as ReadResult<Projects>)
        for host in ["studio", "workshop"] { try catalog.merge(snapshot(accounts()), on: host) }
        return catalog
    }

    func testSuggestions() throws {
        let directory = try directory()
        let target = try UnitReference(host: "workshop", unit: "design")
        let rows = RecentSession.suggestions(in: directory)
        try expectEqual(rows.map(\.id), [.archive(host: "studio", id: "latest"),
                                        .archive(host: "workshop", id: "latest"), .live(target)])
        try expectEqual(rows.last?.title, "Design")
        try expectEqual(RecentSession.suggestions(in: directory, limit: 1).count, 1)
        try expectTrue(RecentSession.suggestions(in: SessionDirectory()).isEmpty)
        let catalog = try catalog()
        try expectEqual(catalog.recentFolders.map { $0.host + $0.path },
                        ["workshop/Shared", "studio/Shared", "studio/shared", "studio/studio", "workshop/workshop"])
        let draft = NewThreadDraft(inheriting: target, in: directory)
        let selection = try require(draft.resolve(in: catalog, at: 100))
        try expectEqual(selection.folder.path, "/Shared")
        try expectEqual(selection.agent?.account, "other:work")
        try expectEqual(selection.previous?.effort, "high")
        let lane = try UnitReference(host: "workshop", unit: "build")
        try expectNil(NewThreadDraft(inheriting: lane, in: directory).path)
    }

    func testLateRefresh() throws {
        let cold = LaunchCatalog()
        var draft = NewThreadDraft()
        try expectNil(draft.resolve(in: cold, at: 100))
        var edited = draft
        edited.edit(.folder(LaunchFolder(host: "studio", path: "/Custom")), in: cold, at: 100)
        edited.edit(.worktree(true), in: cold, at: 100)
        edited.edit(.prompt(" keep this "), in: cold, at: 100)
        edited.edit(.account("other:work"), in: cold, at: 100)
        var catalog = try catalog()
        try expectTrue(draft.pristine)
        try expectEqual(draft.resolve(in: catalog, at: 100)?.folder.path, "/workshop")
        try expectEqual(draft.resolve(in: catalog, at: 100)?.agent?.account, "sample:work")
        try expectFalse(edited.pristine)
        try expectEqual(edited.resolve(in: catalog, at: 100)?.folder.path, "/Custom")
        try expectTrue(edited.worktree)
        try catalog.merge(snapshot(accounts(signedIn: false)), on: "studio")
        try expectEqual(edited.account, "other:work")
        try expectEqual(edited.resolve(in: catalog, at: 100)?.canStart, false)
        edited.edit(.host("workshop"), in: catalog, at: 100)
        try expectFalse(edited.worktree)
        try expectNil(edited.account)
        try expectEqual(edited.prompt, " keep this ")
        try expectEqual(edited.resolve(in: catalog, at: 100)?.folder.path, "/workshop")
        draft.edit(.prompt("Keep this"), in: catalog, at: 100)
        try catalog.merge(snapshot(accounts(signedIn: false, until: 200)), on: "workshop")
        try expectEqual(draft.resolve(in: catalog, at: 100)?.folder.host, "studio")
        draft.edit(.host("workshop"), in: catalog, at: 100)
        try expectEqual(draft.resolve(in: catalog, at: 100)?.canStart, false)
        try expectEqual(draft.resolve(in: catalog, at: 200)?.canStart, true)
    }

    func testEditsBeforeCatalog() throws {
        var catalog = LaunchCatalog()
        catalog.sync(try directory(), enabled: true)
        var prompt = NewThreadDraft(), worktree = NewThreadDraft()
        var host = NewThreadDraft(), account = NewThreadDraft()
        try expectEqual(prompt.resolve(in: catalog, at: 100)?.folder, LaunchFolder(host: "studio", path: "~"))
        prompt.edit(.prompt("First message"), in: catalog, at: 100)
        worktree.edit(.worktree(true), in: catalog, at: 100)
        host.edit(.host("studio"), in: catalog, at: 100)
        account.edit(.account("other:work"), in: catalog, at: 100)

        try catalog.merge(snapshot(options) as ReadResult<LaunchOptions>)
        try catalog.merge(snapshot(projects) as ReadResult<Projects>)
        try catalog.merge(snapshot(accounts()), on: "workshop")
        for draft in [prompt, worktree, account] {
            try expectNil(draft.host)
            try expectNil(draft.path)
            try expectEqual(draft.resolve(in: catalog, at: 100)?.folder, LaunchFolder(host: "workshop", path: "/workshop"))
        }
        try expectEqual(prompt.prompt, "First message")
        try expectTrue(worktree.worktree)
        try expectEqual(account.resolve(in: catalog, at: 100)?.agent?.account, "other:work")
        try expectNil(host.path)
        try expectEqual(host.resolve(in: catalog, at: 100)?.folder, LaunchFolder(host: "studio", path: "/studio"))
    }

    func testReadPriority() throws {
        let reads = MobileReads()
        let directory = try directory()
        let client = try ClientTests().client(GatedTransport())
        reads.sync(directory, client: client)
        defer { reads.cancelAll(in: directory) }
        let first = try UnitReference(host: "workshop", unit: "design")
        let next = try UnitReference(host: "workshop", unit: "copy")
        try expectNil(reads.start(host: first.host, kind: .peek, request: .peek(first), scheduled: true) {})
        try expectEqual(reads.loading, [.catalog(.options), .catalog(.projects)])
        _ = try require(reads.start(host: first.host, kind: .peek, request: .peek(first)) {})
        try expectEqual(reads.loading, [.catalog(.options), .peek(first)])
        _ = try require(reads.start(host: next.host, kind: .peek, request: .peek(next)) {})
        try expectEqual(reads.loading, [.catalog(.options), .peek(next)])
    }

    func testPartialCatalog() throws {
        var catalog = try catalog()
        let host = "workshop"
        try expectEqual(catalog.machines[host]?.freeSlots, 2)
        let limits = """
        {"accounts":[{"id":"sample:work","runtime":"sample","name":"work","default":true,
         "windows":[{"id":"day","used_percent":100,"observed_at":95,"resets_at":110}]}]}
        """
        try catalog.merge(snapshot(limits), on: host)
        try expectEqual(catalog.machines[host]?.canStart(at: 100), false)
        try expectEqual(catalog.machines[host]?.canStart(at: 110), true)
        let busy = #"{"complete":false,"accounts":[{"id":"sample:work","runtime":"sample","windows":[{"id":"day","used_percent":80,"observed_at":90,"resets_at":110}]}]}"#
        try catalog.merge(snapshot(busy), on: host, at: 100)
        try expectEqual(catalog.machines[host]?.accountsCurrent, false)
        try expectEqual(catalog.machines[host]?.accounts["sample:work"]?.exhausted_until, 110)
        try catalog.merge(snapshot(accounts(until: 200)), on: host)
        try expectEqual(catalog.machines[host]?.accountsCurrent, true)
        try expectEqual(catalog.machines[host]?.usableAgents(at: 100).map(\.account), ["other:work"])
        try catalog.merge(snapshot(options, failed: host) as ReadResult<LaunchOptions>)
        try expectEqual(catalog.machines[host]?.options?.last?.cwd, "/workshop")
        try expectEqual(catalog.machines[host]?.canStart(at: 100), false)
        try expectEqual(catalog.machines["studio"]?.canStart(at: 100), true)
        try catalog.merge(snapshot(options) as ReadResult<LaunchOptions>)
        try catalog.merge(snapshot(#"{"projects":[],"truncated_hosts":["workshop"]}"#) as ReadResult<Projects>)
        try expectEqual(catalog.machines[host]?.projects.count, 1)
        try expectEqual(catalog.machines["studio"]?.projects.count, 0)
        try expectEqual(catalog.machines[host]?.canStart(at: 100), false)
        try catalog.merge(snapshot(projects) as ReadResult<Projects>)
        catalog.sync(try directory(#"{"hosts":[{"id":"workshop","reachable":true,"capacity":{"slots":2,"used":2}}]}"#), enabled: true)
        try expectEqual(catalog.machines[host]?.freeSlots, 0)
        try expectEqual(catalog.machines[host]?.canStart(at: 100), false)
        catalog.sync(try directory(#"{"hosts":[{"id":"workshop","reachable":true,"stale_s":1}]}"#), enabled: true)
        try expectEqual(catalog.machines[host]?.canStart(at: 100), false)
        try expectEqual(catalog.machines[host]?.accounts.count, 3)
        try expectNil(catalog.machines["studio"])
    }

    func testOutputDuringWarm() async throws {
        let gate = GatedTransport()
        await gate.hold("launch-options")
        await gate.hold("projects")
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status": return reply(request, payload: statusFixture, groups: #"["launch-read"]"#)
            case "launch-options", "projects":
                _ = try await gate.data(for: request)
                return reply(request, payload: request.url?.lastPathComponent == "projects" ? projects : options)
            case "accounts": return reply(request, payload: accounts(), command: "accounts ls")
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "demo-token")
        await gate.waitFor("launch-options")
        await gate.waitFor("projects")
        try expectEqual(await transport.requests.count, 4)
        let target = try UnitReference(host: "workshop", unit: "planner")
        await store.loadOutput(target)
        try expectEqual(store.outputs[target]?.lines, ["Recent output"])
        try await gate.release("projects")
        try await gate.release("launch-options")
        try await eventually { !store.warmingCatalog }
        try expectEqual(store.launchCatalog.machines["workshop"]?.isCurrent, true)
        store.disconnect()
    }

    func testWarming() async throws {
        let enabled = LockedBox(false)
        let wrongHost = LockedBox(false)
        let gate = GatedTransport()
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                return reply(request, payload: statusFixture, groups: enabled.get() ? #"["launch-read"]"# : nil)
            case "launch-options": return reply(request, payload: options)
            case "projects": return reply(request, payload: projects)
            case "accounts":
                _ = try await gate.data(for: request)
                let payload = wrongHost.get() ? accounts(signedIn: false) : accounts()
                return reply(request, payload: payload, command: "accounts ls", host: wrongHost.get() ? "studio" : "workshop")
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "demo-token")
        store.warmLaunchCatalog()
        try expectEqual(await transport.requests.count, 2)
        enabled.set(true)
        await gate.hold("accounts")
        await store.refresh()
        await gate.waitFor("accounts")
        store.warmLaunchCatalog()
        try expectTrue(store.warmingCatalog)
        try expectEqual(store.launchCatalog.machines["workshop"]?.canStart(at: 100), false)
        try await gate.release("accounts")
        try await eventually { !store.warmingCatalog }
        try expectEqual(store.launchCatalog.machines["workshop"]?.canStart(at: 100), true)
        let changed = LockedBox(false)
        withObservationTracking { _ = store.launchCatalog } onChange: { changed.set(true) }
        await store.refresh()
        try expectFalse(changed.get())
        let requests = await transport.requests
        try expectTrue(requests.allSatisfy { $0.httpMethod == "GET" })
        try expectEqual(requests.compactMap(\.url).map(\.absoluteString).filter {
            !$0.hasSuffix("/status") && !$0.hasSuffix("/decisions")
        }.sorted(), ["accounts?host=workshop", "launch-options", "projects"].map { "https://controller.example/v1/" + $0 })
        wrongHost.set(true)
        store.warmLaunchCatalog()
        try await eventually { !store.warmingCatalog }
        try expectEqual(store.launchCatalog.machines["workshop"]?.canStart(at: 100), false)
        try expectEqual(store.launchCatalog.machines["workshop"]?.accounts["other:work"]?.signed_in, true)
        wrongHost.set(false)
        await gate.hold("accounts")
        store.warmLaunchCatalog()
        await gate.waitFor("accounts")
        store.setForeground(false)
        try await gate.release("accounts")
        store.warmLaunchCatalog()
        try expectFalse(store.warmingCatalog)
        try expectEqual(store.launchCatalog.machines["workshop"]?.canStart(at: 100), false)
        store.setForeground(true)
        try await eventually { store.launchCatalog.machines["workshop"]?.isCurrent == true }
        enabled.set(false)
        await store.refresh()
        try expectEqual(store.launchCatalog.machines["workshop"]?.isCurrent, false)
        store.disconnect()
        try expectTrue(store.launchCatalog.machines.isEmpty)
        await store.startDemo()
        try await eventually { !store.warmingCatalog }
        let demo = NewThreadDraft().resolve(in: store.launchCatalog, at: 100)
        try expectEqual(demo?.folder.path, "/demo/Garden")
        try expectEqual(demo?.canStart, true)
        await store.setDemoOffline(true)
        try expectEqual(NewThreadDraft().resolve(in: store.launchCatalog, at: 100)?.canStart, false)
        store.disconnect()
    }
}

private let pickerOptions = """
{"hosts":[{"host":"workshop","reachable":true,"accepts":["agent","orchestrator"],
 "capacity":{"slots":4,"used":1},"roster_at":100,"agents":[
 {"runtime":"sample","account":"sample:work","installed":true,"default":true,
  "default_model":"same","default_provider":"west","default_effort":"high","models":[
   {"id":"same","provider":"west","efforts":["low","high"],"hidden":false,"window":120000},
   {"id":"same","provider":"east","default_effort":"low","efforts":["low"],"hidden":false},
   {"id":"same","efforts":["high"],"hidden":false},
   {"id":"secret-model","provider":"east","efforts":[],"hidden":true}]},
 {"runtime":"absent","account":"absent:work","installed":false,"models":[]}
 ]}],"truncated_hosts":[]}
"""
private let pickerRoles = """
{"roles":[{"kind":"orchestrator","name":"planner","default_tier":"basic","runtime":"sample"},
          {"kind":"orchestrator","name":"privileged","requires_unattended":"required"},
          {"kind":"lane","name":"inspect"},{"kind":"unknown","name":"runner"},
          {"kind":"orchestrator","name":"issue","ref":{"type":"issue"}}]}
"""
private let pickerTiers = """
{"default":"basic","order":["review","basic"],"role_tiers":{"planner":"review"},
 "warnings":[{"code":"tier_limit_exceeded","message":"Check tier count","hint":"Remove old tiers"}],
 "tiers":[{"name":"basic","use":"Simple","source":"framework","model":{},"effort":{},"options":[]},
          {"name":"review","use":"Review changes","source":"override","model":{},"effort":{"sample":"low"},
           "options":[{"runtime":"absent","model":"first"},
                      {"runtime":"sample","model":"same","provider":"east"},
                      {"runtime":"sample","model":"same","provider":"west","effort":"high"}]}]}
"""

extension LaunchTests {
    private func pickerCatalog() throws -> LaunchCatalog {
        var catalog = try catalog()
        try catalog.merge(snapshot(pickerOptions) as ReadResult<LaunchOptions>)
        catalog.framework = try LaunchFramework(snapshot(pickerRoles), snapshot(pickerTiers))
        return catalog
    }

    func testModelIdentity() throws {
        var catalog = try pickerCatalog()
        var draft = NewThreadDraft(host: "workshop")
        func edit(_ action: NewThreadDraft.Edit) { draft.edit(action, in: catalog, at: 100) }
        func picker() throws -> LaunchPicker { try require(draft.resolve(in: catalog, at: 100)).picker }
        edit(.runtime("sample"))
        let options = try picker()
        try expectEqual(options.runtimes, ["sample"])
        try expectEqual(options.modelLabel, "Default (same · west)")
        try expectEqual(options.filters, ["runtime":"sample"])
        try expectTrue(options.hints.contains("Reported context"))
        try expectEqual(options.models.map(\.provider), ["west", "east", ""])
        try expectEqual(options.matching("EAST"), [options.models[1]])
        edit(.model(.listed(options.models[0])))
        edit(.effort("high"))
        try expectEqual(try picker().filters, ["runtime":"sample","model":"same","provider":"west","effort":"high"])
        edit(.model(.listed(options.models[1])))
        try expectEqual(draft.choices.effort, "")
        try expectEqual(try picker().filters?["provider"], "east")
        try expectTrue(try picker().hints.contains("Default effort · low"))
        edit(.model(.listed(options.models[2])))
        try expectEqual(try picker().filters?["provider"], "")
        edit(.model(.custom))
        edit(.provider("east"))
        for invalid in [" ", " demo", "demo ", "secret-model", "line\nbreak", String(repeating: "é", count: 513)] {
            edit(.custom(invalid))
            try expectNil(try picker().filters)
        }
        edit(.custom("demo-λ"))
        edit(.account("sample:work"))
        try expectEqual(try picker().filters, ["runtime":"sample","account":"sample:work","provider":"east","model":"demo-λ"])
        let signedOut = accounts().replacingOccurrences(of: #""exhausted_until":0"#, with: #""signed_in":false"#)
        try catalog.merge(snapshot(signedOut), on: "workshop")
        try expectEqual(try picker().models.map(\.provider), ["west", "east"])
        try expectTrue(try picker().hints.contains("signed out"))
        try expectEqual(try picker().filters?["provider"], "east")
        edit(.model(.automatic))
        try expectEqual(try picker().filters, ["runtime":"sample","account":"sample:work"])
        let nativeDefault = pickerOptions.replacingOccurrences(of: #""default_provider":"west""#, with: #""default_provider":null"#)
        try catalog.merge(snapshot(nativeDefault) as ReadResult<LaunchOptions>)
        try expectNil(try picker().filters)
        edit(.model(.listed(options.models[1])))
        try expectEqual(try picker().filters?["provider"], "east")
        try expectEqual(draft.resolve(in: catalog, at: 100)?.agent?.account, "sample:work")
        edit(.model(.automatic))
        try catalog.merge(snapshot(pickerOptions) as ReadResult<LaunchOptions>)
        let missing = #"{"providers":[{"id":"west","key_present":false}]}"#
        try catalog.merge(snapshot(signedOut), on: "workshop", providers: snapshot(missing))
        try expectNil(try picker().filters)
        try expectEqual(try picker().models, [options.models[1]])
        edit(.model(.listed(options.models[1])))
        try expectEqual(try picker().filters?["provider"], "east")
    }

    func testTierFilters() throws {
        let catalog = try pickerCatalog()
        var draft = NewThreadDraft(host: "workshop")
        func edit(_ action: NewThreadDraft.Edit) { draft.edit(action, in: catalog, at: 100) }
        func picker() throws -> LaunchPicker { try require(draft.resolve(in: catalog, at: 100)).picker }
        edit(.role("planner"))
        let options = try picker()
        try expectEqual(options.roles, ["agent","orchestrator","planner"])
        try expectEqual(options.tiers, ["review","basic"])
        try expectEqual(options.tierLabel, "Role default (review)")
        try expectEqual(options.filters, [:])
        try expectTrue(options.hints.contains("review (override)"))
        try expectTrue(options.hints.contains("Check tier count\nRemove old tiers"))
        try expectTrue(options.hints.contains("1. absent · first · Native · effort default\n2. sample · same · east · effort low\n3. sample · same · west · effort high"))
        edit(.runtime("sample"))
        edit(.model(.listed(ModelChoice(model: "same", provider: ""))))
        try expectNil(try picker().filters)
        try expectEqual(draft.resolve(in: catalog, at: 100)?.canStart, false)
        edit(.model(.listed(ModelChoice(model: "same", provider: "east"))))
        try expectEqual(try picker().filters, ["runtime":"sample", "model":"same", "provider":"east"])
        try expectEqual(draft.resolve(in: catalog, at: 100)?.canStart, true)
        edit(.runtime(""))
        edit(.tier("basic"))
        try expectEqual(try picker().filters, ["tier":"basic"])
        try expectTrue(try picker().hints.contains("basic (framework)"))
        edit(.tier("review"))
        try expectEqual(try picker().filters, ["tier":"review"])
        edit(.runtime("sample"))
        try expectEqual(try picker().filters, ["tier":"review", "runtime":"sample"])
        edit(.model(.listed(ModelChoice(model: "same", provider: ""))))
        try expectNil(try picker().filters)
        edit(.runtime(""))
        try expectEqual(try picker().filters, ["tier":"review"])
        edit(.tier("gone"))
        try expectNil(try picker().filters)
    }

    func testTierAvailability() throws {
        var catalog = try pickerCatalog()
        var draft = NewThreadDraft(host: "workshop")
        draft.edit(.role("planner"), in: catalog, at: 100)
        func selection(at time: Double = 100) throws -> NewThreadDraft.Selection {
            try require(draft.resolve(in: catalog, at: time))
        }
        let other = pickerRoles.replacingOccurrences(of: #""runtime":"sample""#, with: #""runtime":"other""#)
        catalog.framework = try LaunchFramework(snapshot(other), snapshot(pickerTiers))
        try expectNil(try selection().picker.filters)
        try expectFalse(try selection().canStart)

        catalog.framework = try LaunchFramework(snapshot(pickerRoles), snapshot(pickerTiers))
        let missing = #"{"providers":[{"id":"east","key_present":false},{"id":"west","key_present":false}]}"#
        try catalog.merge(snapshot(accounts()), on: "workshop", providers: snapshot(missing))
        try expectFalse(try selection().canStart)
        let native = pickerTiers.replacingOccurrences(of: #""runtime":"absent""#, with: #""runtime":"sample""#)
        catalog.framework = try LaunchFramework(snapshot(pickerRoles), snapshot(native))
        try catalog.merge(snapshot(accounts(until: 200)), on: "workshop", providers: snapshot(missing))
        try expectFalse(try selection().canStart)
        try expectTrue(try selection(at: 200).canStart)
    }

    func testPickerAvailability() throws {
        var catalog = try pickerCatalog()
        var draft = NewThreadDraft(host: "workshop")
        func edit(_ action: NewThreadDraft.Edit) { draft.edit(action, in: catalog, at: 100) }
        func selection(_ time: Double = 100) throws -> NewThreadDraft.Selection {
            try require(draft.resolve(in: catalog, at: time))
        }
        for role in ["privileged","inspect","runner","issue","gone"] {
            edit(.role(role))
            try expectFalse(try selection().canStart)
        }
        edit(.role("agent"))
        catalog.framework = try LaunchFramework(snapshot(#"{"roles":[]}"#), snapshot(#"{"order":[],"tiers":[],"role_tiers":{}}"#))
        try expectTrue(try selection().picker.hints.contains("No tiers configured"))
        try expectTrue(try selection().canStart)
        catalog.framework = nil
        try expectEqual(try selection().picker.roles, ["agent","orchestrator"])
        edit(.runtime("sample"))
        edit(.model(.listed(ModelChoice(model: "same", provider: "east"))))
        try expectFalse(try selection(701).canStart)
        try expectTrue(try selection(701).picker.hints.contains("stale"))
        edit(.model(.automatic))
        try expectTrue(try selection(701).canStart)
        try catalog.merge(snapshot(pickerOptions, failed: "workshop") as ReadResult<LaunchOptions>)
        try expectNil(try selection().picker.filters)
        edit(.host("studio"))
        try expectEqual(draft.choices.runtime, "")
        edit(.role("orchestrator"))
        try expectFalse(try selection().canStart)
    }

    func testPickerPermissions() async throws {
        let enabled = LockedBox(true)
        let transport = RecordingTransport { request in
            switch request.url?.lastPathComponent {
            case "status":
                let groups = enabled.get() ? #"["launch-read","framework-read","providers"]"# : #"["launch-read"]"#
                return reply(request, payload: statusFixture, groups: groups)
            case "roles": return reply(request, payload: pickerRoles, command: "role ls")
            case "tiers": return reply(request, payload: pickerTiers, command: "tiers ls")
            case "providers":
                return reply(request, payload: #"{"providers":[{"id":"east","key_present":false}]}"#, command: "providers ls")
            case "launch-options": return reply(request, payload: pickerOptions)
            case "projects": return reply(request, payload: projects)
            case "accounts": return reply(request, payload: accounts(), command: "accounts ls")
            default: return statusReply(request)
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false, transportFactory: { transport })
        await store.connect(serverURL: "https://controller.example", token: "demo-only")
        defer { store.disconnect() }
        try await eventually { !store.warmingCatalog }
        store.editThread(.runtime("sample"))
        store.editThread(.tier("review"))
        try expectEqual(store.threadSelection?.picker.providers, ["west"])
        try expectEqual(store.threadSelection?.picker.filters, ["tier":"review", "runtime":"sample"])
        store.reads.sync(store.directory, client: store.client, features: [.launchRead, .frameworkRead])
        try expectEqual(store.threadSelection?.picker.filters, ["tier":"review", "runtime":"sample"])
        try await eventually { !store.warmingCatalog }
        enabled.set(false)
        await store.refresh()
        try await eventually { !store.warmingCatalog }
        try expectNil(store.threadSelection?.picker.filters)
        try expectEqual(store.threadSelection?.picker.providers, ["east","west"])
        try expectTrue(store.threadSelection?.picker.tiers.isEmpty == true)
        let requests = await transport.requests
        for path in ["/v1/roles", "/v1/tiers", "/v1/providers"] {
            try expectEqual(requests.filter { $0.url?.path == path }.count, path == "/v1/providers" ? 1 : 2)
        }
        try expectTrue(requests.allSatisfy { $0.httpMethod == "GET" && $0.httpBody == nil })
    }

    func testPickerDemo() async throws {
        let connection = try Connection(serverURL: "https://demo.invalid", token: "demo-only")
        let demo = DemoTransport()
        let requests = try [CompanionRequest<LaunchRoles>.roles.encoded(for: connection),
                            CompanionRequest<LaunchTiers>.tiers.encoded(for: connection),
                            CompanionRequest<LaunchOptions>.launchOptions.encoded(for: connection)]
        try expectEqual(requests.compactMap { $0.url?.path }, ["/v1/roles","/v1/tiers","/v1/launch-options"])
        for request in requests {
            try expectTrue(request.httpMethod == "GET" && request.httpBody == nil && request.url?.query == nil)
            let data = try await demo.data(for: request).data
            for name in ["token","key","api_key","headers","credential","password","base_url","home"] {
                try expectFalse(String(decoding: data, as: UTF8.self).contains("\"\(name)\""))
            }
        }
        let store = MobileStore(credentials: MemoryCredentials(), automaticallyPoll: false)
        await store.startDemo()
        try await eventually { !store.warmingCatalog }
        store.editThread(.role("planner"))
        store.editThread(.tier("review"))
        let picker = try require(store.threadSelection?.picker)
        try expectEqual(picker.filters, ["tier":"review"])
        try expectTrue(picker.summary.contains("Runtime · Automatic"))
        store.editThread(.runtime("stub"))
        store.editThread(.model(.listed(ModelChoice(model: "sample-large", provider: "lab"))))
        try expectEqual(store.threadSelection?.picker.filters, ["tier":"review","runtime":"stub","provider":"lab","model":"sample-large"])
        await store.setDemoOffline(true)
        try expectNil(store.threadSelection?.picker.filters)
        store.disconnect()
    }
}
