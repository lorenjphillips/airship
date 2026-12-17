import Foundation
import Observation

@MainActor @Observable final class ComposerCommands {
    var rows: [ComposerCommand] = []
    var loading = false
    private(set) var ready = false
    var failure: Envelope?
    var selected = 0
    var dismissed: String?
    private var identity = ""
    private var token = UUID()
    private var loadedAt = Date.distantPast
    private struct TerminalHandoff {
        let inputID: String
        let binding: ConversationBinding
        weak var store: AirshipStore?
    }
    private var terminalHandoff: TerminalHandoff?

    func cancelHandoff() { terminalHandoff = nil }

    func awaitPlacement(_ input: ConversationInput, store: AirshipStore) {
        terminalHandoff = TerminalHandoff(inputID: input.id, binding: input.binding, store: store)
    }

    func checkTerminalHandoff(_ target: TermTarget, inputs: [ConversationInput], draftBinding: ConversationBinding, draftKey: String?) {
        guard let pending = terminalHandoff else { return }
        guard let input = inputs.first(where: { $0.id == pending.inputID }),
              input.binding == pending.binding, draftBinding == pending.binding, input.draftKey == draftKey,
              let store = pending.store, store.terminal?.id == target.id,
              store.unitForDisplay(target)?.conversationBinding == pending.binding, store.historyHit == nil else {
            terminalHandoff = nil
            return
        }
        guard input.phase != .queued, !input.fenced else { return }
        terminalHandoff = nil
        if input.phase == .drafted { store.terminalModes[target.id] = true }
    }

    static func identity(_ target: TermTarget, store: AirshipStore) -> String {
        let unit = store.unit(target.host, target.target)
        return "\(target.id)|\(unit?.runtime ?? "")|\(unit?.dir ?? "")"
    }
    func isReady(for key: String) -> Bool { ready && identity == key }
    func invalidate(_ key: String) {
        guard identity != key else { return }
        identity = key; token = UUID(); rows = []; failure = nil; loading = false; ready = false
        loadedAt = .distantPast; dismissed = nil; selected = 0
    }
    func load(_ target: TermTarget, identity key: String, store: AirshipStore, refresh: Bool = false) async {
        if identity == key && ready && !refresh && failure == nil && Date().timeIntervalSince(loadedAt) < 30 { return }
        invalidate(key)
        identity = key; token = UUID(); let active = token
        loading = true; failure = nil; ready = false
        if store.mock {
            rows = Self.examples
            switch store.commandPreview {
            case "empty": rows = []
            case "loading": return
            case "failure": failure = .local("unreachable", "Could not load commands", hint: "Check this host’s connection, then try again.")
            default: break
            }
            loading = false; ready = failure == nil; loadedAt = Date(); return
        }
        let result = await store.cli.run(["unit-commands", target.target] + (refresh ? ["--refresh"] : []), host: target.host)
        guard active == token, !Task.isCancelled else { return }
        loading = false
        if result.succeeded, let page = result.data(as: ComposerCommandPage.self) {
            var seen = Set<String>()
            rows = (page.commands ?? []).filter { !$0.name.isEmpty && seen.insert($0.name).inserted }
            ready = true; loadedAt = Date()
        } else { failure = result; rows = [] }
    }
    static let examples: [ComposerCommand] = [
        .init(name: "compact", description: "Summarize the conversation", behavior: "terminal"),
        .init(name: "model", description: "Choose model and effort", behavior: "terminal"),
        .init(name: "resume", description: "Open Terminal and enter this session command manually.", behavior: "unsupported"),
        .init(name: "review-changes", description: "Review a patch for correctness and missing tests", argument_hint: "[path or revision]", source: "project", group: "skill"),
        .init(name: "release-notes", description: "Draft release notes from recent changes", argument_hint: "[revision range]", source: "user", group: "skill"),
        .init(name: "tools:check", description: "Run the project checks and explain failures", source: "plugin", group: "skill"),
    ] + (1...18).map { .init(name: "example-\($0)", description: "Synthetic workspace skill \($0)", source: "project", group: "skill") }
      + [.init(name: "prompts:explain", description: "Explain a section of the project", argument_hint: "FILE=<path>", source: "prompt", group: "custom")]
}
