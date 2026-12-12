import Foundation
import Observation

extension TierOption {
    var key: [String] { [runtime, provider ?? "", model] }
}

struct TierListing: Decodable {
    var `default`: String?
    var order: [String]?
    var tiers: [Tier]
    var role_tiers: [String: String]?
    var warnings: [CLIWarning]?
}

struct TierConfig: Decodable {
    var tiers: [String: [String: JSONValue]]?
    var role_tiers: [String: String]?
}

struct TierCandidate: Identifiable {
    let option: TierOption
    let display: ModelDisplay
    var efforts: [String]
    var cached: Bool
    var id: [String] { option.key }

    init(_ option: TierOption, model: LaunchModel? = nil, cached: Bool = false) {
        self.option = option
        self.cached = cached
        efforts = model?.efforts ?? []
        let entry = ModelEntry(provider: option.provider, provider_name: model?.provider_name, id: option.model, label: model?.label)
        display = ModelDisplay(model: option.model, provider: option.provider ?? "", runtime: option.runtime, models: [entry])
    }

    static func roster(_ hosts: [LaunchHost]) -> [TierCandidate] {
        var rows: [TierCandidate] = []
        var indices: [[String]: Int] = [:]
        for host in hosts {
            for agent in host.agents ?? [] {
                guard let runtime = agent.runtime, !runtime.isEmpty else { continue }
                for model in agent.models ?? [] {
                    guard let id = model.id, !id.isEmpty else { continue }
                    let option = TierOption(runtime: runtime, model: id, provider: model.provider == "" ? nil : model.provider)
                    if let i = indices[option.key] {
                        if host.isReachable { rows[i].cached = false }
                        for value in model.efforts ?? [] where !rows[i].efforts.contains(value) { rows[i].efforts.append(value) }
                    } else {
                        indices[option.key] = rows.count
                        rows.append(TierCandidate(option, model: model, cached: !host.isReachable))
                    }
                }
            }
        }
        return rows
    }
}

struct TierSelection: Identifiable {
    let id = UUID()
    let option: TierOption
    var fields: [String: JSONValue]

    init(_ option: TierOption, stored: [String: JSONValue]? = nil) {
        self.option = option
        if let stored { fields = stored; return }
        fields = ["runtime": .string(option.runtime), "model": .string(option.model)]
        fields["provider"] = option.provider.map(JSONValue.string)
        fields["effort"] = option.effort.map(JSONValue.string)
    }

    var effort: String {
        get { fields["effort"]?.string ?? "" }
        set { fields["effort"] = newValue.isEmpty ? nil : .string(newValue) }
    }
}

struct TierDraft: Identifiable {
    let id = UUID()
    let original: Tier?
    let inheritedEffort: [String: String]
    let inheritedUse: String?
    let readable: Bool
    private let stored: [String: JSONValue]
    var name: String
    var fields: [String: JSONValue]
    var options: [TierSelection]

    init(_ tier: Tier? = nil, stored: [String: JSONValue] = [:]) {
        original = tier
        self.stored = stored
        inheritedUse = stored["use"] == nil ? tier?.use : nil
        inheritedEffort = (tier?.effort ?? [:]).compactMapValues { $0 }.filter { runtime, _ in
            stored[runtime]?["effort"]?.string == nil && stored["effort"]?[runtime] == nil
        }
        name = tier?.name ?? ""
        fields = stored
        let parsed = (stored["options"]?.array ?? []).compactMap { value in
            value.decode(TierOption.self).map { TierSelection($0, stored: value.object) }
        }
        options = parsed
        readable = stored["options"] == nil || stored["options"]?.array?.count == parsed.count
    }

    var use: String {
        get { fields["use"]?.string ?? "" }
        set { fields["use"] = newValue.isEmpty ? nil : .string(newValue) }
    }

    func effort(_ runtime: String) -> String {
        fields[runtime]?["effort"]?.string ?? fields["effort"]?[runtime]?.string ?? ""
    }

    mutating func setEffort(_ value: String, runtime: String) {
        let updated: JSONValue? = value.isEmpty ? nil : .string(value)
        if var record = fields[runtime]?.object, record["effort"]?.string != nil {
            record["effort"] = updated
            fields[runtime] = .object(record)
            if updated != nil { return }
        }
        var map = fields["effort"]?.object ?? [:]
        map[runtime] = updated
        fields["effort"] = map.isEmpty ? nil : .object(map)
    }

    mutating func select(_ option: TierOption, enabled: Bool) {
        if !enabled { options.removeAll { $0.option.key == option.key } }
        else if options.count < 16, !options.contains(where: { $0.option.key == option.key }) {
            options.append(TierSelection(option))
        }
    }

    mutating func move(_ id: UUID, by delta: Int) {
        guard let index = options.firstIndex(where: { $0.id == id }), options.indices.contains(index + delta) else { return }
        options.swapAt(index, index + delta)
    }

    func nameProblem(in names: [String]) -> String? {
        if name != original?.name, names.contains(name) { return "A tier already uses this name." }
        if name != original?.name, let original, original.source != "config" { return "Framework names are fixed." }
        if name.isEmpty || name.utf8.count > 64 || name.range(of: "[^a-zA-Z0-9_-]", options: .regularExpression) != nil {
            return "Use 1–64 letters (A–Z or a–z), digits, hyphens or underscores."
        }
        return nil
    }

    var useProblem: String? {
        let value = use
        guard original == nil || original?.source == "config" || !value.isEmpty else { return nil }
        if value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return "Describe when the orchestrator should use this tier."
        }
        if value.utf8.count > 1024 { return "Use text must be 1024 bytes or fewer." }
        return nil
    }

    func problem(in names: [String]) -> String? {
        if !readable { return "This app cannot read all of the saved options. Update before editing this tier." }
        return nameProblem(in: names) ?? useProblem
    }

    private var definition: [String: JSONValue] {
        var definition = fields
        if !options.isEmpty || fields["options"] != nil { definition["options"] = .array(options.map { .object($0.fields) }) }
        return definition
    }

    var hasChanges: Bool { name != original?.name || definition != stored }

    func commands(config: TierConfig) throws -> [[String]] {
        guard readable else { throw CocoaError(.coderReadCorrupt) }
        guard hasChanges else { return [] }
        let json = String(decoding: try JSONEncoder().encode(definition), as: UTF8.self)
        var commands = [TierCommand.args("set", [name, json])]
        if let old = original?.name, old != name {
            for role in (config.role_tiers ?? [:]).filter({ $0.value == old }).keys.sorted() {
                commands.append(TierCommand.role(role, tier: name))
            }
            commands.append(TierCommand.args("rm", [old]))
        }
        return commands
    }
}

enum TierCommand {
    static func args(_ action: String, _ values: [String]) -> [String] {
        ["tiers", action] + (values.contains(where: { $0.hasPrefix("-") }) ? ["--"] : []) + values
    }
    static func role(_ role: String, tier: String?) -> [String] {
        args("role", [role] + (tier.map { [$0] } ?? []))
    }
}

struct TierFailure {
    let message: String
    let hint: String?
    let command: String

    init(_ result: Envelope, _ args: [String]) {
        message = [result.code, result.error?.message ?? "Could not read the response."].compactMap { $0 }.joined(separator: " · ")
        hint = result.error?.hint ?? result.error?.details?["key"]?.string
        command = "airship " + Shell.join(CLIArgs.full(args, host: nil))
    }
}

@MainActor @Observable final class TierSettingsModel {
    private(set) var listing: TierListing?
    private(set) var config = TierConfig()
    private(set) var roles: [Role] = []
    private(set) var busy = false
    private(set) var notice: String?
    private(set) var revision = 0
    private(set) var preview: String?
    private(set) var previewFailure: TierFailure?
    private(set) var roster: [TierCandidate] = []
    private(set) var loadingRoster = false
    private(set) var rosterFailure: TierFailure?
    var failure: TierFailure?

    var names: [String] { listing?.tiers.compactMap(\.name) ?? [] }

    var roleNames: [String] {
        let active = roles.compactMap(\.name) + ["agent", "lane", "orchestrator"]
        let assigned = (config.role_tiers ?? [:]).keys.sorted()
        var seen = Set<String>()
        return (active.filter(canAssign) + assigned).filter { seen.insert($0).inserted }
    }

    func canAssign(_ role: String) -> Bool {
        if let row = roles.first(where: { $0.name == role }) { return row.runtime != "none" }
        return ["agent", "lane", "orchestrator"].contains(role)
    }

    func effective(_ role: String) -> String? {
        listing?.role_tiers?[role] ?? config.role_tiers?[role] ?? roles.first { $0.name == role }?.default_tier
    }

    func loadRoster(_ cli: any CLIRunner, cached: [LaunchHost]) async {
        guard !loadingRoster else { return }
        loadingRoster = true
        defer { loadingRoster = false }
        let saved = cached.map { LaunchHost(host: $0.host, reachable: false, agents: $0.agents) }
        roster = TierCandidate.roster(saved)
        rosterFailure = nil
        let args = ["models", "ls", "--all", "--host", "all"]
        let result = await cli.run(args)
        guard !Task.isCancelled else { return }
        let hosts = result.data(as: ModelsList.self)?.hosts
        if !result.succeeded || hosts == nil { rosterFailure = TierFailure(result, args) }
        let fresh = (hosts ?? []).compactMap { host -> LaunchHost? in
            guard let id = host.id else { return nil }
            return LaunchCatalog.legacyHost(id, roster: ModelsList(hosts: [host]), defaults: ModelsDefaults())
        }
        let answered = Set(fresh.compactMap(\.host))
        roster = TierCandidate.roster(fresh + saved.filter { !answered.contains($0.host ?? "") })
    }

    func loadPreview(_ cli: any CLIRunner) async {
        let generation = revision
        preview = nil
        previewFailure = nil
        guard let name = roles.first(where: { $0.name == "orchestrator" })?.name ?? roles.first(where: { $0.kind == "orchestrator" })?.name else {
            preview = "This framework has no orchestrator role."
            return
        }
        let args = ["framework", "show", "--render", name]
        let result = await cli.run(args)
        guard generation == revision, !Task.isCancelled else { return }
        if result.succeeded, let section = result.data?["tier_section"] {
            preview = section.string ?? "This brief has no tiers section."
        } else { previewFailure = TierFailure(result, args) }
    }

    func read(_ cli: any CLIRunner) async {
        guard !busy else { return }
        busy = true
        failure = nil
        notice = nil
        await reload(cli)
        busy = false
    }

    private func reload(_ cli: any CLIRunner) async {
        let listArgs = ["tiers", "ls"], configArgs = ["config", "get"], roleArgs = ["role", "ls"]
        async let listRead = cli.run(listArgs)
        async let configRead = cli.run(configArgs)
        async let roleRead = cli.run(roleArgs)
        let (list, raw, role) = await (listRead, configRead, roleRead)
        listing = nil
        guard list.succeeded, var next = list.data(as: TierListing.self) else { failure = TierFailure(list, listArgs); return }
        guard raw.succeeded, let stored = raw.data?["config"]?.decode(TierConfig.self) else { failure = TierFailure(raw, configArgs); return }
        guard role.succeeded, let rows = role.data?["roles"]?.decode([Role].self) else { failure = TierFailure(role, roleArgs); return }
        var warnings = Set<CLIWarning>()
        next.warnings = ((next.warnings ?? []) + (list.warnings ?? [])).filter { warnings.insert($0).inserted }
        config = stored
        roles = rows
        listing = next
        revision += 1
    }

    func write(_ commands: [[String]], cli: any CLIRunner) async -> Bool {
        guard !busy, listing != nil, !commands.isEmpty else { return false }
        busy = true
        failure = nil
        notice = nil
        var messages: [String] = []
        defer {
            notice = messages.isEmpty ? nil : messages.joined(separator: "\n")
            busy = false
        }
        let interrupted = "Rename interrupted. Refresh and check both tiers and their role defaults before retrying."
        for (index, args) in commands.enumerated() {
            let result = await cli.run(args)
            if result.data?["proposed"]?.bool == true {
                messages.append(result.data?["hint"]?.string ?? "Proposed for approval.")
                if index > 0 { messages.append(interrupted) }
                break
            }
            let savedWithStaleHosts = result.code == "partial"
            if !result.succeeded && !savedWithStaleHosts {
                failure = TierFailure(result, args)
                if commands.count > 1 { messages.append(interrupted) }
                if index == 0 { return false }
                break
            }
            let warning = result.warnings?.first
            let message = savedWithStaleHosts
                ? result.error?.message ?? "Configuration saved. Some hosts still need the update."
                : warning?.message ?? warning?.code
            if let message, !messages.contains(message) { messages.append(message) }
        }
        await reload(cli)
        return true
    }
}
