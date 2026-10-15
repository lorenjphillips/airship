import SwiftUI

/// Every token and component on one page, for the preview harness (`AIRSHIP_PREVIEW_SCREEN=design-system`)
/// and for eyeballing light and dark side by side. Never shown in the app.
struct DesignSystemGallery: View {
    @State private var text = ""
    @State private var filled = "planner"
    @State private var area = ""
    @State private var on = true
    @State private var off = false
    @State private var segment = "Lane"
    @State private var theme = "System"
    @State private var expanded = true
    @State private var fontSize = 12.0
    @State private var radio = "ask"

    var body: some View {
        // No ScrollView: the preview harness sizes the page to the content.
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: Space.x24) {
                section("Colour") { swatches }
                section("Type") { typeScale }
                section("Buttons") { buttons }
                section("Icon buttons and glyphs") { glyphs }
                section("Segmented") {
                    HStack(spacing: Space.x16) {
                        ASegmented(["Orchestrator", "Lane", "Agent"], selection: $segment)
                        ASegmented(["System", "Light", "Dark"], selection: $theme, size: .sm).frame(width: 200)
                    }
                }
                section("Inputs") { inputs }
                section("Chips, badges and marks") { marks }
                section("Rows") { rows }
                section("Key caps and info") {
                    HStack(spacing: Space.x8) {
                        KeyCaps(keys: ["⌘K", "⇧⌘A", "⌥⌘←", "⏎", "⎋"])
                        Info("Keys appear in menus, palette rows, tooltips and sheet actions. Never in body copy.", code: "airship status --json")
                        Text("after caption text").textStyle(.caption).foregroundStyle(P.text2)
                        Info("The 12 pt ring follows small, caption and mono text.", size: .sm)
                    }
                }
                section("Toasts and banners") { toasts }
                section("States") { states }
            }
            .padding(Space.x24)
            .frame(maxWidth: 760, alignment: .leading)
        }
        .background(P.canvas)
        .foregroundStyle(P.text)
    }

    private func section<C: View>(_ title: String, @ViewBuilder _ content: () -> C) -> some View {
        VStack(alignment: .leading, spacing: Space.x12) {
            Text(title).textStyle(.micro).foregroundStyle(P.text3)
            Hairline()
            content()
        }
    }

    private var swatches: some View {
        let names = P.tokens.map(\.name).filter { !$0.hasPrefix("ansi") }
        return LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: Space.x8, alignment: .leading), count: 6), alignment: .leading, spacing: Space.x8) {
            ForEach(names, id: \.self) { name in
                VStack(alignment: .leading, spacing: Space.x4) {
                    RoundedRectangle(cornerRadius: Radius.r2, style: .continuous).fill(P.color(name)).frame(height: 28).stroked(P.border)
                    Text(name).textStyle(.monoCaption).foregroundStyle(P.text2).lineLimit(1)
                }
            }
        }
    }

    private var typeScale: some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            ForEach(AType.allCases, id: \.self) { style in
                HStack(alignment: .firstTextBaseline, spacing: Space.x12) {
                    Text(style.rawValue).textStyle(.monoCaption).foregroundStyle(P.text3).frame(width: 110, alignment: .trailing)
                    Text(style == .micro ? "Orchestrators" : "Checking the test suite · 12m · 182K of 700K").textStyle(style)
                }
            }
        }
    }

    private var buttons: some View {
        VStack(alignment: .leading, spacing: Space.x12) {
            ForEach([AButtonSize.lg, .md, .sm], id: \.height) { size in
                HStack(spacing: Space.controlGap) {
                    AButton("Primary", kind: .primary, size: size, key: "⌘⏎") {}
                    AButton("Secondary", kind: .secondary, size: size, key: "⌘R") {}
                    AButton("Quiet", kind: .quiet, size: size) {}
                    AButton("Destructive", kind: .destructive, size: size, key: "⌃⌘.") {}
                    AButton("Armed", kind: .destructiveFilled, size: size) {}
                    AButton("Link", kind: .link, size: size) {}
                }
            }
            HStack(spacing: Space.controlGap) {
                AButton("Disabled", kind: .primary) {}.disabled(true)
                AButton("Disabled", kind: .secondary) {}.disabled(true)
                AButton("Loading", kind: .primary, loading: true) {}
                AButton("Loading", kind: .secondary, loading: true) {}
                AConfirm("Stop", armedLabel: "Stop planner", key: "⌃⌘.") {}
                AButton("New", kind: .secondary, size: .sm, glyph: .plus) {}
            }
        }
    }

    private var glyphs: some View {
        VStack(alignment: .leading, spacing: Space.x12) {
            HStack(spacing: Space.x4) { ForEach(Glyph.allCases) { g in AIconButton(g, help: g.rawValue) {} } }
            HStack(spacing: Space.x4) { ForEach(Glyph.allCases) { g in AIconButton(g, size: .md, help: g.rawValue) {} } }
            HStack(spacing: Space.x12) { ASpinner(); ASpinner(dashed: true); ADot(color: P.warnDot, size: 6, pulse: true); ADot(color: P.accent) }
        }
    }

    private var inputs: some View {
        VStack(alignment: .leading, spacing: Space.formGap) {
            HStack(alignment: .top, spacing: Space.x16) {
                AField("Name", text: $filled, placeholder: "planner", info: "Lowercase letters, digits and hyphens").frame(width: 220)
                AField("Ref", text: $text, placeholder: "ENG-123", mono: true, error: "Doesn't match [A-Z]+-[0-9]+").frame(width: 220)
                AField(nil, text: $text, placeholder: "Search…", leading: .search, clearable: true).frame(width: 200)
            }
            ATextArea("Goal", text: $area, placeholder: "What should it do?").frame(width: 456)
            HStack(spacing: Space.x24) {
                ASwitch("Open at login", isOn: $on)
                ASwitch("Host tmux from Airship", isOn: $off, info: "Stops repeated macOS privacy prompts by making Airship the process that owns the tmux server")
                ACheck("New worktree", isOn: $on, info: "Creates a worktree beside the checkout")
                ACheck("Leave behind", isOn: $off)
            }
            HStack(spacing: Space.x24) {
                APopup(label: "Host", value: "Studio", items: [AMenuItem("Studio") {}, AMenuItem("Box A", subtitle: "auto-review") {}, AMenuItem("Remove…", destructive: true, separatorBefore: true) {}], selected: "Studio")
                APopup(label: "Apply", value: "At next idle", items: [AMenuItem("At next idle") {}, AMenuItem("At next restart") {}, AMenuItem("Now") {}], selected: "At next idle", info: "Now interrupts the current turn")
                AStepper(label: "Terminal font", value: $fontSize, range: 8...28)
            }
            VStack(spacing: 0) {
                ARadioRow("Asks first", detail: "Agents ask before running tools", selected: radio == "ask", mark: { PermissionMark("ask", showLabel: false) }) { radio = "ask" }
                ARadioRow("Auto-review", detail: "The runtime approves routine actions, asks about risky ones", info: "What can go wrong: a routine action may be approved that you would have declined.", code: "--permission-mode auto", selected: radio == "auto", mark: { PermissionMark("auto", showLabel: false) }) { radio = "auto" }
                ARadioRow("Unattended", detail: "Any command, no sandbox, no questions", selected: radio == "unattended", tint: P.warnFg, mark: { PermissionMark("unattended", showLabel: false) }) { radio = "unattended" }
            }.frame(width: 456)
        }
    }

    private var marks: some View {
        VStack(alignment: .leading, spacing: Space.x12) {
            HStack(spacing: Space.x6) {
                ForEach(Tone.allCases, id: \.self) { AChip($0.rawValue, tone: $0) }
                AChip("airship.party", tone: .info, url: URL(string: "https://airship.party"))
                AChip("checking…", loading: true)
                AChipRow(items: [.init("one"), .init("two"), .init("three"), .init("four"), .init("five")], limit: 3)
                Badge(3); Badge(120)
            }
            HStack(spacing: Space.x16) {
                ForEach(["fail", "wait", "warn", "info", "pass", "pending", "running"], id: \.self) { g in HStack(spacing: Space.x4) { CheckMark(g); Text(g).textStyle(.caption).foregroundStyle(P.text2) } }
            }
            HStack(spacing: Space.x16) {
                PermissionMark("ask"); PermissionMark("auto"); PermissionMark("unattended"); PermissionMark("unattended", stale: "Policy changed · applies at next idle")
                AMeterBars(fraction: 0.65); AMeterBars(fraction: 0.1)
                AMeter(fraction: 0.3); AMeter(fraction: 0.9); AMeter(fraction: 1)
            }
        }
    }

    private var rows: some View {
        VStack(alignment: .leading, spacing: 0) {
            AGroupHeader("Orchestrators")
            ARow(title: "planner", secondary: "Checking the test suite", age: "12m", key: "⌘1", mark: { ZStack { ADot(color: P.accent, size: 7); ASpinner(size: 14) } }, trailing: { AMeter(fraction: 0.3) })
            AGroupHeader("Lanes")
            ARow(title: "build-auth", secondary: "Waiting for the next task", age: "4m", chips: [.init("checks pass", tone: .ok), .init("unattended · restarts at idle", tone: .warn), .init("from box-a")], selected: true, mark: { ADot(color: P.okDot) })
            ARow(title: "review-api-with-a-very-long-name-that-truncates", secondary: "Permission needed", mark: { ZStack { ADot(color: P.badDot); Circle().stroke(P.badDot, lineWidth: 1.5).frame(width: 14, height: 14) } })
            ARow(title: "cache-agent", secondary: "not reporting · 40 s", stale: true, mark: { ADot(color: P.text3.opacity(0.6)) })
            ARow(title: "sync-worker", secondary: "from box-a · verifying", ghost: true, mark: { Circle().stroke(P.text3, lineWidth: 1.25).frame(width: 7, height: 7) })
            ADisclosure("Other panes", count: 3, isExpanded: $expanded) {
                ARow(title: "default:%7", secondary: "$ make test", mark: { ADot(color: P.text3) })
            }
            ACard(selected: true) {
                VStack(alignment: .leading, spacing: Space.x8) {
                    Text("Enable the new retry path behind a flag?").textStyle(.heading)
                    Text("planner · studio · 3m").textStyle(.caption).foregroundStyle(P.text2)
                    AQuote("Yes, default off")
                    HStack(spacing: Space.controlGap) { AButton("Accept", kind: .primary, key: "⌘⏎") {}; AButton("Ship it on", key: "1") {}; AButton("Remove it", key: "2") {} }
                }
            }.padding(.horizontal, Space.gutter).padding(.top, Space.x8)
            ACard(attention: true) {
                HStack(spacing: Space.x8) { AChip("Permission", tone: .bad); Text("review-api · studio").textStyle(.caption).foregroundStyle(P.text2) }
            }.padding(.horizontal, Space.gutter).padding(.top, Space.x8)
        }
    }

    private var toasts: some View {
        VStack(alignment: .leading, spacing: Space.x12) {
            AToast(tone: .ok, message: "Restarted planner", actions: [AToastAction("Undo", key: "⌘Z") {}], onClose: {})
            AToast(tone: .warn, message: "Saved · box-a applies it when reachable", onClose: {})
            AToast(tone: .bad, message: "Move failed at verify", hint: "Destination unreachable. Still on box-a, work intact.", command: "airship move resume mv-frozen", actions: [AToastAction("Retry") {}], onClose: {})
            ABanner(tone: .warn, text: "Evacuate this Mac?", detail: "Battery at 15% or less", actions: [AToastAction("Plan", key: "⌥⌘E") {}, AToastAction("Snooze 30m") {}], onClose: {})
            ABanner(tone: .info, text: "Framework unavailable · core only", info: "'mine' was not found on box-a, so lane roles are off until it is installed or compatible", actions: [AToastAction("Settings") {}])
        }
    }

    private var states: some View {
        VStack(alignment: .leading, spacing: Space.x12) {
            ErrorBlock(message: "Preflight failed", hint: "The destination did not answer within 10 s.", command: "airship move check studio:build-auth --to box-a", retry: {})
            EmptyBlock(title: "Nothing running", detail: "Start an agent, or take the tour with a stub runtime", actions: [AEmptyAction("New agent", key: "⌥⌘N") {}, AEmptyAction("Take the tour") {}, AEmptyAction("Add a machine", key: "⌥⇧⌘N") {}], inset: false)
            LoadingBlock(delay: 0, inset: false).frame(width: 320)
        }
    }
}
