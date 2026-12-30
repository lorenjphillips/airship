import Foundation
import SwiftUI

@MainActor final class LaunchRunner: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [[String]] = []
    var responses: [String: Envelope] = [:]
    var beforeReply: (() -> Void)?
    var held: Set<String> = []
    private(set) var waiting: [String: CheckedContinuation<Envelope, Never>] = [:]

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        let command = CLIArgs.command(args)
        let callback = beforeReply
        beforeReply = nil
        callback?()
        let key = host.map { command + "|" + $0 } ?? command
        if held.contains(key) {
            return await withCheckedContinuation { waiting[key] = $0 }
        }
        return responses[key] ?? responses[command] ?? .local("unknown_command", "unknown command " + command)
    }

    func release(_ key: String, returning response: Envelope) {
        held.remove(key)
        waiting.removeValue(forKey: key)?.resume(returning: response)
    }

    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached jobs") }
}

@main struct LaunchHarness {
    static let now: Double = 1_794_800_000

    static func models() -> [LaunchModel] {
        [LaunchModel(id: "alpha-large", label: "Alpha Large", efforts: ["low", "medium", "high"], hidden: false),
         LaunchModel(id: "alpha-small", label: "Alpha Small", efforts: ["low", "medium"], hidden: false),
         LaunchModel(id: "alpha-preview", label: "Alpha Preview", efforts: ["high"], hidden: true)]
    }

    static func agent(_ runtime: String, _ account: String, signedIn: Bool = true, installed: Bool = true) -> LaunchAgent {
        LaunchAgent(runtime: runtime, account: runtime + ":" + account, label: runtime, installed: installed, signed_in: signedIn, version: "1.0.0",
                    default_model: "alpha-large", default_effort: "high", models: models())
    }

    static func snapshot() -> LaunchSnapshot {
        var snapshot = LaunchSnapshot()
        snapshot.hosts = [
            LaunchHost(host: "studio", reachable: true, accepts: ["orchestrator", "agent", "lane"], capacity: LaunchCapacity(slots: 8, used: 2),
                       agents: [agent("claude", "default"), agent("claude", "team"), agent("codex", "default")],
                       last: LaunchLast(cwd: "/home/you/Projects/example-app", runtime: "claude", account: "claude:team", model: "alpha-small", effort: "low")),
            LaunchHost(host: "box-a", reachable: true, accepts: ["agent", "lane"], capacity: LaunchCapacity(slots: 2, used: 2),
                       agents: [agent("codex", "default"), agent("claude", "default", signedIn: false)],
                       last: LaunchLast(cwd: "/home/alice/work/service", runtime: "codex", account: "codex:default", model: "alpha-large", effort: "medium")),
            LaunchHost(host: "box-b", reachable: false),
        ]
        snapshot.projects = [
            ProjectEntry(host: "studio", path: "/home/you/Projects/example-app", name: "example-app", repository: true, branch: "main", last_used: now - 3600, uses: 9,
                         last: LaunchLast(runtime: "codex", account: "codex:default", model: "alpha-small", effort: "medium")),
            ProjectEntry(host: "studio", path: "/home/you/Projects/airframe", name: "airframe", repository: true, branch: "main", last_used: now - 86400 * 40, uses: 30),
            ProjectEntry(host: "box-a", path: "/home/alice/work/service", name: "service", repository: true, branch: "main", last_used: now - 7200, uses: 2),
            ProjectEntry(host: "box-a", path: "/home/alice/work/airship", name: "airship", repository: true, branch: "main"),
            ProjectEntry(host: "box-b", path: "/home/alice/work/app-server", name: "app-server", repository: true, last_used: now - 100, uses: 1),
        ]
        snapshot.accounts = ["studio": [
            RuntimeAccount(id: "claude:default", runtime: "claude", name: "default", home: nil, default: true, signed_in: true, email: "person@example.com", plan: "max",
                           windows: [AccountWindow(id: "5h", used_percent: 100, resets_at: now + 600)], exhausted_until: now + 600),
            RuntimeAccount(id: "claude:team", runtime: "claude", name: "team", home: "/home/you/.airship/accounts/claude-team", default: false, signed_in: true, email: "team@example.com", plan: "team",
                           windows: [AccountWindow(id: "5h", used_percent: 20, resets_at: now + 900)]),
            RuntimeAccount(id: "claude:spare", runtime: "claude", name: "spare", home: "/home/you/.airship/accounts/claude-spare", default: false, signed_in: false),
            RuntimeAccount(id: "codex:default", runtime: "codex", name: "default", home: nil, default: true, signed_in: true, plan: "plus", windows: [AccountWindow(id: "5h", used_percent: 55, resets_at: now + 900)]),
        ]]
        return snapshot
    }

    @MainActor static func waitFor(_ message: String, until ready: () -> Bool) async {
        let deadline = ContinuousClock.now + .seconds(3)
        while !ready() {
            precondition(ContinuousClock.now < deadline, message)
            await Task.yield()
        }
    }

    static func options(_ hosts: [String]) -> Envelope {
        .success(.object(["hosts": .array(hosts.map {
            .object(["host": .string($0), "agents": .array([.object(["runtime": .string("codex")])])])
        })]))
    }

    @MainActor static func checkPickerPublication() async {
        let runner = LaunchRunner()
        let catalog = LaunchCatalog(cache: nil)
        var cached = snapshot()
        cached.hosts[2].agents = [agent("codex", "cached")]
        catalog.replace(cached)
        runner.held = ["projects", "accounts ls|box-a"]
        var partial = options(["studio", "box-a"])
        partial.ok = false
        partial.error = CLIError(code: "partial")
        runner.responses["launch-options"] = partial
        runner.responses["accounts ls|studio"] = .success(.object(["accounts": .array([])]))
        catalog.refresh(runner: runner, inventory: ["studio", "box-a", "box-b"])
        await waitFor("Healthy options and accounts publish while projects and another account are held") {
            runner.waiting["projects"] != nil && runner.waiting["accounts ls|box-a"] != nil &&
                catalog.snapshot.host("studio")?.runtimes == ["codex"] &&
                catalog.snapshot.host("box-a")?.runtimes == ["codex"] && catalog.snapshot.accounts["studio"]?.isEmpty == true
        }
        precondition(catalog.snapshot.host("box-b")?.isReachable == false &&
                     catalog.snapshot.host("box-b")?.agents?.first?.account == "codex:cached",
                     "An omitted host keeps its cached agents and is marked stale")
        runner.release("projects", returning: .success(.object(["projects": .array([])])))
        await waitFor("Projects publish while an account read is held") { catalog.projects.isEmpty }
        precondition(catalog.refreshing, "An outstanding account read keeps the refresh active")
        runner.release("accounts ls|box-a", returning: .local("timeout", "No answer"))
        await catalog.settle()
    }

    @MainActor static func checkLegacyPublication(roster: Envelope, defaults: Envelope) async {
        let runner = LaunchRunner()
        let catalog = LaunchCatalog(cache: nil)
        let first = ["box-a", "studio", "box-b", "box-c"]
        runner.held = Set(first.map { "models ls|" + $0 })
        runner.responses["models defaults"] = defaults
        catalog.refresh(runner: runner, inventory: first + ["box-d"])
        await waitFor("Legacy reads start across several hosts") { runner.waiting.count == first.count }
        precondition(!runner.calls.contains { $0.prefix(2) == ["models", "ls"] && $0.contains("box-d") },
                     "A queued legacy read waits for a slot")
        runner.release("models ls|studio", returning: roster)
        await waitFor("The healthy legacy host publishes before the first host answers") {
            catalog.snapshot.host("studio")?.agent(runtime: "codex", account: "")?.default_model == "alpha-large" &&
                runner.calls.contains { $0.prefix(2) == ["models", "ls"] && $0.contains("box-d") }
        }
        for host in first where host != "studio" {
            runner.release("models ls|" + host, returning: .local("timeout", "No answer"))
        }
        await catalog.settle()
        precondition(catalog.projects.isEmpty, "A service without a project index leaves the finder on path completion")
    }

    @MainActor static func checkCoalescedRefresh() async {
        let runner = LaunchRunner()
        let catalog = LaunchCatalog(cache: nil)
        catalog.replace(snapshot())
        runner.held = ["launch-options"]
        runner.responses["projects"] = .success(.object(["projects": .array([
            .object(["host": .string("studio"), "path": .string("/work/old")]),
            .object(["host": .string("box-c"), "path": .string("/work/new")])
        ])]))
        catalog.refresh(runner: runner, inventory: ["studio"])
        await waitFor("First options request is held") { runner.waiting["launch-options"] != nil }
        await waitFor("Projects publish while options are held") { catalog.projects.map(\.path) == ["/work/old"] }
        catalog.refresh(runner: runner, inventory: ["studio", "box-b"], force: true)
        catalog.refresh(runner: runner, inventory: ["box-c"], force: true)

        let settled = Task {
            await catalog.settle()
            precondition(catalog.hosts.map(\.host) == ["box-c"] && catalog.projects.map(\.path) == ["/work/new"] &&
                         catalog.snapshot.accounts["studio"] == nil && !catalog.refreshing,
                         "Settle includes the forced follow-up and the picker reflects the newest inventory")
        }
        runner.release("launch-options", returning: options(["studio"]))
        runner.held.insert("launch-options")
        await waitFor("One follow-up options request is held") { runner.waiting["launch-options"] != nil }
        runner.release("launch-options", returning: options(["studio", "box-c"]))
        await settled.value
        precondition(runner.calls.filter { $0.first == "launch-options" }.count == 2 &&
                     runner.calls.filter { $0.first == "projects" }.count == 2, "Multiple forced requests coalesce into one follow-up")
    }

    @MainActor static func checkTypedProjects() async {
        let reply = #"""
        {"schema":"airship/v1","ok":false,"future":true,"warnings":[{"code":"limited","message":"Partial index","hint":"Retry"},42],
         "error":{"code":"partial","details":{"hosts":{"box-b":{"code":"unreachable"}}}},
         "data":{"projects":[false,{"host":"studio","path":"/work/fresh","uses":7.0,"branch":false,"future":1},
                             {"host":"studio","path":"/work/next","last":{"runtime":"codex","future":true}}]}}
        """#
        let bytes = Data((#"{"event":"starting"}"# + "\n" + reply.replacingOccurrences(of: "\n", with: " ")).utf8)
        guard let raw = CLIArgs.envelope(from: bytes),
              let typed = CLIArgs.envelope(from: bytes, as: CommandEnvelope<ProjectsData>.self) else {
            preconditionFailure("Expected a partial projects reply")
        }
        let rows = typed.data?.projects ?? []
        precondition(!typed.succeeded && typed.error?.details?["hosts"]?["box-b"]?["code"]?.string == "unreachable" &&
                     typed.warnings == [CLIWarning(code: "limited", message: "Partial index", hint: "Retry")] &&
                     rows == raw.data(as: ProjectsData.self)?.projects && rows.count == 2 &&
                     rows.first?.uses == 7 && rows.first?.branch == nil && rows.last?.runtime == "codex",
                     "A typed reply keeps partial errors, warnings and usable fields from lossy rows")
        let runner = LaunchRunner()
        let catalog = LaunchCatalog(cache: nil)
        catalog.replace(snapshot())
        runner.responses["launch-options"] = options(["studio", "box-a", "box-b"])
        runner.responses["projects"] = raw
        catalog.refresh(runner: runner, inventory: ["studio", "box-a", "box-b"])
        await catalog.settle()
        precondition(Set(catalog.index(labels: [:]).all(host: "studio").compactMap(\.path)) == ["/work/fresh", "/work/next"] &&
                     catalog.index(labels: [:]).all(host: "box-a").isEmpty &&
                     catalog.index(labels: [:]).all(host: "box-b").first?.name == "app-server",
                     "Partial projects replace answered hosts, including empty ones, and keep the failed host's cached projects")
    }
    @MainActor private static func settings(_ check: (Bool, String) -> Void) async throws {
        var form = AccountForm()
        form.name = "first"
        let submitted = form
        form.name = "second"
        form.added(submitted)
        check(form.name == "second", "A late success keeps the next account name")
        form.name = "first"
        form.added(submitted)
        check(form.name == "first", "Retyping the submitted name is still a new edit")
        let current = form
        form.added(current)
        check(form.name.isEmpty, "An untouched successful submission clears the name")

        var writes: [String] = []
        let model = Binding<String>(get: { writes.last ?? "initial" }, set: { writes.append($0) })
        var edit = CustomModelEdit()
        edit.begin(model.wrappedValue)
        check(edit.text == "initial", "The custom editor starts from the selected model")
        edit.text = ""
        for character in "custom-model" { edit.text.append(character) }
        check(writes.isEmpty, "Clearing and typing leave the live model binding untouched")
        edit.commit(to: model)
        edit.commit(to: model)
        check(writes == ["custom-model"], "Submitting publishes the complete model exactly once")
        edit.begin(model.wrappedValue)
        edit.commit(to: model)
        check(writes.count == 1, "Accepting an unchanged model leaves the preference alone")

        let cli = LaunchRunner(), reader = DefaultsReader()
        cli.responses["config get"] = .success(.object(["config": .object([:])]))
        let initial = reader.host
        reader.select(nil, local: "studio")
        await reader.load(cli, host: initial)
        check(cli.calls.isEmpty, "The initial empty task cannot read the newly selected machine")
        for host in ["studio", "box-a"] {
            if host == "box-a" { reader.select(host, local: "studio") }
            let roster = #"{"hosts":[{"id":"\#(host)","runtimes":{"claude":{"models":[{"id":"model-\#(host)"}]}}}]}"#
            cli.responses["models ls|" + host] = .success(try JSONDecoder().decode(JSONValue.self, from: Data(roster.utf8)))
            cli.responses["models defaults|" + host] = .success(.object(["host": .string(host)]))
            await reader.load(cli, host: reader.host)
            let expected = [["config", "get", "--json"], ["models", "ls", "--all", "--host", host, "--json"], ["models", "defaults", "--host", host, "--json"]]
            check(cli.calls.count == expected.count && expected.allSatisfy { cli.calls.contains($0) },
                  "Each Defaults visit reads config once and both model commands once on the selected machine")
            check(reader.models("claude").first?.id == "model-" + host && reader.defaults.host == host, "The roster and defaults follow the machine")
            cli.calls.removeAll()
        }
        reader.select(nil, local: "studio")
        await reader.load(cli, host: "box-a")
        check(cli.calls.isEmpty && reader.models("claude").isEmpty, "An obsolete task cannot load the remote roster for All hosts")
    }

    @MainActor static func main() async throws {
        try await checkTiers()
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ message: String) { precondition(value(), message); checks += 1 }

        try await settings { check($0, $1) }
        check(FuzzyMatch.score("air", in: "airship") != nil, "Prefix matches")
        check(FuzzyMatch.score("asp", in: "airship") != nil, "Subsequence matches")
        check(FuzzyMatch.score("xyz", in: "airship") == nil, "Missing letters reject")
        check(FuzzyMatch.score("airshipx", in: "airship") == nil, "A longer query rejects")
        check(FuzzyMatch.score("AIR", in: "airship") == FuzzyMatch.score("air", in: "AirShip"), "Matching ignores case")
        check(FuzzyMatch.score("", in: "anything") == 0, "An empty query matches everything")
        let prefix = FuzzyMatch.score("air", in: "airship") ?? 0, scattered = FuzzyMatch.score("air", in: "data-pipeline-router") ?? 0
        check(prefix > scattered, "A contiguous prefix outranks scattered letters")
        let boundary = FuzzyMatch.score("es", in: "example-service") ?? 0, inner = FuzzyMatch.score("es", in: "bestest") ?? 0
        check(boundary > inner, "Word starts outrank inner letters")
        check((FuzzyMatch.score("app", in: "app") ?? 0) > (FuzzyMatch.score("app", in: "app-server") ?? 0), "An exact name outranks a longer one")
        check(FuzzyMatch.score("a b", in: "alpha") == nil, "Every token must match")
        check(FuzzyMatch.score(FuzzyQuery("box-a air"), in: [FuzzyText("airship"), FuzzyText("~/work/airship"), FuzzyText("Box A box-a")], weights: ProjectIndex.weights) != nil, "Tokens may match different fields")

        let base = snapshot()
        let labels = ["studio": "Studio", "box-a": "Box A", "box-b": "Box B"]
        let index = ProjectIndex(projects: base.projects, labels: labels, now: now)
        check(index.search("air").first?.name == "airframe", "A used project outranks an unused one with a similar name")
        check(index.search("box-a air").first?.path == "/home/alice/work/airship", "The machine label narrows a query")
        check(index.search("air", host: "box-a").map(\.host) == ["box-a"], "A machine filter excludes other machines")
        check(index.search("zzz").isEmpty && index.search("  ").isEmpty, "No match and blank queries return nothing")
        check(index.recents(limit: 3).map(\.name) == ["example-app", "airframe", "service"], "Recents rank by decayed use")
        check(index.recents(host: "studio").map(\.name) == ["example-app", "airframe"], "Recents filter by machine")
        check(index.all(host: "box-a", excluding: ["/home/alice/work/service"]).map(\.name) == ["airship"], "Machine listing skips shown recents")
        check(ProjectIndex.frecency(uses: 4, lastUsed: now - 14 * 86400, now: now) == 2, "Use counts halve every fourteen days")
        check(ProjectIndex.frecency(uses: 4, lastUsed: nil, now: now) == 0, "Never-used projects have no recency")

        let suggested = NewThreadSuggestions.folders(index: index, snapshot: base, limit: 6)
        check(suggested.map(\.name) == ["example-app", "airframe", "service", "app-server"], "Folder suggestions rank used projects and repeat none")
        var sparse = base; sparse.projects = []
        let fallback = NewThreadSuggestions.folders(index: ProjectIndex(projects: [], labels: labels, now: now), snapshot: sparse)
        check(fallback.map(\.path) == ["/home/you/Projects/example-app", "/home/alice/work/service"] && fallback.map(\.host) == ["studio", "box-a"], "Without projects each machine's last folder is suggested")
        check(NewThreadSuggestions.folders(index: index, snapshot: base, limit: 2).count == 2, "Folder suggestions are capped")
        let units: [(String, Unit)] = [
            ("studio", Unit(title: "Plan the release", name: "release", activity: "idle", since: now - 60, session_id: "s-1", dir: "/home/you/Projects/example-app", started: now - 9000)),
            ("studio", Unit(name: "helper", activity: "working", since: now - 5, parent: "release")),
            ("box-a", Unit(name: "finished", activity: "done", since: now - 10)),
        ]
        let history: [(String, HistoryEntry)] = [
            ("studio", HistoryEntry(id: "h-1", name: "release", session_id: "s-1", closed: now - 30)),
            ("box-a", HistoryEntry(title: "Fix the importer", id: "h-2", name: "importer", role: "agent", cwd: "/home/alice/work/service", session_id: "s-2", closed: (now - 600) * 1000)),
            ("box-a", HistoryEntry(id: "h-3", name: "older", role: "orchestrator", session_id: "s-3", closed: now - 86400)),
            ("box-a", HistoryEntry(id: "h-4", name: "moved", session_id: "s-4", closed: now - 20, moved_to: "studio")),
            ("box-b", HistoryEntry(id: "h-5", name: "lost", session_id: "s-5", closed: now - 10, resumable: false)),
            ("studio", HistoryEntry(id: "h-6", name: "build-7", role: "lane", session_id: "s-6", closed: now - 15)),
            ("studio", HistoryEntry(id: "h-7", name: "command", role: "agent", closed: now - 12)),
            ("studio", HistoryEntry(id: "h-8", name: "blank", role: "agent", session_id: "", closed: now - 11)),
        ]
        let sessions = NewThreadSuggestions.sessions(units: units, history: history)
        check(sessions.map(\.id) == ["unit:studio:release", "history:box-a:h-2", "history:box-a:h-3"], "Continue lists open threads and resumable sessions, newest first")
        let reaped = (0..<8).map { ("studio", HistoryEntry(id: "h-lane-\($0)", name: "lane-\($0)", role: "lane", session_id: "s-lane-\($0)", closed: now - Double($0))) }
        check(NewThreadSuggestions.sessions(units: units, history: reaped + history).map(\.id) == sessions.map(\.id), "Closed lanes and rows without a native session never reach Continue")
        check(sessions.first?.title == "Plan the release" && sessions.first?.isLive == true && sessions[1].title == "Fix the importer" && sessions[1].folder == "/home/alice/work/service", "Suggestions carry titles and folders")
        check(NewThreadSuggestions.sessions(units: units, history: history, limit: 1).count == 1 && NewThreadSuggestions.sessions(units: [], history: []).isEmpty, "Continue is capped and may be empty")
        let repeated = [("box-a", HistoryEntry(title: "Fix the importer", id: "h-2b", name: "importer", role: "agent", session_id: "s-2", closed: now - 300)),
                        ("box-b", HistoryEntry(id: "h-2c", name: "importer", role: "agent", session_id: "s-2", closed: now - 400))]
        check(NewThreadSuggestions.sessions(units: units, history: history + repeated).map(\.id) == ["unit:studio:release", "history:box-a:h-2b", "history:box-b:h-2c", "history:box-a:h-3"],
              "A session closed twice is offered once per machine, from its latest close")

        func thread(_ name: String, connected: Bool = true) -> SuggestionItem {
            NewThreadSuggestions.item(SessionSuggestion(host: "box-a", name: name, title: name, folder: "/srv/service", time: now - 3 * 86400, historyID: name), label: "Box A", stale: !connected, connected: connected, now: now)
        }
        func place(_ name: String, reachable: Bool = true) -> SuggestionItem {
            NewThreadSuggestions.item(ProjectEntry(host: "studio", path: "/srv/" + name, name: name, last_used: now - 300), label: "Studio", reachable: reachable, target: LaunchTarget(host: "studio", cwd: "/srv/x"), now: now)
        }
        let threads = [thread("a"), thread("b")], places = [place("x"), place("y"), place("z")]
        let ids = (threads + places).map(\.id)
        func step(_ current: Int?, _ key: SuggestionMove) -> Int? {
            NewThreadSuggestions.move(current.map { ids[$0] }, key, sessions: threads, folders: places).flatMap { ids.firstIndex(of: $0) }
        }
        check(Set(ids).count == 5, "Every suggestion has its own identity")
        check(step(nil, .down) == 0 && step(nil, .up) == nil && step(0, .up) == nil && step(4, .down) == 4 && step(1, .down) == 2, "Arrows walk the suggestions and return to the message")
        check(step(1, .right) == 3 && step(4, .left) == 1 && step(2, .right) == 2 && step(0, .left) == 0, "Left and right switch groups")
        check(NewThreadSuggestions.move(nil, .down, sessions: [], folders: []) == nil && NewThreadSuggestions.move(ids[2], .left, sessions: [], folders: places) == ids[2], "Empty groups are skipped")
        check(NewThreadSuggestions.move(ids[0], .down, sessions: threads.reversed(), folders: places) == ids[2] && NewThreadSuggestions.move("gone", .down, sessions: threads, folders: places) == ids[0], "The highlight follows its row when the list re-sorts")
        let fenced = [thread("a", connected: false), thread("b")], far = [place("x", reachable: false), place("y"), place("z", reachable: false)]
        func skip(_ current: String?, _ key: SuggestionMove) -> String? { NewThreadSuggestions.move(current, key, sessions: fenced, folders: far) }
        check(skip(nil, .down) == ids[1] && skip(ids[1], .down) == ids[3] && skip(ids[3], .down) == ids[3] && skip(ids[3], .up) == ids[1] && skip(ids[1], .up) == nil && skip(ids[3], .left) == ids[1], "Arrows skip rows that cannot be chosen")
        check(fenced[0].blocked == "Not connected to Box A" && far[0].blocked == "Studio is not reachable" && fenced[1].blocked == nil && fenced[0].detail.hasSuffix("not connected"), "Blocked rows carry the reason they refuse")
        let live = SessionSuggestion(host: "box-a", name: "a", title: "a", folder: "", time: now, historyID: nil)
        check(NewThreadSuggestions.item(live, label: "Box A", stale: true, connected: false, now: now).blocked == nil, "An open thread can be shown while its machine is disconnected")
        check(threads[0].trailing == "3d" && threads[0].spoken == "a, Box A · service, closed 3 days ago" && places[1].spoken == "y, Studio · /srv/y, used 5 minutes ago" && places[0].checked && places[0].spoken.hasSuffix("current folder"), "Rows are spoken in full words")
        check([30.0, 60, 7200, 7_776_000].map { NewThreadSuggestions.spokenAge(now - $0, now: now) } == ["just now", "1 minute ago", "2 hours ago", "3 months ago"] && NewThreadSuggestions.spokenAge(nil, now: now) == nil, "Spoken ages have no abbreviations")

        var large: [ProjectEntry] = []
        for number in 0..<6000 {
            large.append(ProjectEntry(host: number % 3 == 0 ? "studio" : number % 3 == 1 ? "box-a" : "box-b",
                                      path: "/home/you/work/group-\(number % 40)/service-\(number)-component", name: "service-\(number)-component",
                                      repository: true, last_used: number % 7 == 0 ? now - Double(number) * 60 : nil, uses: number % 5))
        }
        let big = ProjectIndex(projects: large, labels: labels, now: now)
        var slowest = 0.0
        for query in ["s", "serv", "svc59", "box-a comp", "group-12 4821", "zzzz"] {
            let start = DispatchTime.now().uptimeNanoseconds
            let hits = big.search(query, limit: 50)
            let elapsed = Double(DispatchTime.now().uptimeNanoseconds - start) / 1_000_000
            slowest = max(slowest, elapsed)
            check(hits.count <= 50, "Search results are capped")
        }
        check(slowest < 6, "Searching 6000 projects takes a few milliseconds (slowest \(slowest) ms)")
        check(big.search("service-4821-component").first?.name == "service-4821-component", "An exact name wins among 6000")

        check(ProjectPath.abbreviated("/home/you/Projects/app") == "~/Projects/app" && ProjectPath.abbreviated("/Users/you") == "~", "Home folders abbreviate")
        check(ProjectPath.abbreviated("/srv/data") == "/srv/data" && ProjectPath.abbreviated("") == "~", "Other paths stay absolute")
        check(ProjectPath.name("/home/you/Projects/app") == "app" && ProjectPath.name("~") == "Home", "Folder names come from the last component")
        check(ProjectPath.looksLikePath("~/wo") && ProjectPath.looksLikePath("/srv") && !ProjectPath.looksLikePath("air"), "Path queries start with a slash or tilde")
        check(ProjectPath.split("~/work/de") == ("~/work", "de") && ProjectPath.split("~") == ("~", "") && ProjectPath.split("/sr") == ("/", "sr"), "Path queries split into folder and prefix")
        check(ProjectPath.age(now - 120, now: now) == "2m" && ProjectPath.age(now - 7200, now: now) == "2h" && ProjectPath.age(now - 3 * 86400, now: now) == "3d" && ProjectPath.age(nil, now: now) == nil, "Ages are compact")
        check(ProjectFolderPath.normalized("~/project/../work/") == "~/work", "Normalization keeps the home token")

        let initial = LaunchResolver.initial(snapshot: base, local: "studio")
        check(initial == LaunchTarget(host: "studio", cwd: "/home/you/Projects/example-app", runtime: "claude", account: "claude:team", model: "alpha-small", effort: "low"), "A first draft restores the local machine's last configuration whole")
        var remembered = base; remembered.last = LaunchTarget(host: "box-a", cwd: "/home/alice/work/service", runtime: "codex", account: "codex:default", model: "alpha-small", effort: "medium")
        check(LaunchResolver.initial(snapshot: remembered, local: "studio") == remembered.last, "The last used configuration is restored whole")
        let inherited = LaunchResolver.initial(snapshot: remembered, local: "studio", inherit: ("studio", "/home/you/Projects/example-app"))
        check(inherited.host == "studio" && inherited.runtime == "codex" && inherited.model == "alpha-small" && inherited.effort == "medium", "A thread's folder brings that project's last agent and model")
        let saved = LaunchTarget(host: "studio", cwd: "/tmp/x", runtime: "codex", account: "codex:default", model: "alpha-small")
        check(LaunchResolver.initial(snapshot: remembered, local: "studio", saved: saved) == saved, "A saved draft wins over the last configuration")
        check(LaunchResolver.initial(snapshot: LaunchSnapshot(), local: "studio") == LaunchTarget(host: "studio", cwd: "~"), "An empty catalog still yields a usable draft")
        check(LaunchResolver.initial(snapshot: LaunchSnapshot(), local: nil).host == "local", "Without inventory the draft targets the local service")

        func repair(_ target: LaunchTarget, from previous: LaunchTarget?) -> LaunchTarget { LaunchResolver.repair(target, previous: previous, snapshot: base, local: "studio", now: now) }
        let start = LaunchTarget(host: "studio", cwd: "/home/you/Projects/example-app", runtime: "claude", account: "claude:team", model: "alpha-small", effort: "low")
        check(repair(start, from: start) == start, "A valid target is unchanged")
        var moved = start; moved.host = "box-a"; moved.cwd = "/home/alice/work/service"
        let onRemote = repair(moved, from: start)
        check(onRemote.runtime == "codex" && onRemote.account == "codex:default" && onRemote.model == "alpha-small" && onRemote.cwd == "/home/alice/work/service", "Changing machine keeps the folder and model and moves off an agent that is signed out there")
        var both = base; both.hosts[1].agents = [agent("codex", "default"), agent("claude", "default")]
        let kept = LaunchResolver.repair(moved, previous: start, snapshot: both, local: "studio", now: now)
        check(kept.runtime == "claude" && kept.account == "claude:default", "Changing machine keeps a runtime that is usable there")
        var missing = start; missing.host = "gone"
        check(repair(missing, from: start).host == "studio" && repair(missing, from: start).cwd == "/home/you/Projects/example-app", "An unknown machine falls back to the local one and its folder")
        var switched = start; switched.runtime = "codex"
        let codex = repair(switched, from: start)
        check(codex.account == "codex:default" && codex.model == "alpha-small" && codex.effort == "low", "Changing runtime picks its account and keeps a model both runtimes offer")
        var crossed = LaunchTarget(host: "studio", cwd: "/tmp/x", runtime: "claude", account: "claude:default"); crossed.runtime = "codex"
        check(repair(crossed, from: LaunchTarget(host: "studio", cwd: "/tmp/x", runtime: "claude", account: "claude:default")).account == "codex:default", "An account never carries over to another runtime")
        var odd = start; odd.runtime = "codex"; odd.model = "claude-only"
        check(repair(odd, from: start).model.isEmpty, "A model the new runtime lacks falls back to its default")
        var custom = start; custom.model = "custom-id"
        check(repair(custom, from: start).model == "custom-id", "A typed model id survives while the agent is unchanged")
        var effort = start; effort.model = "alpha-preview"; effort.effort = "low"
        check(repair(effort, from: start).effort.isEmpty, "An effort the model lacks falls back to default")
        var exhausted = start; exhausted.account = "claude:default"
        check(repair(exhausted, from: start).account == "claude:default", "An explicit account choice is kept even when exhausted")
        var blank = LaunchTarget(host: "box-a"); blank.runtime = "claude"
        let filled = repair(blank, from: nil)
        check(filled.cwd == "/home/alice/work/service" && filled.runtime == "codex" && filled.account == "codex:default", "Blank fields fill from the machine's last use and a signed-in agent")
        check(LaunchResolver.effectiveModel(LaunchTarget(), agent: agent("codex", "default")) == "alpha-large" && LaunchResolver.effectiveEffort(LaunchTarget(effort: "low"), agent: agent("codex", "default")) == "low", "Empty choices display the agent defaults")

        check(LaunchResolver.issue(start, snapshot: base) == nil, "A healthy target has no issue")
        check(LaunchResolver.issue(LaunchTarget(host: "box-b", runtime: "codex"), snapshot: base) == .unreachable, "Unreachable machines are flagged")
        check(LaunchResolver.issue(LaunchTarget(host: "box-a", runtime: "codex", account: "codex:default"), snapshot: base) == .full, "Full machines are flagged")
        var roomy = base; roomy.hosts[1].capacity = LaunchCapacity(slots: 4, used: 1)
        check(LaunchResolver.issue(LaunchTarget(host: "box-a", runtime: "claude", account: "claude:default"), snapshot: roomy) == .signedOut, "Signed-out agents are flagged")
        check(LaunchResolver.role(accepts: ["agent", "lane"]) == "agent" && LaunchResolver.role(accepts: nil) == "orchestrator" && LaunchResolver.role(accepts: ["orchestrator", "agent"]) == "orchestrator", "The role follows what the machine accepts")
        check(LaunchResolver.multipleAccounts(base, host: "studio", runtime: "claude") && !LaunchResolver.multipleAccounts(base, host: "studio", runtime: "codex"), "Account choice appears only with more than one account")
        check(LaunchResolver.alternative(to: "claude:default", runtime: "claude", host: "studio", snapshot: base, now: now)?.id == "claude:team", "The limit card offers the signed-in account with the most headroom")
        check(LaunchResolver.alternative(to: "codex:default", runtime: "codex", host: "studio", snapshot: base, now: now) == nil, "No alternative exists with one account")

        let argv = start.argv(role: "orchestrator", requestID: "request-1", prompt: "Fix the build", multipleAccounts: true)
        check(argv == ["start", "example-app-ee1", "--role", "orchestrator", "--host", "studio", "--runtime", "claude", "--account", "team", "--cwd", "/home/you/Projects/example-app", "--model", "alpha-small", "--provider", "", "--effort", "low", "--request-id", "request-1", "--prompt", "Fix the build"], "Start is one command with account, request id and prompt")
        let idle = LaunchTarget(host: "box-a", runtime: "codex", account: "codex:default", worktree: true).argv(role: "agent", requestID: nil, prompt: "  ", multipleAccounts: false)
        check(idle == ["start", "--role", "agent", "--host", "box-a", "--runtime", "codex", "--cwd", "~", "--worktree", "--idle"], "A blank prompt starts idle and a single account is implicit")
        check(CLIArgs.full(argv, host: nil).contains("--request-id") && CLIArgs.full(["start", "--prompt", "--weird"], host: nil).contains("--prompt=--weird"), "Valued options keep dash-leading values attached")
        check(CLIArgs.timeout(for: argv) == 120, "Start keeps the long timeout")
        let decoded = try? JSONDecoder().decode(LaunchTarget.self, from: Data(#"{"host":"studio"}"#.utf8))
        check(decoded == LaunchTarget(host: "studio"), "Saved targets tolerate missing fields")

        var merged = base
        merged.merge(hosts: [LaunchHost(host: "studio", reachable: false, error: CLIError(code: "unreachable", message: "down")), LaunchHost(host: "box-a", reachable: true, agents: [agent("codex", "default")])])
        check(merged.host("studio")?.agents?.count == 3 && merged.host("studio")?.isReachable == false, "An unreachable machine keeps its cached agents")
        check(merged.host("box-a")?.agents?.count == 1 && merged.host("box-b") == nil, "Answering machines replace their rows and removed machines disappear")
        merged.merge(projects: [ProjectEntry(host: "box-a", path: "/home/alice/new", name: "new")], answered: ["box-a"])
        check(merged.projects.filter { $0.host == "box-a" }.map(\.name) == ["new"] && merged.projects.contains { $0.host == "studio" }, "Projects refresh per answering machine")

        let cache = URL(fileURLWithPath: CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : NSTemporaryDirectory() + "launch-harness-\(UUID().uuidString).json")
        try? FileManager.default.removeItem(at: cache)
        let runner = LaunchRunner()
        let options = JSONValue.object(["hosts": .array([
            .object(["host": .string("studio"), "reachable": .bool(true), "agents": .array([.object(["runtime": .string("codex"), "account": .string("codex:default"), "default_model": .string("alpha-large"),
                                                                                                     "models": .array([.object(["id": .string("alpha-large"), "label": .string("Alpha Large"), "efforts": .array([.string("high")])])])])])]),
            .object(["host": .string("box-b"), "reachable": .bool(false), "error": .object(["code": .string("unreachable"), "message": .string("no answer")])]),
        ])])
        var partial = Envelope.success(options, command: "launch-options"); partial.ok = false
        partial.error = CLIError(kind: "transport", code: "partial", message: "1 host did not answer")
        runner.responses["launch-options"] = partial
        runner.responses["projects"] = .success(.object(["projects": .array([.object(["host": .string("studio"), "path": .string("/home/you/Projects/app"), "name": .string("app"), "uses": .number(2), "last_used": .number(now)])])]), command: "projects")
        runner.responses["accounts ls|studio"] = .success(.object(["accounts": .array([.object(["id": .string("codex:default"), "runtime": .string("codex"), "name": .string("default"), "signed_in": .bool(true)])])]), command: "accounts ls")
        let catalog = LaunchCatalog(cache: cache)
        check(catalog.hosts.isEmpty, "A missing cache starts empty")
        catalog.refresh(runner: runner, inventory: ["studio", "box-b"])
        await catalog.settle()
        check(catalog.hosts.map { $0.host ?? "" } == ["studio", "box-b"] && catalog.snapshot.host("box-b")?.isReachable == false, "A partial answer still lists every machine")
        check(catalog.projects.count == 1 && catalog.snapshot.accounts["studio"]?.count == 1, "Projects and accounts load with the options")
        check(runner.calls.filter { $0.first == "accounts" }.count == 1, "Accounts are read only from reachable machines")
        let callCount = runner.calls.count
        catalog.refresh(runner: runner, inventory: ["studio"])
        await catalog.settle()
        check(runner.calls.count == callCount, "A fresh catalog does not re-read")
        catalog.remember(LaunchTarget(host: "studio", cwd: "/home/you/Projects/app", runtime: "codex"))
        let reopened = LaunchCatalog(cache: cache)
        await reopened.settleRestoration()
        check(reopened.snapshot == catalog.snapshot && reopened.snapshot.last?.cwd == "/home/you/Projects/app", "The catalog and last target persist to disk")
        check(reopened.index(labels: labels).search("app").count == 1, "A restored catalog is searchable before any read")
        let held = HeldCacheRead(cache.lastPathComponent)
        let scoped = LaunchCatalog(cache: cache, read: { held.read($0) })
        await held.wait()
        scoped.restrictCache(to: ["box-b"])
        held.release()
        await scoped.settleRestoration()
        check(scoped.hosts.compactMap(\.host) == ["box-b"] && scoped.projects.isEmpty &&
              scoped.snapshot.accounts.isEmpty && scoped.snapshot.last == nil, "A late catalog respects the live machine list")
        let delayed = HeldCacheRead(cache.lastPathComponent)
        let refreshing = LaunchCatalog(cache: cache, read: { delayed.read($0) })
        await delayed.wait()
        let currentRunner = LaunchRunner()
        currentRunner.responses["launch-options"] = .success(.object(["hosts": .array([.object(["host": .string("current"), "agents": .array([])])])]))
        refreshing.refresh(runner: currentRunner, inventory: ["current"])
        await refreshing.settle()
        check(refreshing.hosts.first?.host == "current", "Refresh completes while the cache is still held")
        delayed.release()
        await refreshing.settleRestoration()
        check(refreshing.hosts.compactMap(\.host) == ["current"] && refreshing.projects.isEmpty &&
              refreshing.snapshot.last == nil, "A late cache cannot overwrite fresh options or repopulate old projects")
        let memory = LaunchCatalog(cache: nil)
        memory.remember(LaunchTarget(host: "studio"))
        check(LaunchCatalog(cache: nil).snapshot.last == nil, "Without a cache path nothing is written")

        let roster = Envelope.success(.object(["hosts": .array([.object(["id": .string("studio"), "runtimes": .object(["codex": .object(["installed": .bool(true), "logged_in": .bool(true),
            "models": .array([.object(["id": .string("alpha-large"), "label": .string("Alpha Large"), "efforts": .array([.string("high")])])])])])])])]), command: "models ls")
        let defaults = Envelope.success(.object(["runtimes": .object(["codex": .object(["default": .object(["model": .string("alpha-large"), "effort": .string("high")])])])]), command: "models defaults")
        await checkPickerPublication()
        await checkLegacyPublication(roster: roster, defaults: defaults)
        await checkCoalescedRefresh()
        await checkTypedProjects()
        try? FileManager.default.removeItem(at: cache)

        var state = FinderState()
        let items = [FinderItem(id: "a", title: "Alpha"), FinderItem(id: "b", title: "Beta", disabledReason: "Unreachable"), FinderItem(id: "c", title: "Gamma")]
        state.settle(items)
        check(state.current(items)?.id == "a", "The first selectable row starts highlighted")
        state.move(1, in: items)
        check(state.current(items)?.id == "c", "Arrow keys skip rows that cannot be chosen")
        state.move(1, in: items)
        check(state.current(items)?.id == "a", "Selection wraps")
        state.index = 1; state.settle(items)
        check(state.current(items)?.id == "c", "A disabled highlight moves to the next row")
        state.cycleTab(1, count: 3); state.cycleTab(1, count: 3); state.cycleTab(1, count: 3)
        check(state.tab == 0 && state.index == 0, "Tab cycles sections and resets the highlight")
        var changed = items
        changed[0].disabledReason = "Full"
        state.settle(changed)
        check(state.current(changed)?.id == "c", "An existing row becoming unavailable moves the highlight")
        changed[2].disabledReason = "Full"
        state.settle(changed)
        check(state.current(changed) == nil, "No disabled row can be confirmed")
        changed[1].disabledReason = nil
        state.settle(changed)
        check(state.current(changed)?.id == "b", "An existing row becoming available restores selection")
        check(!state.handleTab(1, count: 0, completion: nil) && !state.handleTab(-1, count: 1, completion: ""), "Unused Tab and Backtab reach AppKit")
        check(state.handleTab(-1, count: 3, completion: nil) && state.tab == 2, "Backtab wraps to the last section")
        let path = "~/🛩️/e\u{301}/"
        check(state.handleTab(1, count: 3, completion: path) && state.query == path && state.tab == 2, "A completion takes precedence over cycling")
        check(FinderField.endCaret(path) == NSRange(location: (path as NSString).length, length: 0), "The field editor places the caret after composed text")
        let search = HistorySearch()
        search.query = " \t\n "
        check(!search.canSearch, "Whitespace cannot submit a history search")
        search.query = "  signal  "
        check(search.canSearch, "A padded search term can be submitted")
        search.loading = true
        check(!search.canSearch, "A pending search prevents duplicate submission")
        state.settle([])
        check(state.current([]) == nil, "An empty list has no selection")
        check(FinderState.filter(items, query: "gam").map(\.id) == ["c"] && FinderState.filter(items, query: "").count == 3, "Rows filter by fuzzy title")

        let rows = AgentRows.items(host: "studio", snapshot: base, selected: ("claude", "claude:team"), now: now)
        check(rows.map(\.title) == ["Claude Code · default", "Claude Code · team", "Codex"], "The account appears only where a runtime has several")
        check(rows[1].checked && !rows[0].checked && rows[0].detail?.hasPrefix("resets") == true && rows[0].meter == 100, "Rows show the selection, usage and reset time")
        check(AgentRows.items(host: "box-a", snapshot: base, selected: ("codex", "codex:default"), now: now).last?.detail == "Signed out", "Signed-out agents say so")
        check(AgentRows.items(host: "studio", snapshot: base, runtime: "claude", selected: ("claude", "claude:team"), now: now).count == 2, "A thread lists only its own runtime's accounts")
        check(AgentRows.parse("codex|codex:work") == ("codex", "codex:work"), "Agent rows round-trip their id")
        let providerAgent = LaunchAgent(runtime: "codex", signed_in: false, default_model: "shared", default_provider: "endpoint", models: [LaunchModel(id: "shared", label: "Native", efforts: ["high"]), LaunchModel(id: "shared", label: "Custom", provider: "endpoint", provider_name: "Example")])
        check(providerAgent.usable, "A custom provider default keeps a signed-out native runtime available")
        let providerRows = ModelRows.items(agent: providerAgent, selected: "shared", provider: "endpoint", effort: "", defaultTitle: "Default", query: "")
        check(Set(providerRows.map(\.id)).count == 3, "Provider models have distinct picker identities")
        check(providerRows.filter(\.checked).map(\.title) == ["Custom"], "Only the selected provider model is checked")
        let picked = ModelRows.selection(providerRows.last?.id ?? "", agent: providerAgent)
        check(picked.model == "shared" && picked.provider == "endpoint", "Picker preserves provider and model")
        let sections = ModelRows.sections(agent: providerAgent, selected: "shared", provider: "endpoint", effort: "", defaultTitle: "Default", query: "")
        check(sections.last?.title == "Example", "Provider models appear under the provider name")
        let missingSections = ModelRows.sections(agent: providerAgent, selected: "missing-model", provider: "endpoint", effort: "", defaultTitle: "Default", query: "missing")
        check(missingSections.first?.id == "endpoint" && missingSections.first?.title == "Example" && missingSections.first?.items.first?.checked == true, "Missing selected models stay in their provider section")
        let updates = [("native-model", "", "initial-model", "", ["set", "probe", "--model", "native-model", "--apply", "idle"]),
                       ("native-model", "endpoint", "native-model", "", ["set", "probe", "--model", "native-model", "--provider", "endpoint", "--apply", "idle"]),
                       ("provider-model", "endpoint", "native-model", "endpoint", ["set", "probe", "--model", "provider-model", "--apply", "idle"]),
                       ("native-model", "", "provider-model", "endpoint", ["set", "probe", "--model", "native-model", "--provider", "", "--apply", "idle"])]
        for (model, provider, currentModel, currentProvider, expected) in updates {
            let actual = UnitSettings.modelFlags(model, provider: provider, currentModel: currentModel, currentProvider: currentProvider)
                .map { UnitSettings.argv("probe", flags: $0, now: false) }
            check(actual == expected, "Running model changes use the service's set argv")
        }
        check(ProviderModelChoices.runtimes(provider: "endpoint", model: "shared", wireAPI: "responses", roster: nil) == ["codex"], "Responses providers still offer Codex without a roster")
        check(ProviderModelChoices.runtimes(provider: "endpoint", model: "shared", wireAPI: "anthropic", roster: nil) == ["claude"], "Anthropic providers offer Claude without a roster")
        check(ProviderModelChoices.runtimes(provider: "endpoint", model: "shared", wireAPI: "chat", roster: nil).isEmpty, "Chat providers do not offer the fallback")
        var providerSnapshot = base
        if let index = providerSnapshot.hosts.firstIndex(where: { $0.host == "studio" }) { providerSnapshot.hosts[index].agents = [providerAgent] }
        let selectedTarget = LaunchTarget(host: "studio", runtime: "codex", model: "shared", provider: "endpoint")
        check(LaunchResolver.issue(selectedTarget, snapshot: providerSnapshot) == nil, "Custom providers do not need native sign-in")
        check(LaunchResolver.issue(LaunchTarget(host: "studio", runtime: "codex"), snapshot: providerSnapshot) == nil, "Custom provider defaults do not need native sign-in")
        check(LaunchResolver.issue(LaunchTarget(host: "studio", runtime: "codex", model: "shared"), snapshot: providerSnapshot) == .signedOut, "Explicit native models still need native sign-in")
        check(ModelRows.efforts(agent: providerAgent, model: "").isEmpty, "Provider defaults do not borrow efforts from a native model with the same ID")
        check(LaunchResolver.repair(selectedTarget, previous: selectedTarget, snapshot: providerSnapshot, local: "studio", now: now).provider == "endpoint", "Draft repair keeps the provider when native IDs collide")
        let customTarget = LaunchTarget(host: "studio", cwd: "/tmp/example", runtime: "codex", model: picked.model, provider: picked.provider)
        check(customTarget.argv(role: "agent", requestID: nil, prompt: "", multipleAccounts: false).contains("endpoint"), "Launch carries the chosen provider")

        let modelRows = ModelRows.items(agent: agent("codex", "default"), selected: "alpha-small", effort: "medium", defaultTitle: "Default", query: "")
        check(modelRows.map(\.id) == ["", "alpha-large", "alpha-small"] && modelRows[2].checked && modelRows[2].detail == "Medium", "Hidden models stay out of the idle list")
        check(ModelRows.items(agent: agent("codex", "default"), selected: "", effort: "", defaultTitle: "Default", query: "prev").map(\.id) == ["alpha-preview", "prev"], "Typing reveals hidden models and offers the typed id")
        check(ModelRows.items(agent: agent("codex", "default"), selected: "custom-id", effort: "", defaultTitle: "Default", query: "").last?.id == "custom-id", "A custom selection stays listed")
        check(ModelRows.efforts(agent: agent("codex", "default"), model: "") == ["low", "medium", "high"] && ModelRows.step("high", by: 1, efforts: ["low", "medium", "high"]) == "" && ModelRows.step("", by: -1, efforts: ["low"]) == "low", "Effort steps through default and the model's levels")
        check(ComposerLabels.place(cwd: "/home/you/Projects/example-app", host: "Studio") == "example-app · Studio" && ComposerLabels.agent(runtime: "codex", account: "codex:work", multiple: true) == "Codex · work" && ComposerLabels.agent(runtime: "codex", account: "codex:work", multiple: false) == "Codex", "Chips name the folder, machine and account")
        check(ComposerLabels.brand("antigravity") == "antigravity" && ComposerLabels.agent(runtime: "antigravity", account: "antigravity:work", multiple: true) == "Antigravity · work", "Antigravity chips retain runtime brand and account")
        check(ComposerLabels.model("alpha-small", effort: "low", agent: agent("codex", "default")) == "Alpha Small · Low" && ComposerLabels.clipped("abcdefghijklmnopqrstuvwxyz", 9) == "abcd…wxyz", "Model chips show label and effort and clip long names")
        check(AccountID.name("codex:work") == "work" && AccountID.name("work") == "work" && AccountID.make(runtime: "claude", name: "") == "claude:default", "Account ids split into runtime and name")
        check(AccountCommands.validName("work-2") && !AccountCommands.validName("Work") && !AccountCommands.validName("-x") && !AccountCommands.validName(""), "Account names are lowercase letters, digits and dashes")
        check(AccountCommands.signIn("codex:work") == ["accounts", "sign-in", "codex:work"] && AccountCommands.add(runtime: "claude", name: "team") == ["accounts", "add", "claude", "team"], "Account commands follow the contract")
        check(UnitAccount.restartArgv(Unit(name: "planner", unit_id: "unit-1"), account: "claude:team") == ["restart", "unit-1", "--account", "team"], "Switching account restarts the same unit")
        check(LimitNotice.title(runtime: "claude", account: "claude:default", multiple: true) == "Claude Code · default reached its usage limit", "The limit card names the account")
        check(LimitNotice.detail(until: nil, alternative: base.accounts["studio"]?[1]).contains("team") && LimitNotice.detail(until: nil, alternative: nil).contains("No other"), "The limit card offers the alternative or says none exists")
        let blocked = try? JSONDecoder().decode(Blocked.self, from: Data(#"{"kind":"limit","until":1794800600,"account":"codex:work"}"#.utf8))
        check(blocked?.until == 1_794_800_600 && blocked?.account == "codex:work", "Limit blocks decode their reset and account")
        let prompt = AccountCommands.removalPrompt(name: "work", runtime: "Codex", machine: "Studio")
        check(prompt.contains("Remove work?") && prompt.contains("Codex sign-in") && prompt.contains("on Studio") && prompt.contains("cannot be undone"), "Removing an account names the account, what is deleted and where")
        check(AccountCommands.removalHint(code: "busy")?.contains("Nothing was removed") == true && AccountCommands.removalHint(code: "not_found") == nil, "A refusal because threads use the account says what to do")
        check(StagedFiles.kept(2, on: "planner").contains("2 files") && StagedFiles.kept(1, on: "planner").contains("1 file kept") && StagedFiles.hint(terminal: true).contains("Nothing was typed"), "Files that could not be placed stay on the thread's draft with a notice")
        let folders = LaunchRunner(), completion = FolderCompletion()
        folders.responses["folders"] = .local("not_found", "No such folder")
        completion.load(host: "studio", directory: "/missing", runner: folders)
        await completion.settle()
        for _ in 0..<50 { _ = completion.entries(host: "studio", query: "/missing/x") }
        check(folders.calls.count == 1 && completion.entries(host: "studio", query: "/missing/x").failure?.error?.message == "No such folder", "A failed folder listing is attempted once and shown inline")
        completion.load(host: "studio", directory: "/missing", runner: folders)
        await completion.settle()
        check(folders.calls.count == 2 && completion.entries(host: "studio", query: "/missing/xy").failure != nil, "A changed query retries the failed listing once")
        folders.responses["folders"] = .success(.object(["host": .string("studio"), "home": .string("/example"), "path": .string("/example/work"), "entries": .array([.object(["name": .string("airship"), "path": .string("/example/work/airship"), "repository": .bool(true), "symlink": .bool(false)])])]))
        completion.load(host: "studio", directory: "/example/work", runner: folders)
        await completion.settle()
        completion.load(host: "studio", directory: "/example/work", prefix: "air", runner: folders)
        await completion.settle()
        check(folders.calls.count == 3 && completion.entries(host: "studio", query: "/example/work/air").rows.map(\.name) == ["airship"], "A loaded folder page is reused and filtered by prefix")

        func page(_ names: [String], truncated: Bool = false) -> Envelope {
            let entries: [JSONValue] = names.map { name in
                .object(["name": .string(name), "path": .string("/work/" + name), "repository": .bool(false), "symlink": .bool(false)])
            }
            return .success(.object(["host": .string("studio"), "home": .string("/example"), "path": .string("/work"),
                                     "entries": .array(entries), "truncated": .bool(truncated)]))
        }
        let remote = LaunchRunner()
        var delays = 0
        let picker = FolderCompletion { delays += 1 }
        func typePrefix(_ value: String) { picker.load(host: "studio", directory: "/work", prefix: value, runner: remote) }
        func matches(_ value: String) -> [String] { picker.entries(host: "studio", query: "/work/" + value).rows.map(\.name) }
        remote.responses["folders"] = page((0..<199).map { "a\($0)" } + ["Zoom"], truncated: true)
        remote.beforeReply = { typePrefix("z") }
        typePrefix("")
        await picker.settle()
        check(remote.calls.count == 2 && remote.calls.last?.contains("--prefix") == true, "Typing during the first read shares it and triggers a prefix lookup")
        remote.responses["folders"] = page(["Zoom", "Zoo"])
        typePrefix("zo")
        typePrefix("zoo")
        check(matches("zoo") == ["Zoom"], "Cached rows remain visible during debounce")
        await picker.settle()
        check(remote.calls.count == 3 && remote.calls.last?.contains("zoo") == true && delays == 2, "A burst issues only the last prefix")
        check(matches("zoo") == ["Zoom", "Zoo"], "Prefix lookup reaches folders beyond the first page")
        typePrefix("zoo")
        await picker.settle()
        check(remote.calls.count == 3, "Repeated prefix uses the cached reply")
        remote.responses["folders"] = .local("unavailable", "Unavailable")
        remote.beforeReply = { typePrefix("") }
        typePrefix("other")
        await picker.settle()
        let restored = picker.entries(host: "studio", query: "/work/")
        check(restored.failure == nil && !restored.loading && restored.rows.count == 200, "A late failure cannot replace a restored directory listing")
        remote.responses["folders"] = page(["Late"])
        remote.beforeReply = { typePrefix("") }
        typePrefix("late")
        await picker.settle()
        check(matches("late").isEmpty && matches("zoo") == ["Zoom", "Zoo"], "A late success cannot displace the last valid prefix")
        for index in 0..<16 {
            picker.load(host: "studio", directory: "/other/\(index)", runner: remote)
            await picker.settle()
        }
        let priorCalls = remote.calls.count
        typePrefix("")
        await picker.settle()
        check(remote.calls.count == priorCalls + 1, "Revisiting an evicted directory fetches a fresh page")
        print("launch harness: \(checks) checks passed")
    }
}
