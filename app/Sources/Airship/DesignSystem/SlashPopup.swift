import SwiftUI

struct SlashPopup: View {
    @Bindable var commands: ComposerCommands
    let matches: [ComposerCommand]
    let recovery: String
    let maximumHeight: CGFloat
    var complete: (ComposerCommand) -> Void
    var retry: () -> Void
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if commands.loading {
                Text("Loading commands…").textStyle(.body).foregroundStyle(P.text2).padding(16)
            } else if let failure = commands.failure {
                VStack(alignment: .leading, spacing: 8) {
                    ErrorBlock(message: failure.error?.message ?? "Could not load commands", hint: failure.error?.hint ?? "Check the host connection and retry.", command: recovery)
                    AButton("Retry", kind: .quiet, size: .sm, action: retry)
                }.padding(12)
            } else if matches.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Text(commands.rows.isEmpty ? "No commands available" : "No matching commands").textStyle(.body).foregroundStyle(P.text)
                    Text(commands.rows.isEmpty ? "This unit has no commands or skills to show." : "Try a shorter command name.").textStyle(.small).foregroundStyle(P.text2)
                }.padding(16)
            } else {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 2) {
                            ForEach(Array(matches.enumerated()), id: \.element.id) { index, row in
                                if index == 0 || matches[index - 1].group != row.group {
                                    ASectionHeader(title: row.section).padding(.horizontal, 8)
                                }
                                ASlashRow(command: row, selected: index == commands.selected) { complete(row) }.id(row.id)
                            }
                        }.padding(6)
                    }
                    .frame(height: min(maximumHeight, CGFloat(matches.count * 48 + Set(matches.map(\.group)).count * 26 + 12)))
                    .onChange(of: commands.selected) { _, index in
                        if matches.indices.contains(index) { proxy.scrollTo(matches[index].id, anchor: nil) }
                    }
                }
            }
            HStack(spacing: 8) {
                if !commands.loading && commands.failure == nil && !matches.isEmpty {
                    Text((Shortcuts.key(.slashPrevious) ?? "") + (Shortcuts.key(.slashNext) ?? "") + " Navigate")
                    Text(Shortcuts.find(.slashComplete).keys.joined(separator: " ") + " Complete")
                }
                Spacer(); Text((Shortcuts.key(.slashClose) ?? "") + " Close")
            }.textStyle(.caption).foregroundStyle(P.text3).padding(.horizontal, 12).padding(.vertical, 8).hairline(.top)
        }
        .background(P.raised, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .stroked(P.borderStrong, radius: 10).elevation(.raised)
        .accessibilityElement(children: .contain).accessibilityLabel("Commands and skills")
    }
}

struct ASlashRow: View {
    let command: ComposerCommand
    let selected: Bool
    var action: () -> Void
    @State private var hover = false
    @Environment(\.aPreviewState) private var preview
    @Environment(\.isEnabled) private var enabled
    @FocusState private var focused: Bool
    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("/" + command.name).textStyle(.bodyMedium).foregroundStyle(P.text).lineLimit(1)
                    Text(command.description).textStyle(.small).foregroundStyle(P.text2).lineLimit(1)
                }.frame(maxWidth: .infinity, alignment: .leading)
                if command.behavior == "terminal" { Text("Terminal").textStyle(.caption).foregroundStyle(P.text2) }
                Text(command.source).textStyle(.caption).foregroundStyle(P.text2).padding(.horizontal, 6).padding(.vertical, 2)
                    .background(P.inset, in: RoundedRectangle(cornerRadius: 3)).stroked(P.border, radius: 3)
            }.padding(.horizontal, 8).frame(height: 46).contentShape(Rectangle())
                .background(selected || preview == .pressed ? P.active : hover || preview == .hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: 7))
                .stroked(selected ? P.borderStrong : .clear, radius: 7)
        }.buttonStyle(.plain).onHover { hover = $0 }.disabled(command.behavior == "unsupported")
            .opacity(enabled && command.behavior != "unsupported" ? 1 : 0.5)
            .focused($focused).focusEffectDisabled().focusRing(focused || preview == .focus)
            .accessibilityLabel("/\(command.name), \(command.description), \(command.source)\(command.behavior == "terminal" ? ", opens in Terminal" : "")")
            .accessibilityValue(selected ? "Selected" : "")
            .help(command.description + (command.argument_hint.isEmpty ? "" : " · " + command.argument_hint))
    }
}
