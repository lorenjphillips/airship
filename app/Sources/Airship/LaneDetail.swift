import SwiftUI

struct LaneDetail: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    let unit: Unit
    private var reader: LaneDetailReader { store.laneDetails }
    private var detail: JSONValue? { reader.detail }
    private var lines: [String] { reader.lines }
    private var failure: Envelope? { reader.failure }
    private var failedCommand: [String] { reader.failedCommand }
    @State private var retry = 0

    private var result: JSONValue? { detail?["result"].flatMap { $0.isNull ? nil : $0 } ?? unit.result }
    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text(unit.isCommand ? "Command lane" : "Lane result").textStyle(.title)
                    if let hold = LaneHold(unit), hold.needsRestart { holdCard(hold) }
                    if unit.isCommand { commandInfo }
                    if unit.isFinished { resultCard }
                    if let failure {
                        ErrorBlock(message: failure.error?.message ?? "Could not load lane details", hint: failure.error?.hint,
                                   command: "airship " + Shell.join(CLIArgs.full(failedCommand, host: term.host)), retry: { retry += 1 })
                    }
                    if unit.isCommand {
                        Text("Live log tail").textStyle(.caption).foregroundStyle(P.text2)
                        Text(lines.isEmpty ? "No retained output" : lines.joined(separator: "\n"))
                            .font(.appSystem(size: 12, design: .monospaced)).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }.padding(Space.x20).frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: unit.isCommand ? .infinity : 260)
            Divider()
            if unit.isCommand { ComposerNotice(term: term).padding(.horizontal, Space.x24).padding(.vertical, Space.x12) }
            else { ChatPane(term: term, chat: store.chat) }
        }
        .background(P.canvas)
        .task(id: "\(reader.identity(term, unit: unit))|\(unit.activity ?? "")|\(unit.isFinished)|\(unit.isCommand)|\(store.sessionSurfaceVisible)|\(store.canMutate(term.host))|\(store.frames[term.host]?.reachable != false)|\(store.frames[term.host]?.error == nil)|\(retry)") {
            await reader.open(term, unit: unit, store: store)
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
    private func holdCard(_ hold: LaneHold) -> some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            Text(hold.label).textStyle(.bodyMedium).foregroundStyle(P.warnFg)
            Text(hold.detail).textStyle(.small).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            HStack(spacing: Space.x8) {
                AButton("Restart", size: .sm) { store.perform(["restart", unit.commandTarget], host: term.host) }
                AButton("Close", kind: .quiet, size: .sm, help: "Close to History") { UnitActions.close(term.host, unit, store) }
            }.disabled(!store.canMutate(term.host))
        }.padding(Space.x12).frame(maxWidth: .infinity, alignment: .leading)
            .background(P.surface, in: RoundedRectangle(cornerRadius: Radius.r3)).stroked(P.borderStrong, radius: Radius.r3)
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
}
