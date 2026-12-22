import Foundation

enum ReportPart: String, CaseIterable, Sendable {
    case accounts = "Accounts", spend = "Token spend", providers = "Providers", roster = "Model roster"

    var feature: MobileCapability {
        switch self {
        case .accounts, .spend: .usage
        case .providers, .roster: .providers
        }
    }
}

struct ReportData: Codable, Sendable {
    var accounts: [UsageAccount]?
    let complete: Bool?
    let tokens: UInt64?
    let scope: String?
    let tokens_complete: Bool?
    let providers: [Provider]?
    let agents: [Agent]?

    struct Provider: Codable, Sendable {
        let id: String
        let name: String?
        let key_present: Bool?
    }
    struct Agent: Codable, Sendable {
        let account, runtime: String
        let installed, signed_in: Bool?
        let models: [Model]?
    }
    struct Model: Codable, Sendable {
        let id: String
        let provider: String?
        let hidden: Bool?
        let efforts: [String]?
    }

    func contains(_ part: ReportPart) -> Bool {
        switch part {
        case .accounts: accounts != nil
        case .providers: providers != nil
        case .spend: scope == "retained_sessions"
        case .roster: agents != nil
        }
    }
}

public struct UsageWindow: Codable, Sendable {
    public let id: String
    let used_percent, observed_at, resets_at: Double?
    let state: String?

    public enum Phase: String, Sendable {
        case current = "Current", stale = "Stale", reset = "Reset passed", unknown = "No reading"
    }

    public func reading(at now: Date) -> (phase: Phase, percent: Double?) {
        let time = now.timeIntervalSince1970
        if state == "reset_passed" || resets_at.map({ $0 <= time }) == true { return (.reset, nil) }
        guard let value = used_percent, (0...100).contains(value),
              let observed = observed_at, observed > 0, state != "unknown" else { return (.unknown, nil) }
        let stale = state == "stale" || time - observed > 900 || observed - time > 60
        return (stale ? .stale : .current, value)
    }

    public var reset: Date? { resets_at.map(Date.init(timeIntervalSince1970:)) }

    var fullUntil: Double? { (used_percent ?? 0) >= 100 ? resets_at : nil }

    func isNewer(than other: UsageWindow, at now: Double) -> Bool {
        (observed_at ?? 0) > (other.observed_at ?? 0) && resets_at.map { $0 > now } != false
    }
}

public struct UsageAccount: Codable, Sendable {
    public let id, runtime: String
    let name, plan: String?
    let signed_in: Bool?
    let exhausted_until: Double?
    let windows: [UsageWindow]?

    public var limits: [UsageWindow] { windows ?? [] }
    public var title: String { [runtime, name ?? id, plan].compactMap { $0 }.joined(separator: " · ") }

    func isExhausted(at now: Date) -> Bool {
        (exhausted_until ?? 0) > now.timeIntervalSince1970 || limits.contains { $0.reading(at: now) == (.current, 100) }
    }

    func keepingUnread(from kept: UsageAccount, at now: Double) -> UsageAccount {
        let merged = limits.map { window in
            kept.limits.first { $0.id == window.id && $0.isNewer(than: window, at: now) } ?? window
        } + kept.limits.filter { old in !limits.contains { $0.id == old.id } }
        let until = [unexplainedLimit, kept.unexplainedLimit].compactMap { $0 } + merged.compactMap(\.fullUntil)
        return UsageAccount(id: id, runtime: runtime, name: name, plan: plan ?? kept.plan, signed_in: signed_in,
                            exhausted_until: until.filter { $0 > now }.max(), windows: merged)
    }

    private var unexplainedLimit: Double? {
        exhausted_until.flatMap { limit in
            limits.compactMap(\.fullUntil).contains { abs($0 - limit) < 1 } ? nil : limit
        }
    }

    public func status(at now: Date) -> String {
        if signed_in == false { return "Signed out. Sign in under Accounts on this host." }
        if let until = exhausted_until, until > now.timeIntervalSince1970 {
            return "Exhausted until " + Date(timeIntervalSince1970: until).formatted()
        }
        if isExhausted(at: now) { return "Exhausted" }
        if limits.isEmpty { return "No limit reading yet" }
        return signed_in == true ? "Signed in" : "Sign-in unknown"
    }
}

public struct ProviderAvailability: Sendable {
    public let title, status: String
    public let choices: [String]
}

public struct UsageReport: Sendable {
    private var data: [ReportPart: ReportData] = [:]
    private var stale: Set<ReportPart> = []

    mutating func update(_ part: ReportPart, _ result: ReadResult<ReportData>?,
                         at now: Double = Date().timeIntervalSince1970) {
        guard let result, result.value.contains(part) else { stale.insert(part); return }
        var next = result.value
        let incomplete = part == .accounts && next.complete == false
        if incomplete {
            next.accounts = next.accounts?.map { row in
                accounts?.first { $0.id == row.id }.map { row.keepingUnread(from: $0, at: now) } ?? row
            }
        }
        data[part] = next
        if result.partial == nil && !incomplete { stale.remove(part) } else { stale.insert(part) }
    }

    mutating func invalidate() { stale.formUnion(data.keys) }

    public var issues: [String] {
        ReportPart.allCases.filter(stale.contains).map {
            $0.rawValue + (data[$0] == nil ? " unavailable" : " incomplete or stale")
        }
    }

    public var accounts: [UsageAccount]? { data[.accounts]?.accounts }

    public var spend: String? {
        guard let snapshot = data[.spend] else { return nil }
        guard let tokens = snapshot.tokens else { return "Retained token spend unknown" }
        return tokens.formatted() + " retained session tokens" + (snapshot.tokens_complete == true ? "" : " (partial)")
    }

    public var providers: [ProviderAvailability]? {
        guard let providers = data[.providers]?.providers else { return nil }
        var choices: [String: [String]] = [:]
        for agent in data[.roster]?.agents ?? [] where agent.installed == true {
            for model in agent.models ?? [] where model.hidden != true && !model.id.isEmpty {
                guard let provider = model.provider, !provider.isEmpty else { continue }
                choices[provider, default: []].append("\(agent.runtime) · \(agent.account) · \(model.id)")
            }
        }
        return providers.map { provider in
            let models = choices[provider.id] ?? []
            let status: String
            if stale.contains(.providers) { status = "Key availability unknown" }
            else if provider.key_present == false { status = "Missing key. Set it under Providers on this host." }
            else if provider.key_present != true { status = "Key availability unknown" }
            else if stale.contains(.roster) || data[.roster] == nil { status = "Key present · roster unavailable" }
            else if models.isEmpty { status = "No supported models on installed runtimes" }
            else { status = "Key present · available" }
            return ProviderAvailability(title: provider.name.map { "\($0) (\(provider.id))" } ?? provider.id,
                                        status: status, choices: models)
        }
    }
}

extension MobileStore {
    public var reportHosts: [String] {
        hosts.compactMap(\.id).filter { validHost($0) && host($0) != nil }
    }

    public var reportFeatures: Set<MobileCapability> { capabilities.intersection([.usage, .providers]) }

    public func canRefreshReport(_ id: String) -> Bool {
        guard !reportFeatures.isEmpty, phase == .online, host(id)?.acceptsWrites == true else { return false }
        return !reads.isFull && !reads.loading.contains(.report(id))
    }

    public func reportAvailability(_ id: String) -> Availability {
        if phase == .connecting { return .loading }
        guard !reportFeatures.isEmpty else { return .unsupported }
        guard phase == .online, host(id)?.acceptsWrites == true else { return .stale }
        if reads.loading.contains(.report(id)) { return .loading }
        return reports[id] == nil ? .idle : .available
    }
}
