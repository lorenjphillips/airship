import Foundation

struct LaunchTarget: Codable, Equatable, Sendable {
    var host = ""
    var cwd = ""
    var runtime = ""
    var account = ""
    var model = ""
    var effort = ""
    var provider = ""
    var worktree = false

    init(host: String = "", cwd: String = "", runtime: String = "", account: String = "", model: String = "", effort: String = "", provider: String = "", worktree: Bool = false) {
        self.host = host; self.cwd = cwd; self.runtime = runtime; self.account = account
        self.model = model; self.effort = effort; self.provider = provider; self.worktree = worktree
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        host = try values.decodeIfPresent(String.self, forKey: .host) ?? ""
        cwd = try values.decodeIfPresent(String.self, forKey: .cwd) ?? ""
        runtime = try values.decodeIfPresent(String.self, forKey: .runtime) ?? ""
        account = try values.decodeIfPresent(String.self, forKey: .account) ?? ""
        model = try values.decodeIfPresent(String.self, forKey: .model) ?? ""
        effort = try values.decodeIfPresent(String.self, forKey: .effort) ?? ""
        provider = try values.decodeIfPresent(String.self, forKey: .provider) ?? ""
        worktree = try values.decodeIfPresent(Bool.self, forKey: .worktree) ?? false
    }

    func argv(role: String, requestID: String?, prompt: String, multipleAccounts: Bool) -> [String] {
        var args = ["start"]
        if let requestID { args.append(Self.threadName(cwd: cwd, requestID: requestID)) }
        args += ["--role", role, "--host", host]
        if !runtime.isEmpty { args += ["--runtime", runtime] }
        if multipleAccounts, !account.isEmpty { args += ["--account", AccountID.name(account)] }
        args += ["--cwd", cwd.isEmpty ? "~" : cwd]
        if worktree { args.append("--worktree") }
        if !model.isEmpty {
            args += ["--model", model]
            args += ["--provider", provider]
        }
        if !effort.isEmpty { args += ["--effort", effort] }
        if let requestID { args += ["--request-id", requestID] }
        let text = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        args += text.isEmpty ? ["--idle"] : ["--prompt", prompt]
        return args
    }
}

extension LaunchTarget {
    static func threadName(cwd: String, requestID: String) -> String {
        let folder = cwd.split(separator: "/").last.map(String.init) ?? ""
        var slug = ""
        for scalar in folder.lowercased().unicodeScalars {
            let plain = ("a"..."z").contains(scalar) || ("0"..."9").contains(scalar)
            if plain { slug.unicodeScalars.append(scalar) } else if !slug.hasSuffix("-"), !slug.isEmpty { slug.append("-") }
        }
        while slug.hasSuffix("-") { slug.removeLast() }
        if slug.isEmpty || slug == "~" { slug = "thread" }
        let tag = requestID.lowercased().filter { $0.isHexDigit }.prefix(6)
        return String(slug.prefix(24)) + "-" + (tag.isEmpty ? "0000" : String(tag))
    }
}

struct LaunchAttempt: Codable, Equatable, Sendable {
    var target: LaunchTarget
    var text: String
    var files: [String]
    var terminal: Bool
    var prompt: String?
    var role: String
    var multipleAccounts: Bool
}

enum StagedFiles {
    static func kept(_ count: Int, on title: String) -> String {
        "\(count) file\(count == 1 ? "" : "s") kept in the chat draft of \(title)"
    }
    static func hint(terminal: Bool) -> String {
        terminal ? "Nothing was typed or sent. Switch the thread to chat to send them." : "Nothing was sent. Open the thread to send them."
    }
}

enum LaunchIssue: Equatable {
    case unreachable, full, notInstalled, signedOut

    var message: String {
        switch self {
        case .unreachable: "This machine is not reachable"
        case .full: "This machine has no free session slots"
        case .notInstalled: "This agent is not installed on this machine"
        case .signedOut: "This agent is signed out on this machine"
        }
    }
}

enum LaunchResolver {
    static func role(accepts: [String]?) -> String {
        guard let accepts, !accepts.isEmpty else { return "orchestrator" }
        return ["orchestrator", "agent"].first(where: accepts.contains) ?? accepts[0]
    }

    static func accepts(_ host: LaunchHost) -> Bool { accepts(host.accepts) }

    static func accepts(_ accepts: [String]?) -> Bool {
        guard let accepts, !accepts.isEmpty else { return true }
        return accepts.contains("orchestrator") || accepts.contains("agent")
    }

    static func initial(snapshot: LaunchSnapshot, local: String?, inherit: (host: String, cwd: String)? = nil, saved: LaunchTarget? = nil, known: [String] = []) -> LaunchTarget {
        var target = saved ?? snapshot.last ?? LaunchTarget()
        if let inherit {
            let previous = target
            target.host = inherit.host; target.cwd = inherit.cwd; target.worktree = false
            if let project = snapshot.projects.first(where: { $0.host == inherit.host && $0.path == inherit.cwd }), let runtime = project.runtime {
                target.runtime = runtime; target.account = project.account ?? ""
                target.model = project.model ?? ""; target.effort = project.effort ?? ""; target.provider = ""
            }
            return repair(target, previous: previous, snapshot: snapshot, local: local, known: known)
        }
        return repair(target, previous: nil, snapshot: snapshot, local: local, known: known)
    }

    static func repair(_ proposed: LaunchTarget, previous: LaunchTarget?, snapshot: LaunchSnapshot, local: String?, known: [String] = [], now: Double = Date().timeIntervalSince1970) -> LaunchTarget {
        var target = proposed
        let hosts = snapshot.hosts
        if target.host.isEmpty || (!hosts.isEmpty && snapshot.host(target.host) == nil && !known.contains(target.host)) {
            let fallback = defaultHost(hosts, local: local) ?? (target.host.isEmpty ? local ?? "local" : target.host)
            if !target.host.isEmpty, target.host != "local", fallback != target.host { target.cwd = ""; target.worktree = false }
            target.host = fallback
        }
        let host = snapshot.host(target.host)
        let hostChanged = previous.map { $0.host != target.host } ?? true
        if target.cwd.isEmpty {
            target.cwd = host?.last?.cwd ?? recentFolder(snapshot.projects, host: target.host) ?? "~"
        }
        guard let host, let agents = host.agents, !agents.isEmpty else { return target }
        let project = snapshot.projects.first { $0.host == target.host && $0.path == target.cwd }
        let remembered: LaunchLast? = host.last?.cwd == target.cwd || project?.runtime == nil ? host.last
            : LaunchLast(cwd: project?.path, runtime: project?.runtime, account: project?.account, model: project?.model, effort: project?.effort)
        let stranded = hostChanged && !host.agents(runtime: target.runtime).contains(where: \.usable) && agents.contains(where: \.usable)
        if target.runtime.isEmpty || host.agents(runtime: target.runtime).isEmpty || stranded {
            let blank = target.runtime.isEmpty
            let candidates = [remembered?.runtime, host.last?.runtime].compactMap { $0 }
            target.runtime = candidates.first { runtime in host.agents(runtime: runtime).contains(where: \.usable) }
                ?? agents.first(where: \.usable)?.runtime ?? candidates.first { !host.agents(runtime: $0).isEmpty } ?? agents.first?.runtime ?? target.runtime
            target.account = ""
            if blank, target.model.isEmpty, target.runtime == remembered?.runtime {
                target.model = remembered?.model ?? ""
                if target.effort.isEmpty { target.effort = remembered?.effort ?? "" }
            }
        }
        if let owner = AccountID.runtime(target.account), owner != target.runtime { target.account = "" }
        let rows = host.agents(runtime: target.runtime)
        let runtimeChanged = previous.map { $0.runtime != target.runtime } ?? true
        if target.account.isEmpty || host.agent(runtime: target.runtime, account: target.account) == nil
            || ((hostChanged || runtimeChanged) && exhausted(target.account, host: target.host, snapshot: snapshot, now: now)) {
            let account = remembered?.runtime == target.runtime ? remembered?.account : host.last?.runtime == target.runtime ? host.last?.account : nil
            let ordered = ([account].compactMap { $0 }.compactMap { host.agent(runtime: target.runtime, account: $0) } + rows.filter { snapshot.account(host: target.host, id: $0.account ?? "")?.default == true } + rows)
            let open = ordered.first { $0.usable && !exhausted($0.account ?? "", host: target.host, snapshot: snapshot, now: now) }
            target.account = (open ?? ordered.first(where: \.usable) ?? ordered.first)?.account ?? ""
        }
        guard let agent = host.agent(runtime: target.runtime, account: target.account) else { return target }
        let models = agent.models ?? []
        if hostChanged || runtimeChanged {
            if !target.model.isEmpty, !models.isEmpty, agent.model(target.model, provider: target.provider) == nil { target.model = ""; target.provider = "" }
        }
        if let model = agent.model(effectiveModel(target, agent: agent), provider: effectiveProvider(target, agent: agent)), let efforts = model.efforts, !target.effort.isEmpty, !efforts.contains(target.effort) {
            target.effort = ""
        }
        if let model = agent.model(target.model, provider: target.provider) { target.provider = model.provider ?? "" }
        return target
    }

    static func effectiveModel(_ target: LaunchTarget, agent: LaunchAgent?) -> String {
        target.model.isEmpty ? agent?.default_model ?? "" : target.model
    }

    static func effectiveEffort(_ target: LaunchTarget, agent: LaunchAgent?) -> String {
        target.effort.isEmpty ? agent?.default_effort ?? "" : target.effort
    }

    static func effectiveProvider(_ target: LaunchTarget, agent: LaunchAgent?) -> String {
        target.model.isEmpty ? agent?.default_provider ?? "" : target.provider
    }

    static func issue(_ target: LaunchTarget, snapshot: LaunchSnapshot) -> LaunchIssue? {
        guard let host = snapshot.host(target.host) else { return nil }
        if !host.isReachable { return .unreachable }
        if host.capacity?.free == false { return .full }
        guard let agent = host.agent(runtime: target.runtime, account: target.account) else { return nil }
        if agent.installed == false { return .notInstalled }
        if agent.signed_in == false && effectiveProvider(target, agent: agent).isEmpty { return .signedOut }
        return nil
    }

    static func multipleAccounts(_ snapshot: LaunchSnapshot, host: String, runtime: String) -> Bool {
        (snapshot.host(host)?.agents(runtime: runtime).count ?? 0) > 1
    }

    static func exhausted(_ account: String, host: String, snapshot: LaunchSnapshot, now: Double) -> Bool {
        snapshot.account(host: host, id: account)?.exhausted(at: now) ?? false
    }

    static func alternative(to account: String, runtime: String, host: String, snapshot: LaunchSnapshot, now: Double = Date().timeIntervalSince1970) -> RuntimeAccount? {
        snapshot.accounts(host: host, runtime: runtime)
            .filter { $0.id != account && $0.signed_in != false && !$0.exhausted(at: now) }
            .min { $0.usedPercent < $1.usedPercent }
    }

    private static func defaultHost(_ hosts: [LaunchHost], local: String?) -> String? {
        if let local, hosts.contains(where: { $0.host == local && $0.isReachable && accepts($0) }) { return local }
        return hosts.first { $0.isReachable && accepts($0) }?.host ?? local ?? hosts.first?.host
    }

    private static func recentFolder(_ projects: [ProjectEntry], host: String) -> String? {
        projects.filter { $0.host == host && $0.last_used != nil }.max { ($0.last_used ?? 0) < ($1.last_used ?? 0) }?.path
    }
}
