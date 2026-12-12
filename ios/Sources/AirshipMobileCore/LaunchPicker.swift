import Foundation

struct LaunchRoles: Codable, Sendable {
    struct Role: Codable, Sendable {
        struct Reference: Codable, Sendable {
            let type: String
            let help, pattern: String?
        }
        struct Flag: Codable, Sendable { let name: String }
        let name, kind: String
        let summary, runtime, default_tier, requires_unattended: String?
        let ref: Reference?
        let flags: [Flag]?

        func supports(_ machine: LaunchMachine) -> Bool {
            ["agent", "orchestrator"].contains(kind) && machine.options?.accepts?.contains(kind) == true
                && runtime != "none" && (ref?.type ?? "none") == "none" && flags?.isEmpty != false
                && (requires_unattended != "required" || machine.unattended)
        }
    }
    let roles: [Role]
}

struct LaunchTiers: Codable, Sendable {
    struct Tier: Codable, Sendable {
        struct Option: Codable, Sendable {
            let runtime, model: String
            let provider, effort: String?
            var choice: ModelChoice { ModelChoice(model: model, provider: provider ?? "") }
        }
        let name, use, source: String
        let effort, model: [String: String?]
        let options: [Option]

        var details: String {
            let rows = options.enumerated().map { index, option in
                let level = option.effort ?? effort[option.runtime] ?? nil
                return "\(index + 1). \(option.runtime) · \(option.choice.label) · effort \(level ?? "default")"
            }
            return (["\(name) (\(source)) · \(use)"] + rows).joined(separator: "\n")
        }
    }
    let order: [String]
    let tiers: [Tier]
    let role_tiers: [String: String]
    let `default`: String?
    let warnings: [WireWarning]?
}

struct LaunchFramework: Sendable {
    let received = ContinuousClock.now
    let roles: [LaunchRoles.Role]
    let listing: LaunchTiers
    let ordered: [LaunchTiers.Tier]

    init?(_ roles: ReadResult<LaunchRoles>?, _ tiers: ReadResult<LaunchTiers>?) {
        guard let roles, roles.partial == nil, let tiers, tiers.partial == nil else { return nil }
        let listing = tiers.value
        let rows = Dictionary(grouping: listing.tiers, by: \.name)
        guard Set(roles.value.roles.map(\.name)).count == roles.value.roles.count,
              Set(listing.order).count == listing.order.count, Set(listing.order) == Set(rows.keys),
              listing.tiers.count == listing.order.count, listing.tiers.allSatisfy({ $0.options.count <= 16 })
        else { return nil }
        self.roles = roles.value.roles
        self.listing = listing
        ordered = listing.order.compactMap { rows[$0]?.first }
    }
}

public enum ThreadModel: Hashable, Sendable {
    case automatic, listed(ModelChoice), custom
}

public struct LaunchChoices: Sendable {
    public internal(set) var role = ""
    public internal(set) var tier = ""
    public internal(set) var runtime = ""
    public internal(set) var model = ThreadModel.automatic
    public internal(set) var custom = ""
    public internal(set) var provider = ""
    public internal(set) var effort = ""

    var override: ModelChoice? {
        switch model {
        case .automatic: nil
        case .listed(let choice): choice
        case .custom: ModelChoice(model: custom, provider: provider)
        }
    }

    var fields: [String: String] {
        var result = ["tier": tier, "runtime": runtime, "effort": effort].filter { !$0.value.isEmpty }
        if let override {
            result["model"] = override.model
            result["provider"] = override.provider
        }
        return result
    }
}

private extension LaunchAgent.Model {
    var choice: ModelChoice { ModelChoice(model: id, provider: provider ?? "") }
}

private struct LaunchModels {
    let label: String
    let models: [ModelChoice]
    let providers, efforts: [String]
    let metadata: LaunchAgent.Model?
    let problem: String?

    init(agent: LaunchAgent?, choice: LaunchChoices, tier: LaunchTiers.Tier?, machine: LaunchMachine, now: Double) {
        let ordered = tier?.options.isEmpty == false
        let defaultID = (tier?.model[choice.runtime] ?? nil) ?? agent?.default_model
        let fallback = ModelChoice(model: defaultID ?? "Runtime default", provider: agent?.default_provider ?? "")
        if ordered { label = "Tier order" }
        else if agent == nil { label = "Controller default" }
        else { label = "Default (\(fallback.label))" }

        let roster = agent?.models ?? []
        var keys = Set<ModelChoice>()
        models = roster.compactMap { row in
            guard let agent, !row.hidden, !row.id.isEmpty,
                  machine.supports(row.provider ?? "", for: agent, at: now),
                  keys.insert(row.choice).inserted else { return nil }
            return row.choice
        }
        providers = Set(models.map(\.provider).filter { !$0.isEmpty }).sorted()
        let selected = choice.override ?? (ordered ? nil : fallback)
        metadata = roster.first { !$0.hidden && $0.choice == selected }
        var seen = Set<String>()
        efforts = (metadata?.efforts ?? []).filter { !$0.isEmpty && seen.insert($0).inserted }
        if let model = choice.override {
            guard let agent, machine.supports(model.provider, for: agent, at: now) else {
                problem = "Model provider unavailable."
                return
            }
            if choice.model == .custom {
                guard !model.model.isEmpty, model.model.utf8.count <= 1024,
                      model.model == model.model.trimmingCharacters(in: .whitespacesAndNewlines),
                      model.model.rangeOfCharacter(from: .controlCharacters) == nil,
                      model.provider.isEmpty || providers.contains(model.provider),
                      !roster.contains(where: { $0.hidden && $0.choice == model }) else {
                    problem = "Enter a valid single-line model ID and choose an available provider."
                    return
                }
            } else if !keys.contains(model) {
                problem = "Selected model unavailable."
                return
            }
        }
        problem = choice.effort.isEmpty || efforts.contains(choice.effort) ? nil : "Effort unavailable for this model."
    }
}

public struct LaunchPicker: Sendable {
    public let roles, tiers, runtimes, accounts, providers, efforts: [String]
    public let role, tierLabel, modelLabel: String
    public let models: [ModelChoice]
    public let hints: String
    public let problem: String?
    public let filters: [String: String]?
    public let summary: String
    let agent: LaunchAgent?

    public func matching(_ search: String) -> [ModelChoice] {
        search.isEmpty ? models : models.filter { $0.label.localizedCaseInsensitiveContains(search) }
    }

    init(_ draft: NewThreadDraft, machine: LaunchMachine, catalog: LaunchCatalog, now: Double) {
        let choice = draft.choices
        let framework = catalog.framework
        let declared = framework?.roles ?? []
        let builtins = ["agent", "orchestrator"].filter { name in
            machine.options?.accepts?.contains(name) == true && !declared.contains { $0.name == name }
        }
        let roles = builtins + declared.filter { $0.supports(machine) }.map(\.name)
        self.roles = roles
        let role = choice.role.isEmpty ? roles.first ?? "" : choice.role
        self.role = role
        let definition = declared.first { $0.name == role }
        let inherited = framework?.listing.role_tiers[role] ?? definition?.default_tier
        tierLabel = inherited.map { "Role default (\($0))" } ?? "Controller default"
        let tierName = choice.tier.isEmpty ? inherited : choice.tier
        tiers = framework?.listing.order ?? []
        let tier = framework?.ordered.first { $0.name == tierName }
        let ordered = tier?.options ?? []
        let agents = machine.installedAgents
        var seen = Set<String>()
        runtimes = agents.map(\.runtime).filter { seen.insert($0).inserted }
        let runtime = choice.runtime
        let matching = agents.filter { $0.runtime == runtime }
        accounts = matching.map(\.account)
        let agent: LaunchAgent?
        if let id = draft.account {
            agent = agents.first { $0.account == id }
        } else {
            agent = matching.first { $0.default == true } ?? matching.first
        }
        self.agent = agent
        func available(_ provider: String, on row: LaunchAgent) -> Bool {
            machine.supports(provider, for: row, at: now)
        }
        let menu = LaunchModels(agent: agent, choice: choice, tier: tier, machine: machine, now: now)
        modelLabel = menu.label
        models = menu.models
        providers = menu.providers
        efforts = menu.efforts
        let stamp = seconds(machine.options?.roster_at)
        let stale = stamp == 0 || now - stamp > 600 || stamp - now > 60
        var lines = [definition?.summary, definition?.runtime.map { "Role runtime default · " + $0 }, tier?.details]
            .compactMap { $0 }
        if !ordered.isEmpty { lines.append("The host tries matching options in order. Explicit choices narrow the list.") }
        if framework == nil {
            lines.append(catalog.features.contains(.frameworkRead) ? "Role and tier list unavailable." : "Enable framework-read for role defaults and tiers.")
        } else if tiers.isEmpty { lines.append("No tiers configured.") }
        if let name = framework?.listing.default { lines.append("Framework default · " + name) }
        for warning in framework?.listing.warnings ?? [] {
            lines += [warning.message ?? warning.code, warning.hint].compactMap { $0 }
        }
        if stale { lines.append("Model roster missing or stale. Refresh models on this host before overriding a model or effort.") }
        if let agent {
            lines.append("Account · " + agent.account)
            if !available("", on: agent) { lines.append("Native account signed out or exhausted. Choose a configured provider if available.") }
            if !machine.unavailableProviders.isEmpty {
                lines.append("Missing provider keys · " + machine.unavailableProviders.sorted().joined(separator: ", "))
            }
            if let window = menu.metadata?.window, window > 0 { lines.append("Reported context · \(window.formatted()) tokens") }
            let defaultEffort = choice.override == nil
                ? agent.default_effort ?? menu.metadata?.default_effort
                : menu.metadata?.default_effort ?? agent.default_effort
            if ordered.isEmpty, let level = (tier?.effort[runtime] ?? nil) ?? defaultEffort {
                lines.append("Default effort · " + level)
            }
        } else if runtime.isEmpty { lines.append("Choose a runtime to filter accounts and models.") }
        hints = lines.joined(separator: "\n")
        let candidates = agent.map { [$0] } ?? agents
        var fields = choice.fields
        fields["account"] = draft.account
        let problem: String? = {
            guard machine.isCurrent else { return "Launch catalog unavailable or incomplete." }
            if catalog.features.contains(.frameworkRead) && framework == nil { return "Refresh the role and tier list." }
            guard roles.contains(role) else { return "This host doesn’t support the selected interactive role." }
            if tierName != nil && tier == nil { return "Selected tier unavailable. Check the controller." }
            guard !agents.isEmpty else { return "No installed runtime with a known account." }
            if let id = draft.account, agent?.account != id { return "Selected account unavailable." }
            if !runtime.isEmpty && agent?.runtime != runtime { return "Runtime or account unavailable." }
            if stale && (choice.override != nil || !choice.effort.isEmpty) { return "Refresh the roster or use defaults." }
            if let problem = menu.problem { return problem }
            if !ordered.isEmpty {
                let matches = ordered.filter { option in
                    (definition?.runtime.map { $0 == option.runtime } ?? true)
                        && (runtime.isEmpty || option.runtime == runtime)
                        && (choice.override == nil || option.choice == choice.override)
                }
                guard !matches.isEmpty else { return "These filters don’t match the tier. Clear filters or change tier." }
                guard matches.contains(where: { option in
                    candidates.contains { $0.runtime == option.runtime && available(option.provider ?? "", on: $0) }
                }) else { return "No matching tier option has an available account or provider." }
            } else if !candidates.contains(where: { row in
                available(choice.override?.provider ?? row.default_provider ?? "", on: row)
            }) { return "Choose another account or provider." }
            return nil
        }()
        self.problem = problem
        filters = problem == nil ? fields : nil
        summary = ["Role · \(role)", "Tier · \(choice.tier.isEmpty ? tierLabel : choice.tier)",
                   "Runtime · \(runtime.isEmpty ? "Automatic" : runtime)", "Account · \(draft.account ?? "Default")",
                   "Model · \(choice.override?.label ?? modelLabel)", "Effort · \(choice.effort.isEmpty ? "Default" : choice.effort)"]
            .joined(separator: "\n")
    }
}

extension LaunchPicker {
    public func selectionLabel(_ model: ThreadModel) -> String {
        switch model {
        case .automatic: modelLabel
        case .custom: "Custom model"
        case .listed(let item): item.label
        }
    }
}
