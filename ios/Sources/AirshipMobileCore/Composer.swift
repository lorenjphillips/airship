import Foundation

public struct ComposerCommand: Codable, Equatable, Sendable, Identifiable {
    public let name, description, argument_hint, group, behavior, invocation: String
    public var id: String { name }
    public var insertable: Bool { behavior == "send" }
    public var label: String {
        ["/" + name, argument_hint, group == "skill" ? "Skill" : "", insertable ? "" : "Mac only"]
            .filter { !$0.isEmpty }.joined(separator: " · ")
    }

    var valid: Bool {
        !name.isEmpty && name.utf8.count <= 128 && name.utf8.allSatisfy {
            (65...90).contains($0) || (97...122).contains($0) || (48...57).contains($0) || [45, 58, 95].contains($0)
        } && ["/" + name, "$" + name].contains(invocation)
            && description.utf8.count <= 4096 && argument_hint.utf8.count <= 1024
    }
}

struct CommandPage: Codable, Sendable {
    let host, unit, cwd, runtime: String
    let commands: [ComposerCommand]
}

public struct CommandScope: Hashable, Sendable {
    let source: ConversationReference
    let generation, owner: UUID
    let runtime: String
    let directory: String?
}

struct CommandIndex {
    let scope: CommandScope
    let expires: ContinuousClock.Instant
    let rows: [ComposerCommand]

    init(_ scope: CommandScope, page: CommandPage, now: ContinuousClock.Instant = .now) {
        self.scope = scope
        expires = now + .seconds(30)
        var seen = Set<String>()
        rows = page.commands.prefix(512).filter { $0.valid && seen.insert($0.name).inserted }
    }

    func matches(_ prefix: String) -> [ComposerCommand] {
        let query = prefix.lowercased()
        var result: [ComposerCommand] = []
        for row in rows {
            let name = row.name.lowercased()
            if name == query { result.insert(row, at: 0) }
            else if result.count < 8 && name.hasPrefix(query) { result.append(row) }
        }
        return Array(result.prefix(8))
    }
}

public struct DraftSelection: Sendable {
    let source: ConversationReference
    let owner, generation: UUID
    let text: String
    let range: NSRange

    var prefix: String? {
        guard text.first == "/", range.length == 0 else { return nil }
        let token = text.prefix { !$0.isWhitespace }
        guard range.location == token.utf16.count else { return nil }
        return String(token.dropFirst())
    }
}

public enum DraftInsertion: Sendable {
    case paste(String), path(String), command(ComposerCommand)
}

public struct InterruptReview: Equatable, Sendable {
    let id = UUID()
    public let source: ConversationReference
    let owner: UUID
    let turnID, session: String?
}

extension MobileStore {
    public func selection(_ source: ConversationReference, owner: UUID, range: NSRange?) -> DraftSelection {
        let text = draft(for: .send(source))
        return DraftSelection(source: source, owner: owner, generation: generation, text: text,
                              range: range ?? NSRange(location: text.utf16.count, length: 0))
    }

    public func insert(_ insertion: DraftInsertion, at selection: DraftSelection) throws -> String.Index {
        let source = selection.source, key = WriteKey.send(source), text = selection.text
        let changed = MobileError(.invalidInput, "The draft or selection changed. Try again.")
        guard generation == selection.generation, isSelected(source, owner: selection.owner),
              composerMode(for: source) == .editable, writeStates[key] != .sending,
              draft(for: key).utf8.elementsEqual(text.utf8),
              selection.range.location >= 0, selection.range.location <= text.utf16.count,
              selection.range.length >= 0, selection.range.length <= text.utf16.count - selection.range.location,
              let start = String.Index(utf16Offset: selection.range.location, in: text).samePosition(in: text),
              let end = String.Index(utf16Offset: selection.range.upperBound, in: text).samePosition(in: text) else { throw changed }
        var range = start..<end
        let replacement: String
        switch insertion {
        case .paste(let value):
            guard !value.isEmpty else { throw MobileError(.invalidInput, "Paste plain text.") }
            replacement = value
        case .path(let path):
            guard path.utf8.count <= 16384, path.hasPrefix("/"), !path.hasPrefix("//"), path.rangeOfCharacter(from: .controlCharacters) == nil else {
                throw MobileError(.invalidInput, "Enter an absolute path on \(source.target.host).")
            }
            replacement = source.target.host + ":" + path
        case .command(let row):
            guard row.insertable, suggestions(selection).contains(row) else { throw changed }
            range = text.startIndex..<range.upperBound
            replacement = row.invocation + (range.upperBound == text.endIndex ? " " : "")
        }
        guard replacement.utf8.count <= 16384 else { throw MobileError(.invalidInput, "Text exceeds 16 KiB.") }
        let next = text.replacingCharacters(in: range, with: replacement)
        guard Self.validDraft(next) else { throw MobileError(.invalidInput, "Use at most 16 KiB of text without null characters.") }
        let offset = range.lowerBound.utf16Offset(in: text) + replacement.utf16.count
        setDraft(next, for: key)
        let position = String.Index(utf16Offset: offset, in: next)
        return position.samePosition(in: next) ?? next.indices.first { $0 >= position } ?? next.endIndex
    }

    public static func validDraft(_ text: String) -> Bool {
        text.utf8.count <= 16384 && !text.utf8.contains(0)
    }

    public func commandScope(_ selection: DraftSelection) -> CommandScope? {
        let source = selection.source
        guard selection.prefix != nil, source.hasManagedID,
              let unit = unit(source.target), let runtime = unit.runtime, !runtime.isEmpty else { return nil }
        let scope = CommandScope(source: source, generation: selection.generation, owner: selection.owner, runtime: runtime, directory: unit.dir)
        return current(scope) ? scope : nil
    }

    private func current(_ scope: CommandScope) -> Bool {
        let source = scope.source
        return scope.generation == generation && isSelected(source, owner: scope.owner)
            && availability(of: .unitCommands, on: source.target.host) == .available
            && unit(source.target)?.runtime == scope.runtime && unit(source.target)?.dir == scope.directory
            && composerMode(for: source) == .editable
    }

    public func commandState(_ scope: CommandScope) -> Availability {
        guard current(scope) else { return .unsupported }
        if reads.loading.contains(.commands(scope)) { return .loading }
        guard let index = commandIndex, index.scope == scope, index.expires > .now else { return .stale }
        return .available
    }

    public func requiresTerminal(_ text: String, for source: ConversationReference) -> Bool {
        guard text.first == "/", let index = commandIndex, index.scope.source == source,
              current(index.scope) else { return false }
        let name = text.dropFirst().prefix { !$0.isWhitespace }
        return index.rows.contains { !$0.insertable && $0.name == name }
    }

    public func suggestions(_ selection: DraftSelection) -> [ComposerCommand] {
        guard let scope = commandScope(selection), commandState(scope) == .available,
              let prefix = selection.prefix else { return [] }
        return commandIndex?.matches(prefix) ?? []
    }

    public func loadCommands(_ scope: CommandScope) async {
        guard current(scope), let client, !Task.isCancelled, commandState(scope) != .available else { return }
        let target = scope.source.target
        let ticket = reads.start(host: target.host, kind: .commands, request: .commands(scope)) { [weak self] in
            guard let result = try? await client.request(.commands(target)), result.partial == nil,
                  !Task.isCancelled, let self, self.current(scope) else { return }
            let page = result.value
            guard target.matchesResponse(unit: page.unit, host: page.host, allowName: true),
                  page.runtime == scope.runtime, scope.directory == nil || page.cwd == scope.directory else { return }
            self.commandIndex = CommandIndex(scope, page: page)
        }
        if let ticket { await reads.wait(for: ticket) }
    }

    func invalidateComposer(reset: Bool = false) {
        if let review = contextReview, reset || !canConfirm(review) { contextReview = nil }
        if reset { dismissDialog(); settings = nil; interruptReview = nil }
        if let index = commandIndex, reset || !current(index.scope) { commandIndex = nil }
        for case .commands(let scope) in reads.loading where reset || !current(scope) {
            reads.cancel(host: scope.source.target.host, kind: .commands, request: .commands(scope))
        }
        if let review = interruptReview, !current(review) { invalidateInterrupt(review) }
    }

    public func cancelInterrupt(_ review: InterruptReview) {
        if interruptReview == review { interruptReview = nil }
    }

    private func invalidateInterrupt(_ review: InterruptReview) {
        cancelInterrupt(review)
        reportChange(.interrupt(review.source.target), "The turn or session changed. Review again.")
    }

    public func canInterrupt(_ source: ConversationReference, owner: UUID) -> Bool {
        let target = source.target
        guard source.supportsGuard, isSelected(source, owner: owner), composerMode(for: source) == .editable,
              availability(of: .interrupt, on: target.host) == .available, maySubmit(.interrupt(target)),
              !mutationRefreshPending, let unit = unit(target), unit.process_kind == "session",
              unit.runtime?.isEmpty == false, unit.interrupt_supported != false, unit.blocked == nil,
              unit.permissions?.read_only != true, host(target.host)?.permissions?.read_only != true else { return false }
        return unit.activity == "working"
    }

    public func reviewInterrupt(_ source: ConversationReference, owner: UUID) -> InterruptReview? {
        guard canInterrupt(source, owner: owner), let unit = unit(source.target) else { return nil }
        let review = InterruptReview(source: source, owner: owner, turnID: unit.turn_id, session: unit.session_id)
        interruptReview = review
        return review
    }

    private func current(_ review: InterruptReview) -> Bool {
        let unit = unit(review.source.target)
        return canInterrupt(review.source, owner: review.owner) && review.turnID == unit?.turn_id && review.session == unit?.session_id
    }

    @discardableResult
    public func interrupt(_ review: InterruptReview) async -> Bool {
        guard !Task.isCancelled, interruptReview == review else { return false }
        guard current(review) else { invalidateInterrupt(review); return false }
        interruptReview = nil
        let ticket = generation, target = review.source.target
        let success = await write(.interrupt(target), text: nil) { client in
            let result = try await client.request(.interrupt(review)).value
            guard target.matchesResponse(unit: result.unit, host: result.host, allowName: true) else { throw MobileError.uncertain }
            switch result.result {
            case "interrupted": return "Turn interrupted"
            case "not_working": return "Turn already finished"
            default: throw MobileError.uncertain
            }
        }
        guard generation == ticket else { return false }
        mutationRefreshPending = true
        await refresh()
        return success
    }
}
