import AirshipMobileCore
import SwiftUI
import UIKit

struct ChatTimeline: View {
    let detail: SessionDetailState
    let timeline: ConversationTimeline
    let toggle: (String) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            if timeline.canLoadEarlier {
                Button("Earlier messages", systemImage: "arrow.up") {
                    Task { await detail.earlier() }
                }
                .frame(maxWidth: .infinity, minHeight: 44)
                .disabled(!detail.available || detail.loading)
            }
            LazyVStack(alignment: .leading, spacing: 18) {
                ForEach(detail.rows) { row in
                    switch row {
                    case .run(let run, let open):
                        ToolRunRow(summary: run.summary, open: open) { toggle(run.id) }.id(row.id)
                    case .event(let event):
                        TurnRow(event: event, detail: detail, expanded: timeline.expanded.contains(event.id),
                                matched: detail.revealed == event.id,
                                whole: timeline.whole.contains(event.id),
                                failed: timeline.failedFull.contains(event.id)) { toggle(event.id) }.id(row.id)
                    }
                }
            }
            .scrollTargetLayout()
            if let working = detail.working { BusyLabel(text: working).font(.subheadline) }
            if let issue = detail.issue { IssueView(issue: issue) }
            if let unavailable = timeline.unavailableText {
                Text(unavailable).foregroundStyle(MobilePalette.warning)
            }
            if detail.issue != nil || timeline.reason != nil {
                Button("Retry chat") { Task { await detail.refresh() } }
                    .disabled(!detail.available || detail.loading)
                Button("Recent output") { detail.switchMode() }
            } else if timeline.events.isEmpty {
                if detail.loading { BusyLabel(text: "Loading chat…") }
                else { Text("No messages yet").foregroundStyle(MobilePalette.secondary) }
            }
        }
    }
}

private struct ToolRunRow: View {
    let summary: ToolRun.Summary
    let open: Bool
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            VStack(alignment: .leading, spacing: 4) {
                Label(summary.text, systemImage: open ? "chevron.down" : "chevron.forward").font(.subheadline.bold())
                if !summary.outcomes.isEmpty {
                    Text(summary.outcomes.joined(separator: " · ")).font(.caption)
                        .foregroundStyle(summary.failed > 0 ? MobilePalette.bad : MobilePalette.secondary)
                }
                if let running = summary.running {
                    BusyLabel(text: running).font(.caption.monospaced()).foregroundStyle(MobilePalette.secondary)
                        .lineLimit(1).truncationMode(.middle)
                }
            }
            .multilineTextAlignment(.leading)
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .accessibilityLabel(summary.label)
        .accessibilityValue(open ? "Expanded" : "Collapsed")
    }
}

struct TurnRow: View {
    let event: TranscriptEvent
    let detail: SessionDetailState?
    let expanded: Bool
    var matched = false
    var whole = false
    let failed: Bool
    var toggle: () -> Void = {}
    @State private var showsAll = false

    var body: some View {
        let turn = detail?.turn(for: event, whole: whole) ?? ChatTurn(event, whole: showsAll)
        let open = expanded || matched
        let folded = !open && (turn.collapsible || turn.preview != nil)
        VStack(alignment: .leading, spacing: 8) {
            if let heading = turn.heading, turn.collapsible, detail != nil {
                Button(action: toggle) {
                    Label(heading, systemImage: open ? "chevron.down" : "chevron.forward")
                        .font(.subheadline.bold())
                        .frame(minHeight: 44)
                }
                .accessibilityValue(open ? "Expanded" : "Collapsed")
            } else if let heading = turn.heading {
                Text(heading).font(.headline).accessibilityAddTraits(.isHeader)
            }
            if folded, let preview = turn.preview {
                Text(preview).lineLimit(ProgressNote.previewLines)
            }
            if !folded {
                ForEach(turn.blocks) { block in
                    BlockView(content: block.content)
                }
                if case .tool(let tool) = turn.kind {
                    if let input = tool.input { CodeView(title: "Input", code: input, showAll: showAll) }
                    if let output = tool.output { CodeView(title: "Output", code: output, showAll: showAll) }
                    if let diff = tool.diff { CodeView(title: "Diff", code: diff, showAll: showAll) }
                    if let exit = tool.exit { Text("Exit \(exit)").font(.caption) }
                }
                if turn.isTruncated && detail == nil { Text("Partial message").font(.caption) }
            }
            if turn.isTruncated, !folded || turn.preview != nil, let detail {
                Button(failed ? "Retry full message" : "Show full message") {
                    Task { await detail.full(turn.id) }
                }
                .frame(minHeight: 44)
                .disabled(!detail.available || detail.loading)
            }
            if turn.preview != nil, detail != nil, !matched {
                Button(expanded ? "Show less" : "Show more", action: toggle).frame(minHeight: 44)
            }
        }
        .foregroundStyle(turn.kind == .thinking ? AnyShapeStyle(MobilePalette.secondary) : AnyShapeStyle(.foreground))
        .textSelection(.enabled)
        .padding(turn.kind == .human ? 14 : 0)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(turn.kind == .human ? MobilePalette.inset : Color.clear, in: RoundedRectangle(cornerRadius: 16))
    }

    private func showAll() {
        if let detail { detail.showAll(event.id) } else { showsAll = true }
    }
}

private struct BlockView: View {
    let content: ChatBlock.Content

    @ViewBuilder var body: some View {
        switch content {
        case .literal(let text): Text(verbatim: text)
        case .paragraph(let text): Text(text)
        case .heading(let level, let text):
            Text(text).font(level <= 2 ? .title3.bold() : .headline).accessibilityAddTraits(.isHeader)
        case .listItem(let depth, let marker, let text):
            HStack(alignment: .firstTextBaseline) { Text(marker); Text(text) }
                .padding(.leading, CGFloat(min(depth, 6)) * 12)
        case .quote(let depth, let text):
            Text(text).padding(.leading, 10)
                .overlay(alignment: .leading) { Rectangle().fill(MobilePalette.secondary).frame(width: 3) }
                .padding(.leading, CGFloat(min(depth, 6)) * 8)
        case .table(let header, let alignment, let rows):
            ScrollView(.horizontal) {
                Grid(horizontalSpacing: 16, verticalSpacing: 8) {
                    GridRow {
                        ForEach(header.indices, id: \.self) { column in
                            Text(header[column]).bold()
                                .gridColumnAlignment(columnAlignment(alignment[column]))
                        }
                    }
                    ForEach(rows.indices, id: \.self) { row in
                        GridRow {
                            ForEach(rows[row].indices, id: \.self) { column in
                                Text(rows[row][column])
                            }
                        }
                    }
                }
                .padding(12)
            }
            .background(MobilePalette.inset, in: RoundedRectangle(cornerRadius: 10))
        case .code(let code): CodeView(code: code)
        }
    }

    private func columnAlignment(_ alignment: ChatBlock.Alignment) -> HorizontalAlignment {
        switch alignment {
        case .leading: .leading
        case .center: .center
        case .trailing: .trailing
        }
    }
}

private struct CodeView: View {
    var title: String?
    let code: ChatCode
    var showAll: () -> Void = {}

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(title ?? code.language ?? "Code").font(.caption.bold())
                Spacer()
                CopyChatText(label: title.map { "Copy \($0.lowercased())" } ?? "Copy code", text: code.copyText)
            }
            ScrollView(.horizontal) {
                if let lines = code.diffLines {
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                            Text(verbatim: line.text).foregroundStyle(color(line.tone))
                        }
                    }
                } else {
                    Text(verbatim: code.displayText)
                }
            }
            .font(.system(.callout, design: .monospaced))
            if code.isShortened {
                Button("Show all", action: showAll)
                    .frame(minHeight: 44)
                    .accessibilityLabel(title.map { "Show all \($0.lowercased())" } ?? "Show all")
            }
        }
        .padding(12)
        .background(MobilePalette.inset, in: RoundedRectangle(cornerRadius: 12))
    }

    private func color(_ tone: ChatCode.DiffLine.Tone) -> Color {
        switch tone {
        case .addition: MobilePalette.good
        case .deletion: MobilePalette.bad
        case .header: MobilePalette.secondary
        case .hunk: MobilePalette.accent
        case .context: MobilePalette.text
        }
    }
}

struct CopyChatText: View {
    let label: String
    let text: String

    var body: some View {
        Button(label, systemImage: "doc.on.doc") { UIPasteboard.general.string = text }
            .frame(minHeight: 44)
    }
}
