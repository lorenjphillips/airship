import SwiftUI

/// Programmatic work stays in the native detail region; Terminal is always an explicit action.
struct LaneDetail: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    let unit: Unit
    @State private var detail: JSONValue?
    @State private var lines: [String] = []
    @State private var failure: Envelope?
    @State private var failedCommand: [String] = []
    @State private var retry = 0

    private var result: JSONValue? { detail?["result"].flatMap { $0.isNull ? nil : $0 } ?? unit.result }
    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        Text(unit.isCommand ? "Command lane" : "Lane result").textStyle(.title)
                        Spacer()
                        AButton("Open Terminal", kind: .link, size: .sm) { store.terminalModes[term.id] = true }
                    }
                    if unit.isCommand { commandInfo }
                    if unit.isFinished { resultCard }
                    if let failure {
                        ErrorBlock(message: failure.error?.message ?? "Could not load lane details", hint: failure.error?.hint,
                                   command: "airship " + Shell.join(CLIArgs.full(failedCommand, host: term.host)), retry: { retry += 1 })
                    }
                    if unit.isCommand {
                        Text("Live log tail").textStyle(.caption).foregroundStyle(P.text2)
                        // ASSUMED(Command logs use the CLI's bounded pane tail, with no durable-log promise.)
                        Text(lines.isEmpty ? "No retained output" : lines.joined(separator: "\n"))
                            .font(.appSystem(size: 12, design: .monospaced)).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }.padding(Space.x20).frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: unit.isCommand ? .infinity : 260)
            if !unit.isCommand { Divider(); ChatPane(term: term, chat: store.chat) }
        }
        .background(P.canvas)
        // ASSUMED(Refresh running command details every two seconds only while visible; finished details read once.)
        .task(id: "\(term.id)|\(unit.activity ?? "")|\(unit.isFinished)|\(store.chatVisible)|\(retry)") {
            guard store.chatVisible else { return }
            detail = nil; lines = []; failure = nil
            repeat {
                await load()
                if unit.isFinished || store.mock || !unit.isCommand { break }
                do { try await Task.sleep(for: .seconds(2)) } catch { return }
            } while !Task.isCancelled && store.chatVisible && store.terminal?.id == term.id
        }
    }
    private var commandInfo: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(detail?["spec"]?["argv"]?.array?.compactMap(\.string).map { Shell.q($0) }.joined(separator: " ") ?? "Loading command…")
                .textStyle(.mono).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            Text("Folder: \(unit.dir ?? "Unknown")\nHost: \(store.label(term.host))").textStyle(.small).foregroundStyle(P.text2).textSelection(.enabled)
            TimelineView(.periodic(from: .now, by: 1)) { context in
                let finished = detail?["finished"]?.number.map { Date(timeIntervalSince1970: $0) }
                Text("Elapsed: \(unit.started == nil || unit.isFinished && finished == nil ? "Unknown" : Fmt.elapsed(since: unit.started, now: finished ?? context.date)) · Exit: \(detail?["exit"]?.isNull == false ? detail?["exit"]?.display ?? "Unknown" : unit.isFinished ? "Unknown" : "Running")")
                    .textStyle(.small).foregroundStyle(P.text2)
            }
        }
    }
    private var resultCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Status: \(result?["status"]?.string ?? unit.activity ?? "Unknown")").textStyle(.body)
            Text(result?["summary"]?.string ?? "No result summary recorded").textStyle(.body).textSelection(.enabled)
            if let commits = LaneResult.commitText(result) {
                Text("Commits: " + commits).textStyle(.small).textSelection(.enabled)
            }
            ForEach(LaneResult.noteLines(result, exec: detail?["exec"]), id: \.self) { line in
                Text(line).textStyle(.small).textSelection(.enabled)
            }
            ForEach(LaneResult.links(result), id: \.self) { link in
                Link(link.label, destination: link.url).textStyle(.small).foregroundStyle(P.accentText)
            }
            // ASSUMED(When a framework omits structured notes, show its recorded final text verbatim.)
            if let steps = detail?["exec"]?.object {
                ForEach(steps.keys.sorted(), id: \.self) { key in
                    if let text = steps[key]?["last_message"]?.string, !text.isEmpty {
                        DisclosureGroup("Final response · " + key) { Text(text).textStyle(.small).textSelection(.enabled) }
                    }
                }
            }
        }.padding(Space.x12).frame(maxWidth: .infinity, alignment: .leading)
            .background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r3)).stroked(P.borderStrong, radius: Radius.r3)
    }
    private func load() async {
        let args = ["show", term.target]
        let response = await store.cli.run(args, host: term.host)
        guard !Task.isCancelled, store.terminal?.id == term.id else { return }
        if response.succeeded { detail = response.data; failure = nil }
        else { failure = response; failedCommand = args }
        if unit.isCommand {
            let args = ["peek", term.target, "--lines", "200"]
            let response = await store.cli.run(args, host: term.host)
            guard !Task.isCancelled, store.terminal?.id == term.id else { return }
            if response.succeeded { lines = response.data?["lines"]?.array?.compactMap(\.string) ?? [] }
            else { failure = response; failedCommand = args }
        }
    }
}
