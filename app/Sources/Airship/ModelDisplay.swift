import Foundation

struct ModelDisplay {
    let name: String
    let providerName: String
    let brand: String?
    let identifier: String

    init(model: String, provider: String = "", runtime: String, models: [ModelEntry]) {
        let entry = models.first { $0.id == model && ($0.provider ?? "") == provider }
        identifier = model
        let label = entry?.label?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        name = model.isEmpty ? "Default model" : !label.isEmpty && label != model ? label : Self.readable(model)
        let vendor = provider.isEmpty ? (RuntimeName.brand(runtime) ?? "") : provider.lowercased()
        brand = ["openai", "anthropic", "antigravity"].contains(vendor) ? vendor : nil
        let supplied = entry?.provider_name?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        providerName = !supplied.isEmpty ? supplied : vendor == "openai" ? "OpenAI" : vendor == "anthropic" ? "Anthropic" : vendor == "antigravity" ? "Google Antigravity" : provider.isEmpty ? "Model" : Self.readable(provider)
    }

    var help: String { identifier.isEmpty ? name : "\(providerName) · \(name)\nModel ID: \(identifier)" }

    static func readable(_ identifier: String) -> String {
        let version = identifier.replacingOccurrences(of: #"(?<=[0-9])-(?=[0-9])"#, with: ".", options: .regularExpression)
        let words = version.replacingOccurrences(of: #"[-_/]+"#, with: " ", options: .regularExpression).split(whereSeparator: { $0.isWhitespace })
        let title = words.map { word -> String in
            let text = String(word)
            if ["gpt", "ai", "api"].contains(text.lowercased()) { return text.uppercased() }
            return text.prefix(1).uppercased() + text.dropFirst()
        }.joined(separator: " ")
        return title.isEmpty ? "Custom model" : title
    }
}

enum RuntimeName {
    static let all = ["claude", "codex", "antigravity"]
    static func brand(_ runtime: String) -> String? {
        switch runtime {
        case "claude": return "anthropic"
        case "codex": return "openai"
        case "antigravity": return "antigravity"
        default: return nil
        }
    }
    static func refreshUnavailable(_ runtime: String) -> String? {
        switch runtime {
        case "codex": return nil
        case "claude": return "Automatic refresh is unavailable because Airship cannot verify where input will go after clearing the conversation. Auto Nudges remain available."
        case "antigravity": return "Antigravity does not report context usage or support automatic refresh in Airship."
        default: return "This runtime does not support automatic refresh in Airship."
        }
    }

    static func terminalSignIn(_ runtime: String) -> Bool { runtime == "antigravity" }

    static func label(_ runtime: String) -> String { runtime == "claude" ? "Claude Code" : runtime == "codex" ? "Codex" : runtime.capitalized }
}

enum ProviderModelChoices {
    static func runtimes(provider: String, model: String, wireAPI: String? = nil, roster: HostRoster?) -> [String] {
        guard let runtimes = roster?.runtimes else {
            guard !provider.isEmpty, !model.isEmpty else { return [] }
            switch wireAPI ?? "responses" {
            case "responses": return ["codex"]
            case "anthropic": return ["claude"]
            default: return []
            }
        }
        return runtimes.filter { _, runtime in
            runtime.models?.contains { $0.provider == provider && $0.id == model } == true
        }.keys.sorted()
    }

    static func sorted(_ models: [ModelEntry]) -> [ModelEntry] {
        models.sorted {
            ($0.provider_name ?? "", $0.provider ?? "", $0.priority ?? 100, $0.id ?? "") <
            ($1.provider_name ?? "", $1.provider ?? "", $1.priority ?? 100, $1.id ?? "")
        }
    }

    static func useArguments(runtime: String, provider: String, model: String) -> [String] {
        ["models", "use", runtime, model, "--provider", provider]
    }

    static func keyArguments(provider: String) -> [String] {
        ["providers", "key", provider, "--stdin"]
    }
}
