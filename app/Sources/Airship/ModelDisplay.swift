import Foundation

/// Presentation only. Selection and transport always retain the exact provider/model pair.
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
        // A custom provider must never inherit the runtime vendor's identity.
        let vendor = provider.isEmpty ? (runtime == "claude" ? "anthropic" : runtime == "codex" ? "openai" : "") : provider.lowercased()
        brand = ["openai", "anthropic"].contains(vendor) ? vendor : nil
        let supplied = entry?.provider_name?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        providerName = !supplied.isEmpty ? supplied : vendor == "openai" ? "OpenAI" : vendor == "anthropic" ? "Anthropic" : provider.isEmpty ? "Model" : Self.readable(provider)
    }

    var help: String { identifier.isEmpty ? name : "\(providerName) · \(name)\nModel ID: \(identifier)" }

    static func readable(_ identifier: String) -> String {
        // Numeric version separators become dots; all other separators become spaces.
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
    static func label(_ runtime: String) -> String { runtime == "claude" ? "Claude Code" : runtime == "codex" ? "Codex" : runtime.capitalized }
}
