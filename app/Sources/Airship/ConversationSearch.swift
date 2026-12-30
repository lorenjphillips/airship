import SwiftUI
import AppKit
import Observation

struct HistoryHit: Codable, Identifiable, Equatable {
    var title: String?
    var title_source: String?
    var host: String
    var unit: String
    var session_id: String
    var event_id: String
    var ts: Double?
    var snippet: String
    var ranges: [[Int]]?
    var id: String { host + "|" + unit + "|" + session_id + "|" + event_id }
}
struct HistorySearchPage: Decodable {
    var results: [HistoryHit]?
    var before: String?
    var complete: Bool?
    var warnings: [String]?
}

@MainActor @Observable final class HistorySearch {
    var query = ""
    var results: [HistoryHit] = []
    var before: String?
    var loading = false
    var indexing = false
    var searched = false
    var failure: Envelope?
    var warnings: [String] = []
    var command: [String] = []
    var canSearch: Bool { !loading && !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    private var generation = UUID()
    func reset() { generation = UUID(); results = []; before = nil; failure = nil; warnings = []; loading = false; indexing = false; searched = false }
    func run(store: AirshipStore, target: TermTarget? = nil, more: Bool = false) async {
        guard canSearch else { return }
        if !more { reset() }
        let active = generation
        command = ["search", "--limit", "30"]
        if more, let before { command += ["--before", before] }
        command += ["--", query] + (target.map { [$0.target] } ?? [])
        let args = command
        loading = true; failure = nil; searched = true
        let response = await store.cli.run(args, host: target?.host ?? "all")
        guard generation == active else { return }
        loading = false
        if let page = response.data(as: HistorySearchPage.self) {
            let seen = Set(results.map(\.id))
            results += (page.results ?? []).filter { !seen.contains($0.id) }
            if results.count > 300 { results = Array(results.suffix(300)) }
            before = page.before; indexing = page.complete == false
            for warning in page.warnings ?? [] where !warnings.contains(warning) && warnings.count < 20 { warnings.append(warning) }
        }
        if !response.succeeded { failure = response }
    }
}

struct FeedMatch: Equatable {
    enum Field { case message, title, input, diff, output }
    let event: String
    let field: Field
    let range: NSRange
    let ordinal: Int

    func inField(_ field: Field) -> Self? { self.field == field ? self : nil }
}

extension TranscriptEvent {
    var toolTitle: String { tool?.title ?? tool?.name ?? "Tool call" }
    var displayedInput: TranscriptTool.Input? {
        guard let input = tool?.input, input.preview || input.text != "{}" else { return nil }
        return input
    }
}

@MainActor @Observable final class ConversationFind {
    var open = false
    var query = ""
    var fieldFocused = false
    var focus = 0
    var matches: [FeedMatch] = [] { didSet { matchedEvents = Set(matches.map(\.event)) } }
    private(set) var matchedEvents: Set<String> = []
    var selected = 0
    var revision = 0
    var earlier = false
    @ObservationIgnored weak var activeText: MessageTextView?
    private var indexedQuery = ""
    let history = HistorySearch()
    var current: FeedMatch? { matches.indices.contains(selected) ? matches[selected] : nil }
    func update(_ items: @autoclosure () -> [ChatItem], scroll: Bool = false) {
        guard open else { return }
        let prior = query == indexedQuery ? current : nil
        matches = query.isEmpty ? [] : items().flatMap { FindText.matches($0.event, query) }
        if let prior, let index = matches.firstIndex(of: prior) { selected = index }
        else { selected = min(selected, max(0, matches.count - 1)) }
        indexedQuery = query
        if scroll { revision += 1 }
    }
    func step(_ delta: Int) { guard !matches.isEmpty else { return }; selected = (selected + delta + matches.count) % matches.count; revision += 1 }
    func show(_ items: [ChatItem]) {
        focus += 1
        guard !open else { return }
        open = true
        update(items)
    }
    func close() { open = false; earlier = false; fieldFocused = false; history.reset() }
}

enum FindText {
    private static let matchLimit = 1000
    static func matches(_ event: TranscriptEvent, _ query: String) -> [FeedMatch] {
        var result: [FeedMatch] = []
        func append(_ field: FeedMatch.Field, _ value: String?) {
            guard let value, !value.isEmpty, result.count < matchLimit else { return }
            let hits = ranges(value, query, limit: matchLimit - result.count)
            for (ordinal, range) in hits.enumerated() {
                result.append(FeedMatch(event: event.id, field: field, range: range, ordinal: ordinal))
            }
        }
        if event.kind == "tool" {
            append(.title, event.toolTitle)
            append(.input, event.displayedInput?.text)
            append(.diff, event.tool?.result?.diff)
            append(.output, event.tool?.result?.text)
        } else {
            append(.message, event.text)
        }
        return result
    }
    static func ranges(_ text: String, _ query: String, limit: Int = matchLimit) -> [NSRange] {
        guard !query.isEmpty else { return [] }
        let source = text as NSString
        var result: [NSRange] = [], start = 0
        while start < source.length, result.count < limit {
            let hit = source.range(of: query, options: [.caseInsensitive, .literal], range: NSRange(location: start, length: source.length - start))
            guard hit.location != NSNotFound, hit.length > 0 else { break }
            result.append(hit); start = NSMaxRange(hit)
        }
        return result
    }
    static func highlighted(_ text: String, query: String, current: NSRange? = nil) -> AttributedString {
        highlighted(AttributedString(text), query: query, active: current.flatMap { ranges(text, query).firstIndex(of: $0) })
    }
    static func highlighted(_ rich: AttributedString, query: String, active: Int? = nil) -> AttributedString {
        mark(rich, matches: ranges(String(rich.characters), query), active: active)
    }
    static func snippet(_ hit: HistoryHit, query: String) -> AttributedString {
        guard let ranges = hit.ranges else { return highlighted(hit.snippet, query: query) }
        let scalars = Array(hit.snippet.unicodeScalars)
        let matches = ranges.compactMap { pair -> NSRange? in
            guard pair.count == 2, pair[0] >= 0, pair[1] >= pair[0], pair[1] <= scalars.count else { return nil }
            let start = scalars.prefix(pair[0]).reduce(0) { $0 + ($1.value > 0xffff ? 2 : 1) }
            let length = scalars[pair[0]..<pair[1]].reduce(0) { $0 + ($1.value > 0xffff ? 2 : 1) }
            return NSRange(location: start, length: length)
        }
        return mark(AttributedString(hit.snippet), matches: matches)
    }
    private static func mark(_ rich: AttributedString, matches: [NSRange], active: Int? = nil) -> AttributedString {
        var result = rich
        let plain = String(rich.characters)
        for (ordinal, match) in matches.enumerated() {
            guard let range = Range(match, in: plain),
                  let start = AttributedString.Index(range.lowerBound, within: result),
                  let end = AttributedString.Index(range.upperBound, within: result) else { continue }
            result[start..<end].foregroundColor = P.accentText
            result[start..<end].backgroundColor = P.accentSoft
            result[start..<end].swiftUI.underlineStyle = .single
            result[start..<end].appKit.underlineStyle = ordinal == active ? .double : .single
        }
        return result
    }

}

struct ConversationFindBar: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    @Bindable var find: ConversationFind
    @FocusState private var focused: Bool
    var body: some View {
        VStack(spacing: Space.x4) {
            HStack(spacing: Space.x6) {
                HStack(spacing: Space.x6) {
                    GlyphView(glyph: .search, size: .sm, color: P.text3)
                    TextField("Find in conversation", text: $find.query).textFieldStyle(.plain).textStyle(.body)
                        .foregroundStyle(P.text).focused($focused).onSubmit { find.step(1) }
                        .accessibilityLabel("Find in conversation")
                    Text(find.matches.isEmpty ? "0 matches" : "\(find.selected + 1) of \(find.matches.count)")
                        .textStyle(.caption).foregroundStyle(P.text3).fixedSize()
                }.padding(.horizontal, Space.x8).frame(height: Space.scaled(28))
                    .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2))
                    .stroked(focused ? P.accent : P.border, radius: Radius.r2).focusRing(focused)
                AIconButton("chevron.up", help: Shortcuts.help("Previous match", .findPrevious)) { find.step(-1) }.disabled(find.matches.isEmpty)
                AIconButton("chevron.down", help: Shortcuts.help("Next match", .findNext)) { find.step(1) }.disabled(find.matches.isEmpty)
                AIconButton(.close, help: Shortcuts.help("Close find", .findClose)) { ShellActions.perform(.findClose, store) }
            }
            HStack {
                AButton("Search earlier history", kind: .quiet, size: .sm) {
                    find.earlier = true; find.history.query = find.query
                    Task { await find.history.run(store: store, target: term) }
                }.disabled(find.query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                Spacer()
            }
            if find.earlier {
                SearchResults(search: find.history, query: find.query, host: term.host, compact: true, more: {
                    Task { await find.history.run(store: store, target: term, more: true) }
                }) { hit in store.openHistoryHit(hit) }
                .frame(height: Space.scaled(180))
            }
        }.padding(.horizontal, Space.x16).padding(.vertical, Space.x8).background(P.surface)
            .overlay(alignment: .bottom) { Rectangle().fill(P.border).frame(height: 1) }
            .onAppear { focused = true }
            .onChange(of: find.focus) { _, _ in focused = true }
            .onChange(of: focused) { _, value in find.fieldFocused = value }
            .onChange(of: find.query) { _, _ in find.selected = 0; find.update(store.chat.history.items, scroll: true); find.earlier = false; find.history.reset() }
    }
}

struct SearchResults: View {
    @Bindable var search: HistorySearch
    let query: String
    let host: String
    var compact = false
    var more: () -> Void
    var select: (HistoryHit) -> Void
    private var groups: [String] {
        var seen = Set<String>()
        return search.results.map { $0.host + ":" + $0.unit }.filter { seen.insert($0).inserted }
    }
    var body: some View {
        if !search.loading && !search.indexing && search.failure == nil && search.results.isEmpty {
            EmptyState(inset: Space.x8, spacing: Space.x12) {
                Text(search.searched ? "No matches in searched history" : "Search messages, commands and decisions, including closed conversations.")
                    .textStyle(.small).foregroundStyle(P.text3)
                ForEach(search.warnings, id: \.self) { Text($0).textStyle(.caption).foregroundStyle(P.text2) }
                if search.before != nil { AButton("More results", kind: .quiet, size: .sm, action: more) }
            }
        } else {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: Space.x4) {
                    if search.loading { Text("Searching history…").textStyle(.caption).foregroundStyle(P.text3).padding(.vertical, Space.x8) }
                    if let failure = search.failure {
                        ErrorBlock(message: failure.error?.message ?? "Search failed", hint: failure.error?.hint ?? "Check the host connection and retry.", command: "airship " + Shell.join(CLIArgs.full(search.command, host: host)), retry: more)
                    }
                    if search.indexing && !search.loading { Text("Indexing earlier history. Continue to search the next part.").textStyle(.caption).foregroundStyle(P.text2) }
                    ForEach(groups, id: \.self) { group in
                        if !compact { Text(group).textStyle(.captionMedium).foregroundStyle(P.text2).padding(.top, Space.x8) }
                        ForEach(search.results.filter { $0.host + ":" + $0.unit == group }) { hit in
                            Button { select(hit) } label: {
                                VStack(alignment: .leading, spacing: Space.scaled(3)) {
                                    Text(hit.title ?? hit.unit).textStyle(.captionMedium).lineLimit(1).help((hit.title ?? hit.unit) + " · " + hit.unit)
                                    Text(FindText.snippet(hit, query: query)).textStyle(.body).foregroundStyle(P.text).lineLimit(3).multilineTextAlignment(.leading)
                                    HStack(spacing: Space.x6) {
                                        Text(String(hit.session_id.prefix(8))).textStyle(.caption)
                                        if let ts = hit.ts { Text(Date(timeIntervalSince1970: ts), style: .date).textStyle(.caption) }
                                    }.foregroundStyle(P.text3)
                                }.frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, Space.x8).padding(.vertical, Space.x6)
                            }.buttonStyle(HistoryHitStyle()).help("Open conversation at this match")
                        }
                    }
                    ForEach(search.warnings, id: \.self) { Text($0).textStyle(.caption).foregroundStyle(P.text2) }
                    if search.before != nil { AButton(search.indexing ? "Continue search" : "More results", kind: .quiet, size: .sm, action: more).disabled(search.loading) }
                }.padding(Space.x2)
            }.defaultScrollAnchor(.top)
        }
    }
}

private struct HistoryHitStyle: ButtonStyle {
    @State private var hover = false
    @State private var focus = AFocus.shared
    @Environment(\.isFocused) private var focused
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(configuration.isPressed ? P.active : hover ? P.hover : P.inset, in: RoundedRectangle(cornerRadius: Radius.r2))
            .stroked(P.border, radius: Radius.r2)
            .contentShape(RoundedRectangle(cornerRadius: Radius.r2))
            .onHover { hover = $0 }
            .focusEffectDisabled().focusRing(focused && focus.viaKeyboard)
    }
}

struct HistorySearchSheet: View {
    @Environment(AirshipStore.self) private var store
    @Bindable var search: HistorySearch
    var body: some View {
        ASheet("Search conversations", width: .wide, onCancel: { store.sheet = nil }) {
            AField(text: $search.query, placeholder: "Search all conversation history", leading: .search, clearable: true, autofocus: true, onSubmit: run)
            SearchResults(search: search, query: search.query, host: "all", more: { Task { await search.run(store: store, more: true) } }) { hit in
                store.sheet = nil; store.openHistoryHit(hit)
            }.frame(height: Space.scaled(300))
        } footer: {
            Spacer()
            AButton("Search", kind: .primary, action: run).disabled(!search.canSearch)
        }.onChange(of: search.query) { _, _ in search.reset() }
    }
    private func run() { Task { await search.run(store: store) } }
}

extension AirshipStore {
    func openHistoryHit(_ hit: HistoryHit) {
        chat.close(); historyHit = hit
        if sheet == nil && !historySearch.query.isEmpty && !chat.find.earlier { chat.find.query = historySearch.query }
        openTerminal(hit.host, hit.unit)
        let shell = ShellState.shared
        if units.contains(where: { $0.0 == hit.host && $0.1.displayName == hit.unit && $0.1.session_id == hit.session_id }) {
            shell.selection = .unit(host: hit.host, name: hit.unit)
        } else {
            shell.page = .history; shell.selection = .page(.history)
        }
        chat.find.show(chat.history.items)
    }
}
