import SwiftUI
import AppKit
import GhosttyTerminal

struct TermTarget: Equatable, Identifiable {
    let host: String
    let target: String
    let title: String
    var id: String { host + "|" + target }
}

/// The terminal pane (system.md §5.3): a 44 pt header with the unit's status mark, name and host, Reconnect
/// and Close icon buttons; a hairline; the surface inset 12 pt left and 8 pt top. When the attach ends one
/// banner says so, carries the Reconnect, and the last output stays visible beneath it.
struct TerminalPane: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    /// Below 820 pt the pane overlays the list and offers a way back (⌥⌘← also returns).
    var showsListButton = false
    @AppStorage("terminalFontSize") private var fontSize: Double = 12

    private var unit: Unit? { store.units.first { $0.0 == term.host && $0.1.displayName == term.target }?.1 }

    var body: some View {
        VStack(spacing: 0) {
            header
            Hairline()
            if store.termEnded {
                ABanner(tone: .warn, text: "Attach ended · the unit keeps running",
                        actions: [AToastAction("Reconnect", key: Shortcuts.key(.reconnect)) { store.reconnectTerminal() }])
                    .padding(.top, Space.x8)
                    .transition(Motion.row)
            }
            TerminalHost(term: term, cli: store.cli.path, mock: store.mock, fontSize: $fontSize, onEnded: { if store.terminal == term { store.termEnded = true } },
                         onDrop: { store.dropFiles($0) })
                .id("\(term.id)#\(store.termGeneration)")
                .padding(.leading, Space.x12).padding(.top, Space.x8)
        }
        .animation(Motion.fast, value: store.termEnded)
        .background(P.sidebar)
        .foregroundStyle(P.text)
    }

    private var header: some View {
        HStack(spacing: Space.x8) {
            if showsListButton {
                AIconButton(.chevronLeft, size: .md, help: Shortcuts.help("Back to the list", .focusList)) { ShellState.shared.listOverTerminal = true }
            }
            StatusGlyph(info: ActivityInfo(unit?.activity, reason: unit?.reason, since: unit?.since, runtime: unit?.runtime, staleNote: store.isStale(term.host) ? "Host not reporting" : nil))
                .frame(width: 16, height: 16)
            Text(term.title).textStyle(.bodyMedium).foregroundStyle(P.text).lineLimit(1).truncationMode(.tail).layoutPriority(1)
            Text(store.label(term.host)).textStyle(.caption).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle)
            Spacer(minLength: Space.x8)
            // Once the attach has ended the banner carries the state and the one Reconnect (§5.3).
            AIconButton(.sidebar, tint: store.explorerOpen ? P.accent : nil, help: Shortcuts.help(store.explorerOpen ? "Hide Explorer" : "Explorer · drag files into the session", .toggleExplorer)) { store.toggleExplorer() }
            if !store.termEnded { AIconButton(.refresh, help: Shortcuts.help("Reconnect", .reconnect)) { store.reconnectTerminal() } }
            AIconButton(.close, help: Shortcuts.help("Close", .close) + " · the session keeps running") { store.closeTerminal() }
        }
        .padding(.horizontal, Space.x12)
        .frame(height: Space.headerH)
    }
}

/// Airship owns configuration and attachment; Ghostty owns the PTY, rendering,
/// selection, mouse/trackpad reporting, IME and clipboard protocol.
enum AirshipTerminal {
    static let sizes: ClosedRange<Double> = 8...28

    static func command(for term: TermTarget, cli: String) -> String {
        Shell.join([cli, "attach", term.host + ":" + term.target])
    }

    @MainActor
    static func controller(fontSize: Double) -> TerminalController {
        TerminalController(theme: P.terminalTheme) {
            $0.withFontFamily("SF Mono")
            $0.withFontSize(Float(fontSize))
            $0.withCustom("term", "xterm-ghostty")
            $0.withCustom("shell-integration", "none")
            $0.withCustom("clipboard-read", "deny")
            $0.withCustom("clipboard-write", "allow")
            $0.withCustom("copy-on-select", "clipboard")
            $0.withCustom("mouse-shift-capture", "never")
            // tmux runs with extended-keys off, so a bare ⇧⏎ reaches the pane as plain ⏎ (submit).
            // ESC-CR is the newline Claude Code / Codex accept everywhere (what /terminal-setup binds).
            $0.withCustom("keybind", "shift+enter=text:\\x1b\\r")
        }
    }
}

final class AirshipGhosttyView: AppTerminalView {
    /// Files dropped from Finder or the Explorer; the store types their paths in (uploading first for a remote unit).
    var onDropFiles: (([URL]) -> Void)?

    override init(frame: NSRect) {
        super.init(frame: frame)
        registerForDraggedTypes([.fileURL])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    private func droppedURLs(_ info: NSDraggingInfo) -> [URL] {
        info.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
    }
    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { droppedURLs(sender).isEmpty ? [] : .copy }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { droppedURLs(sender).isEmpty ? [] : .copy }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        let urls = droppedURLs(sender)
        guard !urls.isEmpty, let onDropFiles else { return false }
        onDropFiles(urls)
        return true
    }

    override func scrollWheel(with event: NSEvent) {
        // A wheel event can arrive without mouseMoved (after focus/attachment or
        // with a stationary trackpad pointer). Give Ghostty its current position
        // before it routes scrolling to the remote pane rather than a tmux border.
        let point = convert(event.locationInWindow, from: nil)
        sendMousePos(x: point.x, y: bounds.height - point.y,
                     modifiers: TerminalInputModifiers(from: event.modifierFlags))
        super.scrollWheel(with: event)
    }

    // Accessibility insertion is a paste into the existing PTY.
    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .textArea }
    override func accessibilityRoleDescription() -> String? { "terminal" }
    override func accessibilityHelp() -> String? { "Airship terminal" }
    override func isAccessibilityEnabled() -> Bool { true }
    override func isAccessibilityFocused() -> Bool { window?.firstResponder === self }
    override func accessibilityValue() -> Any? { "" }
    override func accessibilityNumberOfCharacters() -> Int { 0 }
    override func accessibilitySelectedText() -> String? { "" }
    override func accessibilitySelectedTextRange() -> NSRange { NSRange(location: 0, length: 0) }
    override func accessibilityVisibleCharacterRange() -> NSRange { NSRange(location: 0, length: 0) }
    override func accessibilityInsertionPointLineNumber() -> Int { 0 }
    override func isAccessibilitySelectorAllowed(_ selector: Selector) -> Bool {
        selector == #selector(setAccessibilitySelectedText(_:))
            || selector == #selector(setAccessibilityValue(_:))
            || super.isAccessibilitySelectorAllowed(selector)
    }
    override func setAccessibilitySelectedText(_ text: String?) {
        if let text, !text.isEmpty { paste(text: text) }
    }
    override func setAccessibilityValue(_ value: Any?) {
        if let text = value as? String, !text.isEmpty { paste(text: text) }
    }

    override func becomeFirstResponder() -> Bool {
        let result = super.becomeFirstResponder()
        if result { NSAccessibility.post(element: self, notification: .focusedUIElementChanged) }
        return result
    }
}

private struct TerminalHost: NSViewRepresentable {
    let term: TermTarget
    let cli: String?
    let mock: Bool
    @Binding var fontSize: Double
    let onEnded: () -> Void
    let onDrop: ([URL]) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(fontSize: $fontSize, onEnded: onEnded) }

    func makeNSView(context: Context) -> AppTerminalView {
        let view = AirshipGhosttyView(frame: .zero)
        view.delegate = context.coordinator
        view.onDropFiles = onDrop
        if mock {
            let session = InMemoryTerminalSession(write: { _ in }, resize: { _ in })
            context.coordinator.mockSession = session
            view.configuration = TerminalSurfaceOptions(backend: .inMemory(session))
        } else {
            view.configuration = TerminalSurfaceOptions(
                workingDirectory: NSHomeDirectory(),
                envVars: ["TERM": "xterm-ghostty", "COLORTERM": "truecolor", "AIRSHIP_CLIENT": "app"],
                command: context.coordinator.watchingExit("unset TMUX TMUX_PANE AIRSHIP_UNIT AIRSHIP_CALLER AIRSHIP_FORWARDED; export AIRSHIP_CLIENT=app; " + (cli.map { AirshipTerminal.command(for: term, cli: $0) } ?? "/usr/bin/false")),
                waitAfterCommand: true
            )
        }
        view.controller = AirshipTerminal.controller(fontSize: fontSize)
        context.coordinator.view = view
        if let session = context.coordinator.mockSession {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) {
                session.receive("\u{1b}[2J\u{1b}[H\u{1b}[36mAirship synthetic terminal\u{1b}[0m\r\n\r\nAttached to \(term.host):\(term.target) (fixture)\r\nNo agent session or shell is running.\r\n\r\nWaiting for your next instruction…\r\n")
            }
        }
        DispatchQueue.main.async { [weak view] in view?.acquireProgrammaticFocus() }
        return view
    }

    func updateNSView(_ view: AppTerminalView, context: Context) {
        context.coordinator.fontSize = $fontSize
        context.coordinator.onEnded = onEnded
        if context.coordinator.appliedFontSize != fontSize {
            // Update the live surface, not its identity: no SSH reconnect on zoom.
            view.controller?.setTerminalConfiguration(TerminalConfiguration().fontSize(Float(fontSize)))
            context.coordinator.appliedFontSize = fontSize
        }
    }

    static func dismantleNSView(_ view: AppTerminalView, coordinator: Coordinator) {
        if let monitor = coordinator.keyMonitor { NSEvent.removeMonitor(monitor) }
        coordinator.stopWatchingExit()
        if let o = coordinator.focusObserver { NotificationCenter.default.removeObserver(o) }
        if let o = coordinator.pasteObserver { NotificationCenter.default.removeObserver(o) }
        (view as? AirshipGhosttyView)?.onDropFiles = nil
        view.delegate = nil
        view.controller = nil // Detach without stopping the unit.
    }

    final class Coordinator: NSObject, TerminalSurfaceClipboardConfirmationDelegate {
        weak var view: AppTerminalView?
        var fontSize: Binding<Double>
        var appliedFontSize: Double
        var keyMonitor: Any?
        var mockSession: InMemoryTerminalSession?
        var onEnded: () -> Void
        var focusObserver: Any?
        var pasteObserver: Any?
        private let exitMarker = FileManager.default.temporaryDirectory
            .appendingPathComponent("airship-term-\(UUID().uuidString)")
        private var exitTimer: Timer?

        init(fontSize: Binding<Double>, onEnded: @escaping () -> Void) {
            self.fontSize = fontSize
            self.onEnded = onEnded
            appliedFontSize = fontSize.wrappedValue
            super.init()
            focusObserver = NotificationCenter.default.addObserver(forName: .airshipFocusTerminal, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { _ = self?.view?.acquireProgrammaticFocus() }
            }
            pasteObserver = NotificationCenter.default.addObserver(forName: .airshipPasteTerminal, object: nil, queue: .main) { [weak self] n in
                guard let text = n.object as? String else { return }
                MainActor.assumeIsolated { self?.view?.paste(text: text) }
            }
            keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard let self, let view = self.view, view.window?.firstResponder === view,
                      event.modifierFlags.intersection(.deviceIndependentFlagsMask).subtracting([.shift, .numericPad]) == .command
                else { return event }
                let size = self.fontSize.wrappedValue
                switch event.charactersIgnoringModifiers {
                case "=", "+": self.fontSize.wrappedValue = min(size + 1, AirshipTerminal.sizes.upperBound)
                case "-", "_": self.fontSize.wrappedValue = max(size - 1, AirshipTerminal.sizes.lowerBound)
                case "0": self.fontSize.wrappedValue = 12
                case "c": view.copySelectedTextToPasteboard() // no selection preserves a remote OSC 52 copy
                case "v": view.performBindingAction("paste_from_clipboard")
                default: return event
                }
                return nil
            }
        }

        /// The library doesn't surface child exit, so the command touches a marker file when the
        /// attach ends (Ghostty keeps showing its last output) and we poll for it.
        func watchingExit(_ command: String) -> String {
            exitTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] timer in
                guard let self, FileManager.default.fileExists(atPath: self.exitMarker.path) else { return }
                timer.invalidate()
                MainActor.assumeIsolated { self.onEnded() }
            }
            return "/bin/sh -c " + Shell.q(command + "; /usr/bin/touch " + Shell.q(exitMarker.path))
        }

        func stopWatchingExit() {
            exitTimer?.invalidate()
            try? FileManager.default.removeItem(at: exitMarker)
        }

        func terminalDidRequestClipboardConfirmation(_ request: TerminalClipboardConfirmationRequest) {
            // User-initiated paste is allowed; remote processes cannot read the clipboard.
            request.respond(allow: request.kind == .paste)
        }
    }
}
