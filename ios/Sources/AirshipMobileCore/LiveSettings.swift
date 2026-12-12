import Foundation
import Observation

public struct ModelChoice: Hashable, Sendable {
    public let model, provider: String
    public var label: String { "\(model) · \(provider.isEmpty ? "Native" : provider)" }
}

public struct ModelPicker: Sendable {
    public let choices: [ModelChoice]
    private let levels: [ModelChoice: [String]]
    private let current: ModelChoice
    public var selection: ModelChoice? { didSet { effort = "" } }
    public var effort = ""
    public var efforts: [String] { levels[selection ?? current] ?? [] }

    init(agent: LaunchAgent, current: ModelChoice) {
        self.current = current
        var levels: [ModelChoice: [String]] = [:], choices: [ModelChoice] = []
        for row in agent.models where !row.hidden && !row.id.isEmpty {
            let key = ModelChoice(model: row.id, provider: row.provider ?? "")
            guard levels[key] == nil, !key.provider.isEmpty || agent.signed_in != false else { continue }
            levels[key] = row.efforts
            if key != current { choices.append(key) }
        }
        self.choices = choices
        self.levels = levels
    }
}

extension UnitStatus {
    var currentModel: ModelChoice { ModelChoice(model: model ?? "Runtime default", provider: provider ?? "") }

    public var settingsSummary: String {
        let context = [ctx_tokens, ctx_window, ctx_limit].map { $0?.formatted() ?? "unknown" }
        var lines = [currentModel.label, "Effort \(effort ?? "default") · \(account ?? "Account unknown")",
                     "Context \(context[0]) used · \(context[1]) window · \(context[2]) limit"]
        if let next = pending {
            let choice = ModelChoice(model: next.model ?? "Runtime default", provider: next.provider ?? "")
            let limit = next.ctx_limit?.formatted() ?? next.ctx_limit_source ?? "default"
            lines.append("Pending (\(next.apply ?? "unknown")) · \(choice.label) · effort \(next.effort ?? "default") · limit \(limit)")
        }
        return (lines + [model_warning, caps_reason].compactMap { $0 }).joined(separator: "\n")
    }
}

public struct LiveReview: Equatable, Sendable {
    let id: UUID
    let source: ConversationReference
    let fields: [String: String]
    public let summary: String
    var account: String? { fields["account"] }
    public var interrupts: Bool { fields["interrupt"] != nil }
}

@Observable @MainActor
public final class LiveSettings {
    public let source: ConversationReference
    let owner: UUID
    let original: UnitStatus
    let id = UUID()
    public var picker: ModelPicker
    public let accounts: [String]
    public let usage: String
    public let canWait: Bool
    public var account = ""
    public var limit = ""
    public var immediate = false
    public var supportsLimit: Bool { original.caps?.refresh == true }
    private let expires = ContinuousClock.now + .seconds(300)

    init?(source: ConversationReference, owner: UUID, unit: UnitStatus, roster: LaunchOptions,
          accounts: [UsageAccount], now: Date) {
        let hosts = roster.hosts.filter { $0.host == source.target.host }
        guard !roster.truncated_hosts.contains(source.target.host), hosts.count == 1, let host = hosts.first, host.reachable, host.error == nil,
              let agents = host.agents, let runtime = unit.runtime, let active = unit.account else { return nil }
        let installed = agents.filter { $0.runtime == runtime && $0.installed == true }
        let matches = installed.filter { $0.account == active }
        guard matches.count == 1, let agent = matches.first else { return nil }
        self.source = source
        self.owner = owner
        original = unit
        picker = ModelPicker(agent: agent, current: unit.currentModel)
        let rows = accounts.filter { $0.runtime == runtime && $0.id.hasPrefix(runtime + ":") }
        let available = Set(installed.filter { $0.signed_in != false }.map(\.account))
        self.accounts = rows.filter { row in
            row.id != active && available.contains(row.id) && row.signed_in == true &&
                !row.isExhausted(at: now)
        }.map(\.id)
        let current = rows.first { $0.id == active }
        canWait = unit.blocked?.kind == "limit" || current?.isExhausted(at: now) == true
        let windows: [String] = current?.limits.map { window in
            let reading = window.reading(at: now)
            let percent = reading.percent.map { " · " + $0.formatted() + "%" } ?? ""
            return window.id + percent + " · " + reading.phase.rawValue
        } ?? []
        let status = current?.status(at: now) ?? "Account usage unknown"
        usage = ([status] + windows).joined(separator: "\n")
    }

    func matches(_ unit: UnitStatus?) -> Bool {
        guard let unit else { return false }
        return ContinuousClock.now < expires && unit.account == original.account && unit.runtime == original.runtime
            && unit.pending == original.pending && unit.currentModel == original.currentModel
            && unit.effort == original.effort && unit.ctx_limit == original.ctx_limit && unit.caps == original.caps
            && unit.session_id == original.session_id && unit.blocked == original.blocked
    }

    public var review: LiveReview? {
        guard let launch = source.launchID, let revision = source.revision else { return nil }
        var fields = ["target": source.target.id, "launch_id": launch, "conversation_revision": String(revision)]
        var lines = [source.label]
        if !account.isEmpty {
            guard accounts.contains(account) else { return nil }
            fields["account"] = account
            lines.append("Restart from \(original.account ?? "") on \(account). The host copies the conversation to that account. Further work uses its limits. The previous account’s reset time stays the same.")
        } else {
            if let choice = picker.selection {
                guard picker.choices.contains(choice) else { return nil }
                fields["model"] = choice.model
                fields["provider"] = choice.provider
                lines.append(choice.label)
            }
            if !picker.effort.isEmpty && picker.effort != original.effort {
                guard picker.efforts.contains(picker.effort) else { return nil }
                fields["effort"] = picker.effort
                lines.append("Effort \(picker.effort)")
            } else if picker.selection != nil {
                lines.append("Effort \(original.effort ?? "default") kept")
            }
            if !limit.isEmpty {
                guard supportsLimit, let value = Int(limit.dropLast(limit.hasSuffix("%") ? 1 : 0)),
                      limit.hasSuffix("%") ? (1...95).contains(value) : value >= 50000 else { return nil }
                fields["ctx_limit"] = limit
                lines.append("Context limit \(limit)")
            }
            guard lines.count > 1 else { return nil }
            fields["apply"] = immediate ? "now" : "idle"
            lines.append(immediate ? "Apply now." : "Restart when idle if needed. A live context limit may take effect sooner.")
        }
        if immediate || !account.isEmpty {
            fields["interrupt"] = "yes"
            lines.append("Restarting now can interrupt work and lose unsaved progress.")
        }
        return LiveReview(id: id, source: source, fields: fields, summary: lines.joined(separator: "\n"))
    }
}

struct SettingsReceipt: Codable, Sendable {
    let unit, apply, session_id: String?
    let pending, resumed: Bool?

    func message(for review: LiveReview, original: UnitStatus) throws -> String {
        guard review.source.target.matchesResponse(unit: unit, host: nil, allowName: true) else { throw MobileError.uncertain }
        if let account = review.account {
            guard resumed != nil, original.session_id == nil || (session_id == original.session_id && resumed == true)
                else { throw MobileError.uncertain }
            return "Restarted on \(account)"
        }
        guard pending == true, apply == review.fields["apply"] else { throw MobileError.uncertain }
        return review.interrupts ? "Immediate change accepted" : "Change accepted for idle"
    }
}

extension MobileStore {
    public func canEditSettings(_ source: ConversationReference, owner: UUID) -> Bool {
        guard isSelected(source, owner: owner), source.supportsGuard, isLive(source.target),
              capabilities.isSuperset(of: [.launchRead, .liveSettings]), composerMode(for: source) == .editable,
              let unit = unit(source.target), unit.process_kind == "session", unit.caps?.restart == true,
              unit.permissions?.read_only != true, host(source.target.host)?.permissions?.read_only != true,
              ["working", "asked", "needs_you", "idle"].contains(unit.activity ?? "") else { return false }
        return unit.pending == nil && maySubmit(.settings(source.target)) && maySubmit(.session(source.target))
    }

    public func loadSettings(_ source: ConversationReference, owner: UUID) async {
        guard canEditSettings(source, owner: owner), let client, let current = unit(source.target) else { return }
        settings = nil
        let host = source.target.host, generation = self.generation
        let ticket = reads.start(host: host, kind: .settings, request: .settings(source)) { [weak self] in
            guard let roster = try? await client.request(.launchOptions), roster.partial?.details?.hosts?[host] == nil,
                  !Task.isCancelled, let result = try? await client.request(.accounts(on: host)),
                  result.partial == nil, !Task.isCancelled,
                  let self, generation == self.generation, self.canEditSettings(source, owner: owner),
                  let draft = LiveSettings(source: source, owner: owner, unit: current, roster: roster.value,
                                           accounts: result.value.accounts, now: Date()), draft.matches(self.unit(source.target)) else { return }
            self.settings = draft
        }
        if let ticket { await reads.wait(for: ticket) }
    }

    func invalidateChangedSettings() {
        if let settings, !canEditSettings(settings.source, owner: settings.owner) || !settings.matches(unit(settings.source.target)) {
            self.settings = nil
        }
    }

    public func cancelSettings(owner: UUID) {
        if settings?.owner == owner { settings = nil }
    }

    @discardableResult
    public func confirm(_ review: LiveReview, allowInterruption: Bool) async -> Bool {
        let target = review.source.target
        guard let settings, settings.review == review, !review.interrupts || allowInterruption,
              settings.matches(unit(target)), canEditSettings(review.source, owner: settings.owner) else { return false }
        self.settings = nil
        return await write(.settings(target), text: "") { client in
            let receipt = try await client.request(.change(review))
            return try receipt.value.message(for: review, original: settings.original)
        }
    }
}
