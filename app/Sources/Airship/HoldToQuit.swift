import SwiftUI
import AppKit

/// Hold ⌘Q to quit (app.md §13, system.md §3.19). A ⌘Q tap never quits: it shows a centred HUD whose bar fills over
/// `duration`; keep holding and Airship quits, let go of Q or ⌘ first and the HUD fades after `linger`. Quit chosen
/// with the mouse (Airship › Quit, the Dock) quits at once. Settings → General turns it off.
struct QuitHold: Equatable {
    static let duration: TimeInterval = 1.0
    static let linger: TimeInterval = 1.5
    static let defaultsKey = "holdToQuit"

    enum Step: Equatable { case pass, begin, swallow, cancel }

    /// When the hold began (event timestamps: seconds since boot); nil while not holding.
    private(set) var startedAt: TimeInterval?

    /// ⌘Q exactly: ⇧⌘Q (log out) and ⌥⌘Q stay the system's.
    static func matches(_ characters: String?, _ flags: NSEvent.ModifierFlags) -> Bool {
        characters?.lowercased() == "q" && flags.intersection(.deviceIndependentFlagsMask).subtracting([.capsLock, .numericPad, .function]) == .command
    }

    /// A ⌘Q key-down. The first press starts the hold; key repeats and presses while holding are swallowed, so
    /// the menu bar's Quit never sees them.
    mutating func press(at t: TimeInterval, isRepeat: Bool) -> Step {
        if startedAt != nil || isRepeat { return .swallow }
        startedAt = t
        return .begin
    }

    /// Q or ⌘ let go (or the app lost focus) before the bar filled.
    mutating func release() -> Step {
        guard startedAt != nil else { return .pass }
        startedAt = nil
        return .cancel
    }

    func complete(at t: TimeInterval) -> Bool { startedAt.map { t - $0 >= Self.duration - 0.01 } ?? false }
}

/// Wires `QuitHold` to KeyRouter's monitors and owns the HUD panel.
@MainActor final class HoldToQuit {
    static let shared = HoldToQuit()
    static var enabled: Bool { UserDefaults.standard.object(forKey: QuitHold.defaultsKey) as? Bool ?? true }

    private var hold = QuitHold()
    private var fire: DispatchWorkItem?
    private var fade: DispatchWorkItem?
    private var panel: NSPanel?
    private let hud = QuitHUDModel()
    private var resign: NSObjectProtocol?
    private var confirmed = false

    /// A key-down from the router; true when it was ⌘Q and must not reach the menu bar.
    func keyDown(_ e: NSEvent) -> Bool {
        guard Self.enabled, QuitHold.matches(e.charactersIgnoringModifiers, e.modifierFlags) else { return false }
        if hold.press(at: e.timestamp, isRepeat: e.isARepeat) == .begin { begin() }
        return true
    }
    /// From `applicationShouldTerminate`: a quit from the ⌘Q key waits for the hold; one from the mouse, the Dock or
    /// an Apple event (`currentEvent` is not ⌘Q) goes ahead, and so does the hold's own `terminate` once it completes.
    func shouldTerminate(_ current: NSEvent?) -> Bool {
        if confirmed || !Self.enabled { return true }
        guard let e = current, e.type == .keyDown, QuitHold.matches(e.charactersIgnoringModifiers, e.modifierFlags) else { return true }
        _ = keyDown(e)
        return false
    }
    func keyUp(_ e: NSEvent) { if e.charactersIgnoringModifiers?.lowercased() == "q" { cancel() } }
    func flagsChanged(_ e: NSEvent) { if !e.modifierFlags.contains(.command) { cancel() } }

    private func begin() {
        fade?.cancel()
        show()
        hud.progress = 0
        withAnimation(.linear(duration: QuitHold.duration)) { hud.progress = 1 }
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            // ⌘ let go without a flagsChanged reaching us (another app took a key, a synthetic event): cancel, never quit.
            guard self.hold.complete(at: ProcessInfo.processInfo.systemUptime), NSEvent.modifierFlags.contains(.command) else { self.cancel(); return }
            self.confirmed = true
            NSApp.terminate(nil)
        }
        fire = work
        DispatchQueue.main.asyncAfter(deadline: .now() + QuitHold.duration, execute: work)
        if resign == nil {
            resign = NotificationCenter.default.addObserver(forName: NSApplication.didResignActiveNotification, object: nil, queue: .main) { _ in
                MainActor.assumeIsolated { HoldToQuit.shared.cancel() }
            }
        }
    }

    private func cancel() {
        guard hold.release() == .cancel else { return }
        fire?.cancel()
        withAnimation(Motion.exit) { hud.progress = 0 }
        let work = DispatchWorkItem { [weak self] in self?.hide() }
        fade = work
        DispatchQueue.main.asyncAfter(deadline: .now() + QuitHold.linger, execute: work)
    }

    private func show() {
        let p = panel ?? makePanel()
        panel = p
        p.appearance = NSApp.effectiveAppearance
        let screen = NSApp.keyWindow?.screen ?? NSScreen.main
        if let f = screen?.visibleFrame {
            p.setFrameOrigin(NSPoint(x: f.midX - p.frame.width / 2, y: f.midY - p.frame.height / 2))
        }
        if !p.isVisible { p.alphaValue = 0; p.orderFrontRegardless() }
        NSAnimationContext.runAnimationGroup { $0.duration = Motion.reduced ? 0.06 : 0.12; p.animator().alphaValue = 1 }
    }

    private func hide() {
        guard let p = panel else { return }
        NSAnimationContext.runAnimationGroup({ $0.duration = Motion.reduced ? 0.1 : 0.2; p.animator().alphaValue = 0 },
                                             completionHandler: { MainActor.assumeIsolated { if p.alphaValue == 0 { p.orderOut(nil) } } })
    }

    private func makePanel() -> NSPanel {
        let size = NSSize(width: 248, height: 76)
        let p = NSPanel(contentRect: NSRect(origin: .zero, size: size), styleMask: [.nonactivatingPanel], backing: .buffered, defer: true)
        p.isFloatingPanel = true
        p.level = .statusBar
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle, .transient]
        p.ignoresMouseEvents = true
        p.hidesOnDeactivate = false
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = true
        let blur = NSVisualEffectView(frame: NSRect(origin: .zero, size: size))
        blur.material = .hudWindow
        blur.blendingMode = .behindWindow
        blur.state = .active
        blur.wantsLayer = true
        blur.layer?.cornerRadius = Radius.r4
        blur.layer?.cornerCurve = .continuous
        blur.layer?.masksToBounds = true
        let host = NSHostingView(rootView: QuitHUD(model: hud))
        host.frame = blur.bounds
        host.autoresizingMask = [.width, .height]
        blur.addSubview(host)
        p.contentView = blur
        return p
    }
}

@Observable @MainActor final class QuitHUDModel {
    var progress: Double = 0
}

/// "Hold ⌘Q to Quit" over a 4 pt bar that fills while ⌘Q is held (system.md §3.19).
struct QuitHUD: View {
    let model: QuitHUDModel
    var body: some View {
        VStack(spacing: Space.x12) {
            Text("Hold ⌘Q to Quit").textStyle(.title).foregroundStyle(P.text)
            Capsule().fill(P.border)
                .overlay(alignment: .leading) {
                    GeometryReader { g in Capsule().fill(P.accent).frame(width: g.size.width * model.progress) }
                }
                .frame(width: 176, height: 4)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .overlay(RoundedRectangle(cornerRadius: Radius.r4, style: .continuous).strokeBorder(P.border, lineWidth: P.hairline))
    }
}
