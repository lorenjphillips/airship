import SwiftUI
import AppKit

/// View anchors use AppKit conversion so toolbar items and the Settings window share the same coordinates.
/// These probes observe geometry only; they never replace native control delegates or event routing.
enum TourTarget: Hashable { case sidebar, new, palette, palettePanel, terminal, details, appearance }
private final class WeakTourView { weak var view: NSView?; init(_ view: NSView) { self.view = view } }

@MainActor @Observable final class GuidedTour {
    static let shared = GuidedTour()
    static let offeredKey = "guidedTourOffered"
    var step: Int? = nil
    var invitation = false
    @ObservationIgnored private var anchors: [TourTarget: WeakTourView] = [:]
    @ObservationIgnored private var previousSettings = false
    @ObservationIgnored private var previousTab = "General"
    @ObservationIgnored private var previousPalette = false
    @ObservationIgnored private var previousQuery = ""
    @ObservationIgnored private var previousColumns: NavigationSplitViewVisibility = .all
    @ObservationIgnored private var previousResponder: WeakTourView?

    struct Stop {
        let title: String
        let text: String
        let target: TourTarget
    }
    static let stops = [
        Stop(title: "Your attention, in one place", text: "Needs You collects questions and permissions. Select a unit below to see its terminal.", target: .sidebar),
        Stop(title: "Start with New", text: "New opens an orchestrator ready to type. Change its session chips if needed, or choose Agent or Lane from the menu.", target: .new),
        Stop(title: "Find anything with ⌘K", text: "Jump to a unit, run an action, or change a setting. Type to narrow the list.", target: .palettePanel),
        Stop(title: "A terminal for every unit", text: "Select a unit to work in its terminal. Closing the pane leaves the unit running.", target: .terminal),
        Stop(title: "Go deeper when you need to", text: "Details (⌘I) shows state and context. Explorer (⇧⌘E) opens the unit’s files.", target: .details),
        Stop(title: "Make it yours", text: "Choose a theme here. Sync with OS is optional; terminal colours follow your theme.", target: .appearance),
    ]
    var active: Bool { step != nil }
    var usesExample: Bool { step == 3 || step == 4 }

    func offer() {
        guard !UserDefaults.standard.bool(forKey: Self.offeredKey) else { return }
        UserDefaults.standard.set(true, forKey: Self.offeredKey)
        invitation = true
    }
    func start(_ store: AirshipStore, at index: Int = 0) {
        guard store.onboarding == nil else { return }
        if !active {
            previousSettings = store.settingsOpen; previousTab = store.settingsTab
            previousPalette = store.paletteOpen; previousQuery = store.paletteQuery
            previousColumns = ShellState.shared.columns
            previousResponder = nil
            if let responder = (NSApp?.keyWindow ?? PreviewWindow.window)?.firstResponder as? NSView { previousResponder = WeakTourView(responder) }
        }
        invitation = false
        store.sheet = nil
        if !store.mock {
            store.settingsOpen = false
            ShellSettingsWindow.shared.set(open: false, store: store)
            ShellState.shared.mainWindow?.makeKeyAndOrderFront(nil)
        }
        ShellState.shared.columns = .all
        go(index, store)
    }
    func go(_ index: Int, _ store: AirshipStore) {
        guard Self.stops.indices.contains(index) else { finish(store); return }
        store.paletteOpen = index == 2
        if index == 2 { store.paletteQuery = "" }
        else if index != 5 {
            // The coach mark owns the keyboard. Keep an existing terminal attached without sending
            // tutorial keystrokes into it; finish restores the saved responder.
            (ShellState.shared.mainWindow ?? PreviewWindow.window ?? NSApp?.keyWindow)?.makeFirstResponder(nil)
        }
        if index == 5 {
            store.settingsTab = "Appearance"
            // Preview Settings is hosted in the snapshot window, not a second off-screen window.
            if !store.mock {
                store.settingsOpen = true
                ShellSettingsWindow.shared.set(open: true, store: store)
            }
        } else if step == 5 {
            store.settingsOpen = false
            if !store.mock { ShellSettingsWindow.shared.set(open: false, store: store) }
            ShellState.shared.mainWindow?.makeKeyAndOrderFront(nil)
        }
        step = index
    }
    func finish(_ store: AirshipStore) {
        step = nil; invitation = false
        store.paletteOpen = previousPalette; store.paletteQuery = previousQuery
        store.settingsOpen = previousSettings; store.settingsTab = previousTab
        if !store.mock { ShellSettingsWindow.shared.set(open: previousSettings, store: store) }
        ShellState.shared.columns = previousColumns
        if let view = previousResponder?.view { view.window?.makeFirstResponder(view) }
    }
    fileprivate func register(_ target: TourTarget, _ view: NSView) { anchors[target] = WeakTourView(view) }
    fileprivate func rect(_ target: TourTarget, in root: NSView?) -> CGRect? {
        guard let root, let view = anchors[target]?.view, view.window === root.window, view.window != nil else { return nil }
        let r = view.convert(view.bounds, to: root)
        return CGRect(x: r.minX, y: root.isFlipped ? r.minY : root.bounds.height - r.maxY, width: r.width, height: r.height)
    }
}

private struct TourProbe: NSViewRepresentable {
    var target: TourTarget? = nil
    var root: ((NSView) -> Void)? = nil
    func makeNSView(context: Context) -> NSView { NSView() }
    func updateNSView(_ view: NSView, context: Context) {
        DispatchQueue.main.async {
            if let target { GuidedTour.shared.register(target, view) }
            root?(view)
        }
    }
}
extension View {
    func tourAnchor(_ target: TourTarget) -> some View { background(TourProbe(target: target).allowsHitTesting(false)) }
}

/// A modeless, theme-aware coach mark. The scrim blocks accidental underlying actions while Next/Back
/// expose actual UI. Escape always closes, even when the palette's search field has keyboard focus.
struct TourStage: View {
    @Environment(AirshipStore.self) private var store
    @State private var tour = GuidedTour.shared
    @State private var root: NSView?
    @State private var coachHeight: CGFloat = 220
    var settings = false
    var body: some View {
        GeometryReader { geo in
            TimelineView(.periodic(from: .now, by: 0.2)) { _ in
                if let step = tour.step, (step == 5) == settings {
                    let stop = GuidedTour.stops[step]
                    let target: CGRect = {
                        var r = tour.rect(stop.target, in: root) ?? fallback(step, geo.size)
                        if step == 3 { r.size = CGSize(width: min(360, r.width), height: min(180, r.height)) }
                        return r
                    }()
                    let spotlight = target.insetBy(dx: -4, dy: -4).intersection(CGRect(origin: .zero, size: geo.size).insetBy(dx: 8, dy: 8))
                    ZStack(alignment: .topLeading) {
                        SpotlightCutout(hole: spotlight).fill(P.scrim, style: FillStyle(eoFill: true))
                        RoundedRectangle(cornerRadius: 9).strokeBorder(P.accent, lineWidth: 1)
                            .frame(width: max(0, spotlight.width), height: max(0, spotlight.height))
                            .position(x: spotlight.midX, y: spotlight.midY)
                        coach(step, stop)
                            .frame(width: min(316, geo.size.width - 32))
                            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { coachHeight = $0 }
                            .offset(cardOrigin(spotlight, geo.size))
                    }
                    .contentShape(Rectangle())
                    .onTapGesture { } // Keep clicks off the live controls during the tour.
                }
            }
            .background(TourProbe(root: { if root !== $0 { root = $0 } }))
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Airship tour")
        .onExitCommand { tour.finish(store) }
    }
    private func coach(_ index: Int, _ stop: GuidedTour.Stop) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("\(index + 1) / \(GuidedTour.stops.count)").font(.appSystem(size: 11, design: .monospaced)).foregroundStyle(P.text3)
                Spacer()
                AButton("Skip", kind: .quiet, size: .sm, help: Shortcuts.help("Close tour", .tourClose)) { tour.finish(store) }
            }
            Text(stop.title).textStyle(.heading).foregroundStyle(P.text)
            Text(stop.text).textStyle(.body).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 8) {
                if index > 0 { AButton("Back", kind: .secondary, size: .sm, help: Shortcuts.help("Previous step", .tourBack)) { tour.go(index - 1, store) } }
                Spacer(minLength: 0)
                AButton(index == 5 ? "Done" : "Next", kind: .primary, size: .md, help: Shortcuts.help("Next step", .tourNext)) { tour.go(index + 1, store) }
            }
        }
        .padding(16).background(P.raised, in: RoundedRectangle(cornerRadius: 10))
        .stroked(P.borderStrong, radius: 10).elevation(.raised)
        .id(index)
    }
    private func cardOrigin(_ r: CGRect, _ size: CGSize) -> CGSize {
        let width = min(316, size.width - 32)
        let x: CGFloat
        let y: CGFloat
        if tour.step == 2 { x = r.midX - width / 2; y = r.maxY + 12 }
        else if r.maxX + width + 16 <= size.width { x = r.maxX + 12; y = r.minY }
        else if r.minX - width - 12 >= 16 { x = r.minX - width - 12; y = r.minY }
        else { x = r.midX - width / 2; y = r.maxY + 12 < size.height - 220 ? r.maxY + 12 : r.minY - 230 }
        return CGSize(width: max(16, min(x, size.width - width - 16)), height: max(16, min(y, size.height - coachHeight - 16)))
    }
    private func fallback(_ step: Int, _ size: CGSize) -> CGRect {
        switch step {
        case 0: return CGRect(x: 16, y: 60, width: 220, height: 96)
        case 1: return CGRect(x: size.width - 120, y: 8, width: 64, height: 28)
        case 2: return CGRect(x: max(16, (size.width - 560) / 2), y: 48, width: min(560, size.width - 32), height: 150)
        case 5: return CGRect(x: 204, y: 70, width: size.width - 228, height: 48)
        default: return CGRect(x: min(280, size.width / 3), y: 80, width: max(200, size.width - 320), height: 180)
        }
    }
}

private struct SpotlightCutout: Shape {
    let hole: CGRect
    func path(in rect: CGRect) -> Path {
        var p = Path(rect)
        p.addRoundedRect(in: hole, cornerSize: CGSize(width: 9, height: 9))
        return p
    }
}

/// A labeled example in the real detail region when no terminal is open. No fixtures enter the store,
/// no session is started, and nothing here can execute. The same real toolbar anchors are used when available.
struct TourTerminalExample: View {
    @State private var tour = GuidedTour.shared
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Example terminal").textStyle(.caption).foregroundStyle(P.text3)
                Spacer()
                Text("Details  ⌘I    Explorer  ⇧⌘E").textStyle(.caption).foregroundStyle(P.text2).tourAnchor(.details)
            }.padding(16).hairline(.bottom)
            HStack(alignment: .top, spacing: 0) {
                VStack(alignment: .leading, spacing: 12) {
                    Text("$ airship status").foregroundStyle(P.text3)
                    Text("planner    working").foregroundStyle(P.text)
                    Text("Select a unit to open its live terminal.").textStyle(.small).foregroundStyle(P.text2)
                    Spacer()
                }.textStyle(.mono).padding(20).frame(maxWidth: .infinity, alignment: .leading).tourAnchor(.terminal)
                if tour.step == 4 {
                    VStack(alignment: .leading, spacing: 12) {
                        Text("Details").textStyle(.heading)
                        Text("Working").foregroundStyle(P.accent)
                        Text("Folder").foregroundStyle(P.text3)
                        Text("~/src/example").textStyle(.mono)
                        Hairline()
                        Text("Explorer").textStyle(.heading)
                        Text("src\n  app.swift\ntests\nREADME.md").textStyle(.mono).lineSpacing(8)
                        Spacer()
                    }.textStyle(.small).padding(16).frame(width: 180).background(P.sidebar).hairline(.leading).tourAnchor(.details)
                }
            }
        }
        .background(P.canvas)
    }
}

struct TourInvitation: View {
    @Environment(AirshipStore.self) private var store
    @State private var tour = GuidedTour.shared
    var body: some View {
        HStack(spacing: 12) {
            Text("A quick look around?").textStyle(.body)
            AButton("Take the tour", kind: .primary, size: .sm) { tour.start(store) }
            AButton("Later", kind: .quiet, size: .sm) { tour.invitation = false }
        }
        .padding(12).background(P.raised, in: RoundedRectangle(cornerRadius: 8)).stroked().elevation(.raised)
    }
}
