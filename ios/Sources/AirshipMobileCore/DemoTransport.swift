import Foundation

public actor DemoTransport: HTTPTransport {
    private var interrupted = false
    private var queue: QueueSnapshot?
    private var queueTarget: String?
    private var lanes: [UnitStatus] = []
    private var usedSlots: Int { 3 + lanes.count + starts.count }
    private var archived: RecentArchive?
    private var added: [UnitStatus] = []
    private var starts: [String: UnitStatus] = [:]
    private var changed: UnitStatus?
    private var offline = false
    private let dialogID = "u-abcdef0123456789abcdef0123456789"
    private let fingerprint = String(repeating: "a", count: 40)
    private var dialogClosed = false
    private var answered: Set<String> = []
    private var messages: [String: [(id: Int, text: String)]] = [:]

    public init() {}
    public func setOffline(_ value: Bool) { offline = value }
    public nonisolated func cancel() {}

    public func data(for request: URLRequest) async throws -> HTTPResult {
        try Task.checkCancellation()
        if offline { throw URLError(.notConnectedToInternet) }
        let path = request.url?.path ?? ""
        let command = path == "/v1/decisions" ? "decisions ls" : String(path.split(separator: "/").last ?? "")
        guard request.value(forHTTPHeaderField: "Authorization") == "Bearer demo-only" else {
            return try response(request, command: command, error: ["kind": "refused", "code": "operator_only", "message": "Connection refused"], status: 401)
        }
        switch (request.httpMethod, path) {
        case ("GET", "/v1/lane-result"):
            guard request.url?.query == "target=workshop%3Au-0123456789abcdef0123456789abcdef" else {
                return try notFound(request, command: "show")
            }
            return try response(request, command: "show", data: ["unit_id":"u-0123456789abcdef0123456789abcdef",
                "launch_id":"0123456789abcdef0123456789abcdef"])
        case ("GET", "/v1/status"), ("GET", "/v1/host-status"):
            var status = try sessionStatus()
            if var hosts = status.data?.hosts {
                for h in hosts.indices {
                    guard var units = hosts[h].units, let index = units.firstIndex(where: { $0.queue != nil }) else { continue }
                    queueTarget = units[index].reference(on: hosts[h].id ?? "")?.id
                    if queue == nil { queue = units[index].queue }
                    if interrupted {
                        units[index].activity = "idle"
                        units[index].reason = "Turn interrupted"
                    }
                    units[index].queue = queue
                    hosts[h].units = units
                    break
                }
                status.data?.hosts = hosts
            }
            if dialogClosed, let index = status.data?.hosts?.first?.units?.firstIndex(where: { $0.unit_id == dialogID && $0.blocked != nil }) {
                status.data?.hosts?[0].units?[index].blocked = nil
                status.data?.hosts?[0].units?[index].activity = "idle"
                status.data?.hosts?[0].units?[index].reason = "Screenshot review finished"
            }
            if path == "/v1/host-status", let id = request.url?.query?.dropFirst(5) {
                status.host = String(id)
                let rows = status.data?.hosts?.filter { $0.id == String(id) }
                status.data?.hosts = rows
            }
            guard let url = request.url, let http = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: nil) else {
                throw MobileError(.invalidResponse, "Demo status unavailable")
            }
            return HTTPResult(data: try JSONEncoder().encode(status), response: http)
        case ("GET", "/v1/dialog"):
            guard !dialogClosed, request.url?.query == "target=workshop%3A\(dialogID)" else {
                return try notFound(request, command: "dialog")
            }
            let prompt: [String: Any] = ["kind": "permission", "source": "screen", "fingerprint": fingerprint,
                                         "text": "Replace the sample screenshots?",
                                         "options": ["Yes, proceed", "Always allow", "No, cancel"]]
            return try response(request, command: "dialog", data: ["unit_id": dialogID, "blocked": prompt,
                "choices": [1, 3], "screen_tail": "Reviewing the search screen.\nTwo sample screenshots would be overwritten."])
        case ("POST", "/v1/dialog/reply"):
            let fields = try JSONDecoder().decode([String: String].self, from: request.httpBody ?? Data())
            guard !dialogClosed, let choice = fields["choose"], ["1", "3"].contains(choice),
                  fields == ["target": "workshop:\(dialogID)", "kind": "permission", "fingerprint": fingerprint, "choose": choice] else {
                return try notFound(request, command: "dialog")
            }
            dialogClosed = true
            return try response(request, command: "dialog", data: ["unit_id": dialogID, "fingerprint": fingerprint,
                "chose": Int(choice) ?? 0, "result": "chosen", "cleared": true])
        case ("GET", "/v1/history"), ("POST", "/v1/history/resume"):
            return try history(request)
        case ("POST", "/v1/lane"):
            let fields = try JSONDecoder().decode([String: String].self, from: request.httpBody ?? Data())
            guard fields["host"] == "workshop", fields["role"] == "inspect", let ref = fields["ref"],
                  fields["tier"] == "review", ref.range(of: #"^[0-9]+\z"#, options: .regularExpression) != nil,
                  usedSlots < 6 else { return try notFound(request, command: command) }
            let id = UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: "")
            var lane = UnitStatus(unit_id: "u-" + id, launch_id: id, process_kind: "runner",
                                  name: "inspect-" + id.prefix(8), title: "Inspect PR #" + ref, host: "workshop",
                                  tags: ["role": "inspect"], role: "lane", runtime: "stub", activity: "working",
                                  reason: fields["prompt"], permissions: Permissions(mode: "ask"))
            lane.model = fields["model"]
            lanes.append(lane)
            return try response(request, command: command, data: ["unit": JSONSerialization.jsonObject(with: JSONEncoder().encode(lane))])
        case ("POST", "/v1/start"):
            return try start(request)
        case ("GET", "/v1/roles"):
            return try response(request, command: "role ls", data: ["roles": [
                ["name": "planner", "kind": "orchestrator", "default_tier": "review", "runtime": "stub"],
                ["name": "inspect", "kind": "lane", "summary": "Check a change and publish review findings.",
                 "ref": ["type": "pr", "help": "PR number", "pattern": "^[0-9]+$"], "flags": [],
                 "default_tier": "review", "runtime": "stub"] as [String: Any]
            ]])
        case ("GET", "/v1/tiers"):
            let options = [["runtime": "stub", "model": "sample-large", "provider": "lab"],
                           ["runtime": "stub", "model": "sample-large", "effort": "high"]]
            let tier: [String: Any] = ["name": "review", "use": "Review changes", "source": "override",
                                       "options": options, "model": [:], "effort": [:]]
            return try response(request, command: "tiers ls", data: ["order": ["review"], "tiers": [tier],
                "role_tiers": ["planner": "review"]])
        case ("GET", "/v1/launch-options"):
            let models: [[String: Any]] = [
                ["id": "sample-large", "hidden": false, "window": 120000, "efforts": ["low", "high"]],
                ["id": "sample-large", "provider": "lab", "hidden": false, "efforts": []]
            ]
            let agents: [[String: Any]] = ["stub:team", "stub:studio"].map { account in
                ["runtime": "stub", "account": account, "default": account == "stub:team",
                 "installed": true, "signed_in": true, "default_model": "sample-large", "models": models]
            }
            let host: [String: Any] = ["host": "workshop", "reachable": true, "accepts": ["agent", "orchestrator", "lane"],
                                       "roster_at": Date().timeIntervalSince1970,
                                       "capacity": ["slots": 6, "used": usedSlots], "agents": agents]
            return try response(request, command: command, data: ["hosts": [host], "truncated_hosts": []])
        case ("GET", "/v1/folders"):
            guard let url = request.url, let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems,
                  items.first(where: { $0.name == "host" })?.value == "workshop",
                  let path = items.first(where: { $0.name == "path" })?.value,
                  let prefix = items.first(where: { $0.name == "prefix" })?.value,
                  let count = items.first(where: { $0.name == "limit" })?.value.flatMap(Int.init), count > 0
            else { return try notFound(request, command: command) }
            let directory = path == "~" ? "/demo" : path.replacingOccurrences(of: "~/", with: "/demo/", options: .anchored)
            let tree = ["/": ["demo"], "/demo": ["Garden", "Studio", "garden"], "/demo/Studio": ["Garden"],
                        "/demo/Garden": ["Sources"], "/demo/Garden/Sources": [], "/demo/Studio/Garden": [], "/demo/garden": []]
            guard let names = tree[directory] else { return try notFound(request, command: command) }
            let matches = names.filter { $0.lowercased().hasPrefix(prefix.lowercased()) }
            let entries: [[String: Any]] = matches.prefix(count).map { name in
                ["name": name, "path": (directory == "/" ? "" : directory) + "/" + name,
                 "repository": name == "Garden", "symlink": false]
            }
            var page: [String: Any] = ["host":"workshop", "home":"/demo", "path":directory,
                                       "entries":entries, "truncated":matches.count > count]
            if directory != "/", let slash = directory.lastIndex(of: "/") {
                page["parent"] = slash == directory.startIndex ? "/" : String(directory[..<slash])
            }
            return try response(request, command: command, data: page)
        case ("GET", "/v1/projects"):
            let project: [String: Any] = ["host": "workshop", "name": "Garden", "path": "/demo/Garden", "last_used": 100]
            let other = ["host": "workshop", "name": "Garden", "path": "/demo/Studio/Garden"]
            return try response(request, command: command, data: ["projects": [project, other], "truncated_hosts": []])
        case ("GET", "/v1/decisions"):
            return try response(request, command: command, data: ["decisions": try openDecisions()])
        case ("POST", "/v1/refresh"), ("POST", "/v1/auto"),
             ("POST", "/v1/set"), ("POST", "/v1/restart"), ("POST", "/v1/session/restart"),
             ("POST", "/v1/session/title"), ("POST", "/v1/session/stop"), ("POST", "/v1/session/close"):
            let fields = try JSONDecoder().decode([String:String].self, from: request.httpBody ?? Data())
            let status = try sessionStatus()
            let workshop = status.data?.hosts?.first { $0.id == "workshop" }
            guard var unit = workshop?.units?.first(where: { $0.unit_id == dialogID }),
                  fields["launch_id"] == unit.launch_id,
                  fields["target"] == unit.reference(on: "workshop")?.id else { return try notFound(request, command: command) }
            if command == "refresh" || command == "auto" {
                guard fields["conversation_revision"] == "0", unit.phase == "live", unit.refresh?.phase == "" else {
                    return try notFound(request, command: command)
                }
                let name = "workshop:review-ui"
                if command == "auto" {
                    guard let state = fields["state"], ["on", "off"].contains(state) else { return try notFound(request, command: command) }
                    unit.auto = state == "on"
                    changed = unit
                    return try response(request, command: command, data: ["unit":name, "auto":state == "on"])
                }
                unit.refresh = .init(phase: "handoff", cooldown_until: nil)
                changed = unit
                return try response(request, command: command, data: ["unit":name, "mode":"handoff", "phase":"handoff",
                    "delivery":["unit":dialogID, "result":"queued"]])
            }
            if path.hasPrefix("/v1/session/") {
                guard fields["expected_session"] == unit.session_id, fields["conversation_revision"] == "0" else {
                    return try notFound(request, command: command)
                }
                if command == "title" {
                    unit.title = fields["text"]
                    unit.title_source = unit.title == nil ? nil : "manual"
                    changed = unit
                    let row: [String: Any] = ["unit_id": dialogID, "host": "workshop", "title_edit_supported": true,
                                              "title": unit.title as Any, "title_source": unit.title_source as Any]
                    return try response(request, command: command, data: ["unit": row])
                }
                guard fields["confirm"] == command, fields["expected_phase"] == unit.phase else {
                    return try notFound(request, command: command)
                }
                unit.blocked = nil
                unit.reason = nil
                if command == "stop" {
                    unit.phase = "stopped"
                    unit.activity = "stopped"
                    changed = unit
                    return try response(request, command: command, data: ["unit":"workshop:review-ui", "history_id":"h-111111111111"])
                }
                if command == "close" {
                    var row: [String: Any] = ["id":"h-222222222222", "name":"review-ui", "host":"workshop",
                        "unit_id":dialogID, "session_id":"demo-session", "resumable":true, "closed":Date().timeIntervalSince1970]
                    row["launch_id"] = unit.launch_id
                    row["title"] = unit.title
                    archived = try JSONDecoder().decode(RecentArchive.self, from: JSONSerialization.data(withJSONObject: row))
                    return try response(request, command: command, data: ["history": row])
                }
                unit.phase = "live"
                unit.activity = "idle"
            }
            unit.launch_id = UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: "")
            unit.model = fields["model"] ?? unit.model
            unit.provider = fields["provider"] ?? unit.provider
            unit.effort = fields["effort"] ?? unit.effort
            unit.account = fields["account"] ?? unit.account
            if let limit = fields["ctx_limit"] {
                unit.ctx_limit = limit.hasSuffix("%") ? Int(limit.dropLast()).map { $0 * 1200 } : Int(limit)
            }
            changed = unit
            let result: [String:Any] = command == "set" ? ["unit":"review-ui", "pending":true, "apply":fields["apply"] ?? ""]
                : ["unit":"workshop:review-ui", "resumed":true, "session_id":"demo-session"]
            return try response(request, command: command, data: result)
        case ("GET", "/v1/accounts"), ("GET", "/v1/usage/accounts"):
            let now = Date().timeIntervalSince1970
            let window: [String: Any] = ["id": "5h", "observed_at": now, "resets_at": now + 3600, "used_percent": 86]
            let accounts: [[String: Any]] = [
                ["id": "stub:team", "name": "Team", "default": true, "runtime": "stub", "signed_in": true, "plan": "Studio", "windows": [window]],
                ["id": "stub:studio", "name": "Studio", "default": false, "runtime": "stub", "signed_in": true],
                ["id": "stub:guest", "name": "Guest", "default": false, "runtime": "stub", "signed_in": false]
            ]
            return try response(request, command: "accounts ls", data: ["accounts": accounts])
        case ("GET", "/v1/usage"):
            return try response(request, command: "usage", data: ["scope": "retained_sessions", "tokens": 8500, "tokens_complete": false])
        case ("GET", "/v1/providers"):
            let rows: [[String: Any]] = [["id": "lab", "key_present": true], ["id": "archive", "key_present": false]]
            return try response(request, command: "providers ls", data: ["providers": rows])
        case ("GET", "/v1/providers/roster"):
            let agent: [String: Any] = ["account": "stub:team", "runtime": "stub", "installed": true,
                                        "models": [["provider": "lab", "id": "sample-large"]]]
            return try response(request, command: "launch-options", data: ["agents": [agent]])
        case ("POST", "/v1/search"):
            let fields = try JSONDecoder().decode([String: String].self, from: request.httpBody ?? Data())
            let hits = gardenMessages.filter { $0["snippet"]?.localizedCaseInsensitiveContains(fields["query"] ?? "") == true }
            return try response(request, command: command, data: ["results": hits, "complete": true, "warnings": []])
        case ("GET", "/v1/transcript"):
            return try transcript(request)
        case ("GET", "/v1/unit-commands"):
            let target = request.url.flatMap { URLComponents(url: $0, resolvingAgainstBaseURL: false) }?.queryItems?.first?.value
            guard let target, try targetExists(target) else { return try notFound(request, command: command) }
            let commands = [
                ["name":"review", "description":"Review the patch", "argument_hint":"[path]", "group":"skill", "behavior":"send", "invocation":"$review"],
                ["name":"compact", "description":"Summarize progress", "argument_hint":"", "group":"builtin", "behavior":"send", "invocation":"/compact"],
                ["name":"model", "description":"Choose a model", "argument_hint":"", "group":"builtin", "behavior":"terminal", "invocation":"/model"]
            ]
            return try response(request, command: command, data: ["host":"workshop", "unit":target, "runtime":"stub",
                "cwd":"/demo/Garden", "commands":commands, "mid_message":false])
        case ("POST", "/v1/interrupt"):
            let fields = try JSONDecoder().decode([String:String].self, from: request.httpBody ?? Data())
            guard let target = fields["target"], target == queueTarget,
                  fields["launch_id"] == "0123456789abcdef0123456789abcdef",
                  fields["conversation_revision"] == "2" else { return try notFound(request, command: command) }
            let result = interrupted ? "not_working" : "interrupted"
            interrupted = true
            return try response(request, command: command, data: ["unit":target, "result":result])
        case ("GET", "/v1/peek"):
            let target = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "target" }?.value ?? ""
            guard try targetExists(target) else { return try notFound(request, command: command) }
            let object = try JSONSerialization.jsonObject(with: fixture("peek")) as! [String: Any]
            var payload = object["data"] as! [String: Any]
            payload["unit"] = target.split(separator: ":").last.map(String.init)
            payload["host"] = target.split(separator: ":").first.map(String.init)
            let base = payload["lines"] as? [String] ?? []
            let sent = (messages[target] ?? []).flatMap { ["", "> " + $0.text, "Message queued for the next ready point."] }
            payload["lines"] = Array((base + sent).suffix(100))
            return try response(request, command: command, data: payload)
        case ("POST", "/v1/queue/edit"), ("POST", "/v1/queue/cancel"), ("POST", "/v1/queue/reorder"):
            return try updateQueue(request, command)
        case ("POST", "/v1/send"):
            let body = try JSONDecoder().decode([String: String].self, from: request.httpBody ?? Data())
            guard let target = body["target"], let text = body["text"], try targetExists(target) else { return try notFound(request, command: command) }
            if target == queueTarget, let revision = queue?.revision, (queue?.pending.count ?? 0) < 20 {
                queue?.messages.append(.init(id: "demo-\(revision)", text: text, status: "pending", conversation_revision: 2, attachments: []))
                queue?.revision = revision + 1
            }
            let id = (messages[target]?.last?.id ?? 0) + 1
            messages[target, default: []].append((id, text))
            if messages[target, default: []].count > 40 { messages[target]?.removeFirst() }
            return try response(request, command: command, data: ["unit": target, "result": "queued", "reason": "busy", "bytes": text.utf8.count])
        case ("POST", "/v1/answer"):
            let body = try JSONDecoder().decode([String: String].self, from: request.httpBody ?? Data())
            guard let id = body["id"], let host = body["host"], let text = body["text"],
                  var decision = try openDecisions().first(where: { $0["id"] as? String == id && $0["host"] as? String == host }) else {
                return try notFound(request, command: command)
            }
            if decision["status"] as? String == "moving" {
                return try response(request, command: command, error: ["kind": "not_ready", "code": "decision_moving", "message": "Decision is moving", "hint": "Answer after the move finishes."])
            }
            answered.insert("\(host):\(id)")
            decision["status"] = "answered"
            decision["answer"] = text
            return try response(request, command: command, data: ["decision": decision, "delivery": "queued", "reason": "busy"])
        default:
            return try notFound(request, command: command)
        }
    }

    private func sessionStatus() throws -> Envelope<StatusData> {
        var status = try JSONDecoder().decode(Envelope<StatusData>.self, from: fixture("status"))
        guard var hosts = status.data?.hosts, let index = hosts.firstIndex(where: { $0.id == "workshop" }) else { return status }
        if let archived {
            hosts[index].units?.removeAll { $0.unit_id == dialogID }
            hosts[index].history = [archived] + (hosts[index].history ?? [])
        } else if let changed, let row = hosts[index].units?.firstIndex(where: { $0.unit_id == dialogID }) {
            hosts[index].units?[row] = changed
        }
        hosts[index].units?.append(contentsOf: added)
        hosts[index].units?.append(contentsOf: lanes)
        hosts[index].capacity?.used = usedSlots
        status.data?.hosts = hosts
        return status
    }

    private var gardenMessages: [[String: String]] {
        ["garden", "garden-layout"].map { session in
            ["host": "workshop", "unit": "planner", "session_id": session, "runtime": "stub",
             "event_id": session == "garden" ? "plan" : "layout",
             "snippet": session == "garden" ? "| Query | Matches |\n| --- | ---: |\n| basil | 2 |" : "Plant basil near the path."]
        }
    }

    private func transcript(_ request: URLRequest) throws -> HTTPResult {
        let items = request.url.flatMap { URLComponents(url: $0, resolvingAgainstBaseURL: false)?.queryItems }
        func field(_ key: String) -> String? { items?.first { $0.name == key }?.value }
        if field("target") == "workshop:planner", let session = field("session"),
           let hit = gardenMessages.first(where: { $0["session_id"] == session }),
           field("around") != nil || session == "garden-layout" {
            let event = ["id": hit["event_id"] ?? "", "kind": "assistant", "text": hit["snippet"] ?? ""]
            return try response(request, command: "transcript", data: ["host":"workshop", "unit":"planner",
                "session_id":session, "runtime":"stub", "events":[event]])
        }
        let status = try sessionStatus()
        let units = status.data?.hosts?.first { $0.id == "workshop" }?.units ?? []
        guard let target = field("target"),
              let unit = units.first(where: {
                  $0.reference(on: "workshop")?.id == target
              }) else { return try notFound(request, command: "transcript") }
        let sent = messages[target] ?? []
        var page = TranscriptPage(host: "workshop", unit: unit.displayName, unit_id: unit.unit_id,
                                  launch_id: unit.launch_id, conversation_revision: unit.conversation_revision,
                                  session_id: unit.session_id ?? "garden", runtime: unit.runtime,
                                  events: [], cursor: String(sent.last?.id ?? 0))
        let reply = """
        **Search** now ignores case.

        ```swift
        let matches = plants.filter { $0.name.localizedCaseInsensitiveContains(query) }
        ```

        Try searching for _basil_.
        """
        if field("full") == "reply" {
            page.events = [.init(id: "reply", kind: "assistant", text: reply, truncated: false)]
        } else if field("before") == "start" {
            page.events = [
                .init(id: "start", kind: "notice", text: "Garden review started"),
                .init(id: "plan", kind: "assistant", text: "| Query | Matches |\n| --- | ---: |\n| basil | 2 |")
            ]
        } else {
            let after = field("after").flatMap(Int.init)
            if after == nil, let id = unit.session_id, starts[id] != nil {
                if let prompt = unit.last_message {
                    page.events = [.init(id: "first", kind: "user", text: prompt)]
                }
            } else if after == nil {
                let tool = TranscriptTool(title: "Edit garden filter", input: .string("Garden.swift"), status: "ok",
                                          result: .init(text: "Saved", diff: "-name.contains(query)\n+name.localizedCaseInsensitiveContains(query)", exit: 0))
                page.before = "start"
                page.events = [
                    .init(id: "ask", kind: "user", text: "Find plants regardless of capitalization."),
                    .init(id: "thought", kind: "thinking", text: "Check the **name** filter first."),
                    .init(id: "edit", kind: "tool", tool: tool),
                    .init(id: "reply", kind: "assistant", text: "**Search** now ignores case.", truncated: true)
                ]
            }
            for message in sent where message.id > (after ?? 0) {
                page.events.append(.init(id: "queued-\(message.id)", kind: "notice", text: "Queued · " + message.text))
            }
        }
        let data = try JSONSerialization.jsonObject(with: JSONEncoder().encode(page)) as? [String: Any]
        return try response(request, command: "transcript", data: data)
    }

    private func start(_ request: URLRequest) throws -> HTTPResult {
        let fields = try JSONDecoder().decode([String: String].self, from: request.httpBody ?? Data())
        guard let key = fields["request_id"], let role = fields["role"], fields["host"] == "workshop",
              ["agent", "orchestrator"].contains(role), let path = fields["cwd"] else {
            return try notFound(request, command: "start")
        }
        if starts[key] == nil {
            guard usedSlots < 6 else {
                return try response(request, command: "start", error: ["kind":"no_capacity","message":"No slots available"])
            }
            let id = UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: "")
            let unit = UnitStatus(unit_id: "u-" + id, launch_id: id, conversation_revision: 0, session_id: key,
                                  process_kind: "session", dir: path, owns_worktree: fields["worktree"] == "yes",
                                  name: "thread-" + key, host: "workshop", role: role, runtime: "stub",
                                  activity: fields["prompt"] == nil ? "idle" : "working", last_message: fields["prompt"],
                                  permissions: Permissions(mode: "ask"), model: fields["model"], provider: fields["provider"],
                                  effort: fields["effort"], account: fields["account"])
            starts[key] = unit
            added.append(unit)
        }
        let object = try JSONSerialization.jsonObject(with: JSONEncoder().encode(starts[key]))
        return try response(request, command: "start", data: ["unit": object])
    }

    private func history(_ request: URLRequest) throws -> HTTPResult {
        let status = try sessionStatus()
        let host = status.data?.hosts?.first { $0.id == "workshop" }
        var records = host?.history ?? []
        let older = #"{"id":"h-000000000005","name":"notes","session_id":"notes","closed":1739900000,"resumable":true}"#
        records.append(try JSONDecoder().decode(RecentArchive.self, from: Data(older.utf8)))
        if request.httpMethod == "GET" {
            guard request.url?.query == "host=workshop" else { return try notFound(request, command: "history ls") }
            let rows = try JSONSerialization.jsonObject(with: JSONEncoder().encode(records))
            return try response(request, command: "history ls", data: ["records": rows])
        }
        let fields = try JSONDecoder().decode([String:String].self, from: request.httpBody ?? Data())
        let command = "history resume"
        guard fields["host"] == "workshop", let name = fields["name"],
              let record = records.first(where: { $0.id == fields["id"] }), record.resumable == true,
              let session = record.session_id else { return try notFound(request, command: command) }
        guard !(host?.units ?? []).contains(where: { $0.name == name || $0.session_id == session }) else {
            return try response(request, command: command, error: ["kind":"refused","code":"already_exists","message":"Already open"])
        }
        let id = UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: "")
        let unit = UnitStatus(unit_id: "u-" + id, launch_id: id, conversation_revision: 0, session_id: session,
                              process_kind: "session", dir: record.cwd, name: name, title: record.title,
                              host: "workshop", role: "agent", runtime: "stub", activity: "idle")
        added.append(unit)
        return try response(request, command: command, data: ["unit": try JSONSerialization.jsonObject(with: JSONEncoder().encode(unit))])
    }

    private func updateQueue(_ request: URLRequest, _ action: String) throws -> HTTPResult {
        let command = "queue " + action
        guard let body = try JSONSerialization.jsonObject(with: request.httpBody ?? Data()) as? [String: Any],
              let target = body["target"] as? String, target == queueTarget,
              var next = queue, let revision = next.revision, body["revision"] as? String == String(revision) else {
            return try response(request, command: command, error: ["kind":"not_ready", "code":"queue_changed"])
        }
        if action == "reorder", let ids = body["message_ids"] as? [String],
           ids.count == next.pending.count, Set(ids) == Set(next.pending.compactMap(\.id)) {
            let pending = next.pending
            next.messages = next.messages.filter { $0.status != "pending" } + ids.compactMap { id in pending.first { $0.id == id } }
        } else if let id = body["message_id"] as? String, let index = next.messages.firstIndex(where: { $0.id == id }) {
            let status = next.messages[index].status
            if action == "edit", status == "pending", let text = body["text"] as? String { next.messages[index].text = text }
            else if action == "cancel", status == "pending" || status == "delivery_unknown" { next.messages.remove(at: index) }
            else { return try notFound(request, command: command) }
        } else { return try notFound(request, command: command) }
        next.revision = revision + 1
        queue = next
        return try response(request, command: command, data: JSONSerialization.jsonObject(with: JSONEncoder().encode(next)) as? [String: Any])
    }

    private func fixture(_ name: String) throws -> Data {
        guard let url = Bundle.module.url(forResource: name, withExtension: "json") else {
            throw MobileError(.invalidResponse, "Demo fixture unavailable")
        }
        return try Data(contentsOf: url)
    }

    private func openDecisions() throws -> [[String: Any]] {
        let object = try JSONSerialization.jsonObject(with: fixture("decisions")) as! [String: Any]
        let data = object["data"] as! [String: Any]
        return (data["decisions"] as! [[String: Any]]).filter {
            !answered.contains("\($0["host"] as? String ?? ""):\($0["id"] as? String ?? "")")
        }
    }

    private func targetExists(_ target: String) throws -> Bool {
        let envelope = try sessionStatus()
        return envelope.data?.hosts?.contains { host in
            host.units?.contains { $0.reference(on: host.id ?? "")?.id == target } == true
        } == true
    }

    private func notFound(_ request: URLRequest, command: String) throws -> HTTPResult {
        try response(request, command: command, error: ["kind": "not_found", "code": "unit_not_found", "message": "No longer available"])
    }

    private func response(_ request: URLRequest, command: String, data: [String: Any]? = nil,
                          error: [String: String]? = nil, status: Int = 200) throws -> HTTPResult {
        var object: [String: Any] = ["schema": "airship/v1", "ok": error == nil, "command": command, "host": "workshop", "warnings": []]
        object["data"] = data ?? NSNull() as Any
        if let error { object["error"] = error }
        return HTTPResult(data: try JSONSerialization.data(withJSONObject: object),
                          response: HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: nil, headerFields: ["Content-Type": "application/json"])!)
    }
}
