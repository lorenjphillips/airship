import SwiftUI

/// Compact interaction matrix, captured without moving the pointer or stealing keyboard focus.
struct ControlStatesPreview: View {
    private let states: [(String, APreviewState)] = [("Rest", .normal), ("Hover", .hover), ("Pressed", .pressed), ("Disabled", .normal), ("Keyboard", .focus)]
    private let rows = ["Take over", "Zoom", "Primary", "Secondary", "Ghost", "Destructive", "Icon", "Field", "Multiline", "Select", "Tabs", "Switch", "Checkbox", "Radio", "Disclosure", "Count", "Session", "Model", "Chat mode", "Prompt", "Interrupt", "Queue edit", "Attachment", "Slash row", "Find match", "File drop", "Choice", "Deny", "Tool", "Recommend", "Setup agent", "Usage", "API key", "Provider", "Move machine", "Move checkout", "Move folder", "Project folder"]
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x16) {
            Text("Controls").textStyle(.title).foregroundStyle(P.text)
            HStack {
                Color.clear.frame(width: Space.scaled(88), height: 1)
                ForEach(states.indices, id: \.self) { i in Text(states[i].0).textStyle(.captionMedium).foregroundStyle(P.text2).frame(width: Space.scaled(180)) }
            }
            ForEach(rows, id: \.self) { row in
                HStack(spacing: Space.x8) {
                    Text(row).textStyle(.small).foregroundStyle(P.text2).frame(width: Space.scaled(88), alignment: .leading)
                    ForEach(states.indices, id: \.self) { i in
                        sample(row).frame(width: Space.scaled(180), alignment: .leading)
                            .environment(\.aPreviewState, states[i].1).disabled(i == 3)
                    }
                }
            }
        }
        .padding(Space.x24).background(P.canvas)
    }
    @ViewBuilder private func sample(_ row: String) -> some View {
        switch row {
        case "Project folder": ProjectFolderRow(folder: ProjectFolder(name: "Example app", path: "/workspace/example", repository: true)) {}
        case "Zoom": AStepper(value: .constant(Double(ZoomState.shared.level)), range: -2...4, format: { _ in ZoomState.shared.percentage })
        case "Take over": AButton("Take over", kind: .secondary, size: .sm) {}
        case "Interrupt": AButton("Interrupt", kind: .secondary, size: .sm, help: Shortcuts.help("Interrupt turn", .interruptTurn)) {}
        case "Attachment": SentAttachments(items: [ChatAttachment(name: "notes.md", size: 2418, kind: "file")])
        case "Queue edit": AIconButton("pencil", size: .sm, help: "Edit queued message") {}
        case "Usage": AButton("Usage · 94%", kind: .quiet, size: .sm) {}
        case "API key": ASecretField(text: .constant(""))
        case "Move machine": APopup(value: "Build box", items: [AMenuItem("Studio") {}, AMenuItem("Build box") {}])
        case "Move checkout": APopup(value: "Managed checkout", items: [AMenuItem("Managed checkout") {}, AMenuItem("New checkout folder") {}])
        case "Move folder": AField(text: .constant("~/Airship/worker"), mono: true)
        case "Provider": APopup(value: "Endpoint", items: [AMenuItem("Model", sectionTitle: "Endpoint") {}])
        case "Setup agent": ASegmented(["Claude", "Codex"], selection: .constant("Claude"), size: .sm)
        case "Primary": AButton("Run", kind: .primary, key: "⌘⏎") {}
        case "Secondary": AButton("Check", kind: .secondary) {}
        case "Ghost": AButton("Details", kind: .ghost) {}
        case "Destructive": AButton("Stop", kind: .destructive, size: .sm, key: Shortcuts.key(.stop), prominentKey: true) {}
        case "Icon": AIconButton(.plus, size: .md, help: "New") {}
        case "Field": AField(text: .constant("planner"))
        case "Multiline": ATextArea(text: .constant("A short goal"), lines: 2...2)
        case "Select": APopup(value: "Studio", items: [AMenuItem("Studio") {}])
        case "Chat mode": ASegmented(["Chat", "Terminal"], selection: .constant("Chat"), size: .sm)
        case "Recommend": AChoiceRow(label: "Accept", key: "⌘⏎", primary: true) {}
        case "Choice": AChoiceRow(label: "Allow once", number: 1, primary: true) {}
        case "Deny": AChoiceRow(label: "No", number: 2, destructive: true) {}
        case "Tool": Button {} label: { Text("Read file").textStyle(.mono).frame(maxWidth: .infinity).frame(height: Space.scaled(36)) }.buttonStyle(AChatToolStyle()).stroked(P.border, radius: Radius.r3)
        case "Prompt": ChatPrompt(text: .constant("A short goal"), onSend: {}).frame(height: Space.scaled(60)).background(P.surface).stroked(P.borderStrong).focusRing(false)
        case "Find match": Text(FindText.highlighted("Find a retry decision", query: "retry")).textStyle(.body)
        case "Slash row": ASlashRow(command: .init(name: "check", description: "Run checks", source: "user", group: "skill"), selected: false) {}
        case "File drop": Text("Drop files").textStyle(.captionMedium).foregroundStyle(P.accentText)
            .frame(width: 104, height: 32).background(P.accentSoft, in: RoundedRectangle(cornerRadius: 7))
            .overlay { RoundedRectangle(cornerRadius: 7).strokeBorder(P.accent, lineWidth: 2) }
        case "Tabs": ASegmented(["One", "Two"], selection: .constant("One"))
        case "Switch": ASwitch("On", isOn: .constant(true))
        case "Checkbox": ACheck("Keep", isOn: .constant(true))
        case "Disclosure": SidebarDisclosure(open: true, label: "Example") {}
        case "Model": SessionChip(value: "Default model", help: "Model", modelDisplay: ModelDisplay(model: "", runtime: "claude", models: [])) {}
        case "Session": SessionChip(value: "Codex", help: "Runtime") {}
        case "Count": ACount(count: 3, tone: .warn)
        default: ARadioRow("Ask", selected: true) {}
        }
    }
}
