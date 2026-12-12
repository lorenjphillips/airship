import Foundation

enum ComposerLabels {
    static func place(cwd: String, host: String) -> String { clipped(ProjectPath.name(cwd), 26) + " · " + clipped(host, 18) }

    static func clipped(_ text: String, _ limit: Int) -> String {
        guard text.count > limit, limit > 4 else { return text }
        let head = (limit - 1) / 2, tail = limit - 1 - head
        return text.prefix(head) + "…" + text.suffix(tail)
    }

    static func agent(runtime: String, account: String, multiple: Bool) -> String {
        let name = runtime.isEmpty ? "Agent" : RuntimeName.label(runtime)
        let label = AccountID.name(account)
        return multiple && !label.isEmpty ? name + " · " + clipped(label, 18) : name
    }

    static func model(_ id: String, effort: String, agent: LaunchAgent?, provider: String = "") -> String {
        let name = clipped(id.isEmpty ? "Default model" : agent?.model(id, provider: provider)?.name ?? ModelDisplay.readable(id), 28)
        return effort.isEmpty ? name : name + " · " + effort.capitalized
    }

    static func brand(_ runtime: String) -> String? { RuntimeName.brand(runtime) }

    static func reset(_ time: Double?) -> String? {
        guard let time, time > 0 else { return nil }
        let formatter = DateFormatter()
        let date = Date(timeIntervalSince1970: time)
        formatter.dateFormat = Calendar.current.isDateInToday(date) ? "HH:mm" : "EEE HH:mm"
        return "resets " + formatter.string(from: date)
    }
}

enum AgentRows {
    static func items(host: String, snapshot: LaunchSnapshot, runtime only: String? = nil, selected: (runtime: String, account: String), now: Double = Date().timeIntervalSince1970) -> [FinderItem] {
        let agents = (snapshot.host(host)?.agents ?? []).filter { only == nil || $0.runtime == only }
        return agents.map { agent in
            let runtime = agent.runtime ?? "", account = agent.account ?? ""
            let multiple = LaunchResolver.multipleAccounts(snapshot, host: host, runtime: runtime)
            let record = snapshot.account(host: host, id: account)
            let exhausted = record?.exhausted(at: now) == true
            let status = agent.installed == false ? nil : agent.signed_in == false ? "Signed out" : exhausted ? ComposerLabels.reset(record?.exhausted_until) ?? "Limit reached" : nil
            let identity = record?.identity ?? ""
            return FinderItem(id: runtime + "|" + account, title: ComposerLabels.agent(runtime: runtime, account: account, multiple: multiple),
                              subtitle: !identity.isEmpty ? identity : agent.version.map { "v" + $0 }, detail: status, icon: .brand(ComposerLabels.brand(runtime)),
                              checked: runtime == selected.runtime && (AccountID.name(account) == AccountID.name(selected.account) || !multiple),
                              disabledReason: agent.installed == false ? "Not installed" : nil,
                              meter: record?.windows?.isEmpty == false ? record?.usedPercent : nil)
        }
    }

    static func parse(_ id: String) -> (runtime: String, account: String) {
        guard let bar = id.firstIndex(of: "|") else { return (id, "") }
        return (String(id[..<bar]), String(id[id.index(after: bar)...]))
    }
}

enum ModelRows {
    static func items(agent: LaunchAgent?, selected: String, provider: String = "", effort: String, defaultTitle: String, query: String) -> [FinderItem] {
        let models = (agent?.models ?? []).sorted { ($0.provider_name ?? "", $0.provider ?? "") < ($1.provider_name ?? "", $1.provider ?? "") }
        let brand = ComposerLabels.brand(agent?.runtime ?? "")
        let searching = !query.trimmingCharacters(in: .whitespaces).isEmpty
        let fallback = agent?.default_model.flatMap { id in id.isEmpty ? nil : agent?.model(id, provider: agent?.default_provider ?? "")?.name ?? ModelDisplay.readable(id) }
        var rows = [FinderItem(id: "", title: defaultTitle, subtitle: fallback, icon: .brand(brand), checked: selected.isEmpty)]
        rows += models.filter { $0.id != nil && $0.id?.hasPrefix("<") != true && (searching || $0.hidden != true || $0.id == selected) }.map { model in
            FinderItem(id: model.choiceID, title: model.name, subtitle: model.name == model.id ? nil : model.id, badge: model.provider_name,
                       detail: model.id == selected && (model.provider ?? "") == provider && !effort.isEmpty ? effort.capitalized : nil, icon: .brand(model.provider == nil ? brand : nil), checked: model.id == selected && (model.provider ?? "") == provider, monoSubtitle: true)
        }
        if !selected.isEmpty, agent?.model(selected, provider: provider) == nil {
            rows.append(FinderItem(id: provider.isEmpty ? selected : provider + "\u{1f}" + selected, title: ModelDisplay.readable(selected), subtitle: selected, icon: .brand(provider.isEmpty ? brand : nil), checked: true, monoSubtitle: true))
        }
        guard searching else { return rows }
        let typed = query.trimmingCharacters(in: .whitespaces)
        var matches = FinderState.filter(rows, query: typed)
        if !typed.contains(" "), !rows.contains(where: { $0.id == typed }) {
            matches.append(FinderItem(id: typed, title: "Use " + typed, subtitle: "custom model id", icon: .symbol("plus")))
        }
        return matches
    }

    static func sections(agent: LaunchAgent?, selected: String, provider: String, effort: String, defaultTitle: String, query: String) -> [FinderSection] {
        let rows = items(agent: agent, selected: selected, provider: provider, effort: effort, defaultTitle: defaultTitle, query: query)
        var groups: [String: String] = [:]
        var titles: [String: String] = [:]
        for model in agent?.models ?? [] {
            guard let provider = model.provider, !provider.isEmpty else { continue }
            groups[model.choiceID] = provider
            titles[provider] = model.provider_name ?? provider
        }
        var sections: [FinderSection] = []
        var indices: [String: Int] = [:]
        for row in rows {
            let group = groups[row.id] ?? selection(row.id, agent: nil).provider
            if let index = indices[group] {
                sections[index].items.append(row)
            } else {
                indices[group] = sections.count
                sections.append(FinderSection(id: group, title: group.isEmpty ? nil : titles[group] ?? group, items: [row]))
            }
        }
        return sections
    }

    static func efforts(agent: LaunchAgent?, model: String, provider: String = "") -> [String] {
        let id = model.isEmpty ? agent?.default_model ?? "" : model
        return agent?.model(id, provider: model.isEmpty ? agent?.default_provider ?? "" : provider)?.efforts ?? []
    }

    static func selection(_ choice: String, agent: LaunchAgent?) -> (model: String, provider: String) {
        if let model = agent?.models?.first(where: { $0.choiceID == choice }) {
            return (model.id ?? "", model.provider ?? "")
        }
        if let separator = choice.firstIndex(of: "\u{1f}") {
            return (String(choice[choice.index(after: separator)...]), String(choice[..<separator]))
        }
        return (choice, "")
    }

    static func step(_ effort: String, by delta: Int, efforts: [String]) -> String {
        let options = [""] + efforts
        let index = options.firstIndex(of: effort) ?? 0
        return options[(index + delta + options.count) % options.count]
    }
}

enum UnitSettings {
    static func modelFlags(_ model: String, provider: String, currentModel: String, currentProvider: String) -> [String]? {
        guard !model.isEmpty, model != currentModel || provider != currentProvider else { return nil }
        let flags = ["--model", model]
        return provider == currentProvider ? flags : flags + ["--provider", provider]
    }

    static func argv(_ name: String, flags: [String], now: Bool) -> [String] {
        ["set", name] + flags + ["--apply", now ? "now" : "idle"]
    }
}

enum UnitAccount {
    static func restartArgv(_ unit: Unit, account: String) -> [String] {
        ["restart", unit.commandTarget, "--account", AccountID.name(account)]
    }
}

enum AccountCommands {
    static func add(runtime: String, name: String) -> [String] { ["accounts", "add", runtime, name] }
    static func makeDefault(_ id: String) -> [String] { ["accounts", "default", id] }
    static func remove(_ id: String) -> [String] { ["accounts", "rm", id] }
    static func signIn(_ id: String) -> [String] { ["accounts", "sign-in", id] }
    static func removalPrompt(name: String, runtime: String, machine: String) -> String {
        "Remove \(name)? This deletes its \(runtime) sign-in and everything stored under this account on \(machine). It cannot be undone."
    }
    static func removalHint(code: String?) -> String? {
        code == "busy" ? "Nothing was removed. Stop those threads or switch them to another account, then remove it again." : nil
    }

    static func validName(_ name: String) -> Bool {
        !name.isEmpty && name.count <= 32 && name.allSatisfy { ($0.isLowercase && $0.isLetter && $0.isASCII) || ($0.isNumber && $0.isASCII) || $0 == "-" } && name.first != "-"
    }
}

enum LimitNotice {
    static func title(runtime: String, account: String, multiple: Bool) -> String {
        ComposerLabels.agent(runtime: runtime, account: account, multiple: multiple) + " reached its usage limit"
    }

    static func detail(until: Double?, alternative: RuntimeAccount?) -> String {
        let reset = ComposerLabels.reset(until).map { $0.prefix(1).uppercased() + $0.dropFirst() + "." }
        if let alternative { return [reset, "Continue the same conversation on " + alternative.displayName + ", or wait."].compactMap { $0 }.joined(separator: " ") }
        return [reset, "No other signed-in account has capacity on this machine."].compactMap { $0 }.joined(separator: " ")
    }
}
