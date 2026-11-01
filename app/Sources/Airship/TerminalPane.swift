import SwiftUI
import AppKit
import GhosttyTerminal

struct TermTarget: Equatable, Identifiable {
    let host: String
    let target: String
    let title: String
    var isShell = false
    var id: String { host + "|" + target + (isShell ? "|shell" : "") }
    var isPane: Bool { target.contains(":%") || target.hasPrefix("%") }
}

/// The terminal pane (system.md §5.3): the unit's session fills the detail edge to edge, on the terminal's own
/// background, with a small inset so text never touches the window edge. The unit's actions live in the window
/// toolbar. When the attach ends one bar says so and carries Reconnect; the last output stays visible beneath it.
struct TerminalPane: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    private var fontSize: Double { ZoomState.shared.terminalFontSize }

    var body: some View {
        let attachment = store.terminalAttachment(term)
        let dropOwnership = store.fileDropOwnership(term)
        VStack(spacing: 0) {
            if let session = store.sessions[term.id] { SessionBar(session: session).zIndex(1) }
            if let unit = store.unitForDisplay(term),
               unit.blocked?.kind == "login", let runtime = unit.runtime {
                RuntimeSignInView(host: term.host, runtime: runtime, target: unit.commandTarget, loginBlocked: true, blockedSince: unit.blocked?.since, blockedFingerprint: unit.blocked?.fingerprint)
                    .padding(Space.x12)
            }
            if store.termEnded {
                HStack(spacing: 8) {
                    Image(systemName: "bolt.horizontal.circle").foregroundStyle(P.warnFg)
                    Text("Attach ended · the unit keeps running")
                    Spacer(minLength: 8)
                    AButton("Reconnect", kind: .secondary, size: .sm, key: Shortcuts.key(.reconnect)) { store.reconnectTerminal() }.help(Shortcuts.help("Reconnect", .reconnect))
                }
                .padding(.horizontal, 16).padding(.vertical, 8)
                .background(P.warnSoft)
                .hairline(.bottom)
                .transition(.move(edge: .top).combined(with: .opacity))
            }
            FileTransferFeedback(target: term).padding(.horizontal, 12)
            TerminalHost(term: term, attachment: attachment, reader: store.terminalReader, runner: store.cli, isCurrent: { store.ownsTerminalAttachment(attachment) }, freshRuntime: store.sessions[term.id]?.state.runtime, underway: store.sessions[term.id]?.submitted == true, cli: store.cli.path, mock: store.mock, fontSize: fontSize, themeRevision: ThemeState.shared.revision, autofocus: ShellState.shared.terminalAutofocus,
                         onEnded: { if store.ownsTerminalAttachment(attachment) { store.termEnded = true } },
                         onDrop: { urls in Task { await store.insertFiles(urls, target: term, destination: .terminal, ownership: dropOwnership) } },
                         onSubmit: { if store.ownsTerminalAttachment(attachment) { store.sessions[term.id]?.markSubmitted() } })
                .id(attachment.id)
                .padding(.leading, 10).padding(.top, 6).padding(.bottom, 4)
        }
        .task(id: term.id) {
            guard store.sessions[term.id] == nil,
                  let unit = store.units.first(where: { $0.0 == term.host && $0.1.displayName == term.target })?.1 else { return }
            let session = SessionLaunch(CreateState(kind: unit.roleName, name: unit.displayName, host: term.host, runtime: unit.runtime ?? "", cwd: unit.dir ?? "", model: ModelSelection(model: unit.model ?? "", effort: unit.effort ?? "", context: unit.ctx_limit.map(String.init) ?? "", provider: unit.provider ?? "")))
            session.target = term; session.markSubmitted(); store.sessions[term.id] = session
            let (roster, defaults) = await store.sessionRoster(term.host)
            session.roster = roster; session.defaults = defaults
        }
        .animation(Motion.fast, value: store.termEnded)
        .background(P.sidebar)
        .overlay(alignment: .bottom) {
            if store.chat.failedSendTargetID == term.id, let failure = store.chat.sendFailure {
                ErrorBlock(message: failure.error?.message ?? "Command was not sent", hint: failure.error?.hint ?? "Return to Chat to edit or retry the preserved draft.", command: "airship " + Shell.join(CLIArgs.full(store.chat.failedSendCommand, host: term.host)))
                    .padding(16).background(P.surface)
            }
        }
    }
}

/// Airship owns configuration and attachment; Ghostty owns the PTY, rendering,
/// selection, mouse/trackpad reporting, IME and clipboard protocol.
enum AirshipTerminal {
    @MainActor
    static func controller(fontSize: Double) -> TerminalController {
        TerminalController(theme: P.terminalTheme) {
            $0.withFontFamily("SF Mono")
            $0.withFontSize(Float(fontSize))
            for key in ["super+equal", "super+shift+equal", "super+minus", "super+zero"] {
                $0.withCustom("keybind", key + "=unbind")
            }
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
    var onSubmit: (() -> Void)?

    override func keyDown(with event: NSEvent) {
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if ([36, 76].contains(event.keyCode) && !flags.contains(.shift))
            || (flags.contains(.control) && ["j", "m"].contains(event.charactersIgnoringModifiers ?? ""))
            || (flags.contains(.command) && event.charactersIgnoringModifiers == "v" && (NSPasteboard.general.string(forType: .string)?.contains("\n") == true)) {
            onSubmit?()
        }
        super.keyDown(with: event)
    }

    override init(frame: NSRect) {
        super.init(frame: frame)
        registerForDraggedTypes([.fileURL])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    private func droppedURLs(_ info: NSDraggingInfo) -> [URL] {
        if let data = info.draggingPasteboard.data(forType: NSPasteboard.PasteboardType(FileDropProviders.selectionType)),
           let paths = try? JSONDecoder().decode([String].self, from: data) {
            return paths.filter { $0.hasPrefix("/") }.map { URL(fileURLWithPath: $0) }
        }
        return info.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
    }
    private func highlightDrop(_ active: Bool) {
        wantsLayer = true
        layer?.borderWidth = active ? 2 : 0
        layer?.borderColor = P.nsColor("accent").cgColor
        layer?.cornerRadius = 8
    }
    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        let accepts = !droppedURLs(sender).isEmpty; highlightDrop(accepts); return accepts ? .copy : []
    }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { draggingEntered(sender) }
    override func draggingExited(_ sender: NSDraggingInfo?) { highlightDrop(false) }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        highlightDrop(false)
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
        if let text, !text.isEmpty { if text.contains("\n") || text.contains("\r") { onSubmit?() }; paste(text: text) }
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
    let attachment: TerminalAttachment
    let reader: TerminalAttachmentReader
    let runner: any CLIRunner
    let isCurrent: () -> Bool
    let freshRuntime: String?
    let underway: Bool
    let cli: String?
    let mock: Bool
    let fontSize: Double
    let themeRevision: Int
    var autofocus = true
    let onEnded: () -> Void
    let onDrop: ([URL]) -> Void
    let onSubmit: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator(fontSize: fontSize, onEnded: onEnded, receivesAppNotifications: !term.isShell) }

    func makeNSView(context: Context) -> AppTerminalView {
        let view = AirshipGhosttyView(frame: .zero)
        view.delegate = context.coordinator
        view.onDropFiles = onDrop
        view.onSubmit = onSubmit
        view.configuration = TerminalSurfaceOptions(backend: .inMemory(InMemoryTerminalSession(write: { _ in }, resize: { _ in })))
        if mock {
            let session = InMemoryTerminalSession(write: { _ in }, resize: { _ in })
            context.coordinator.mockSession = session
            view.configuration = TerminalSurfaceOptions(backend: .inMemory(session))
        } else if cli != nil {
            let coordinator = context.coordinator
            guard isCurrent() else { return view }
            let token = reader.begin { [weak view, weak coordinator] in
                coordinator?.attachTask?.cancel()
                coordinator?.stopWatchingExit()
                view?.controller = nil
            }
            coordinator.cancelAttachment = { reader.cancel(token) }
            coordinator.attachTask = Task { @MainActor [weak view, weak coordinator] in
                guard isCurrent(), let result = await reader.read(attachment, token: token, runner: runner),
                      !Task.isCancelled, isCurrent(), let view, let coordinator else { return }
                guard result.succeeded, let command = result.data(as: AttachPlan.self)?.command else {
                    let message = result.error?.message ?? "The CLI returned an invalid terminal attachment"
                    let hint = result.error?.hint ?? "Reconnect to request a fresh attachment plan."
                    let recovery = "airship " + Shell.join(CLIArgs.full(attachment.arguments, host: term.host))
                    let session = InMemoryTerminalSession(write: { _ in }, resize: { _ in })
                    coordinator.mockSession = session
                    view.controller = nil
                    view.configuration = TerminalSurfaceOptions(backend: .inMemory(session))
                    view.controller = AirshipTerminal.controller(fontSize: coordinator.appliedFontSize)
                    session.receive(message + "\r\n" + hint + "\r\n" + recovery + "\r\n")
                    coordinator.onEnded()
                    return
                }
                view.controller = nil
                var environment = CLIArgs.environment()
                environment.removeValue(forKey: "AIRSHIP_JSON")
                view.configuration = TerminalSurfaceOptions(
                    workingDirectory: NSHomeDirectory(),
                    envVars: environment.merging(["TERM": "xterm-ghostty", "COLORTERM": "truecolor"]) { _, value in value },
                    command: coordinator.watchingExit("/bin/sh -c " + Shell.q(command)),
                    waitAfterCommand: true
                )
                view.controller = AirshipTerminal.controller(fontSize: coordinator.appliedFontSize)
            }
        } else { context.coordinator.onEnded() }

        view.controller = AirshipTerminal.controller(fontSize: fontSize)
        context.coordinator.view = view
        if let session = context.coordinator.mockSession {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) {
                if let runtime = freshRuntime {
                    session.receive("\u{1b}[2J\u{1b}[H\r\n  \(RuntimeName.label(runtime))  \u{1b}[90m· synthetic preview\u{1b}[0m\r\n\r\n")
                    if underway {
                        session.receive("  \u{1b}[90m› Review the project and suggest the next step.\u{1b}[0m\r\n\r\n  I’ll look through the project structure first.\r\n\r\n  \u{1b}[90mReading src/…\u{1b}[0m\r\n\r\n")
                    }
                    session.receive("  \u{1b}[90m──────────────────────────────────────────────\u{1b}[0m\r\n  › \u{1b}[90mAsk anything\u{1b}[0m\r\n  \u{1b}[90m──────────────────────────────────────────────\u{1b}[0m\r\n")
                } else {
                session.receive("\u{1b}[2J\u{1b}[H\u{1b}[36mAirship synthetic terminal\u{1b}[0m\r\n\r\nAttached to \(term.host):\(term.target) (fixture)\r\nNo agent session or shell is running.\r\n\r\nWaiting for your next instruction…\r\n")
                let swatches = (0..<16).map { "\u{1b}[48;5;\($0)m  " }.joined() + "\u{1b}[0m"
                session.receive("\r\nANSI palette · normal and bright\r\n" + swatches + "\r\n")
                }
            }
        }
        // A click opens the terminal ready to type; arrowing through the sidebar leaves the keyboard there.
        if autofocus { DispatchQueue.main.async { [weak view] in view?.acquireProgrammaticFocus() } }
        return view
    }

    func updateNSView(_ view: AppTerminalView, context: Context) {
        context.coordinator.onEnded = onEnded
        if context.coordinator.appliedThemeRevision != themeRevision {
            // Update the existing Ghostty surface. Palette changes never detach or restart an agent.
            view.controller?.setTheme(P.terminalTheme)
            context.coordinator.appliedThemeRevision = themeRevision
        }
        if context.coordinator.appliedFontSize != fontSize {
            // Update the live surface, not its identity: no SSH reconnect on zoom.
            view.controller?.setTerminalConfiguration(TerminalConfiguration().fontSize(Float(fontSize)))
            context.coordinator.appliedFontSize = fontSize
            if KeyRouter.debug { NSLog("Airship keys: terminal font %.1f", fontSize) }
        }
    }

    static func dismantleNSView(_ view: AppTerminalView, coordinator: Coordinator) {
        if let monitor = coordinator.keyMonitor { NSEvent.removeMonitor(monitor) }
        coordinator.attachTask?.cancel()
        coordinator.attachTask = nil
        coordinator.cancelAttachment?(); coordinator.cancelAttachment = nil
        coordinator.stopWatchingExit()
        if let o = coordinator.focusObserver { NotificationCenter.default.removeObserver(o) }
        if let o = coordinator.pasteObserver { NotificationCenter.default.removeObserver(o) }
        (view as? AirshipGhosttyView)?.onDropFiles = nil
        (view as? AirshipGhosttyView)?.onSubmit = nil
        view.delegate = nil
        view.controller = nil // Detach without stopping the unit.
    }

    final class Coordinator: NSObject, TerminalSurfaceClipboardConfirmationDelegate {
        weak var view: AppTerminalView?
        var appliedFontSize: Double
        var appliedThemeRevision = ThemeState.shared.revision
        var keyMonitor: Any?
        var mockSession: InMemoryTerminalSession?
        var attachTask: Task<Void, Never>?
        var cancelAttachment: (() -> Void)?
        var onEnded: () -> Void
        var focusObserver: Any?
        var pasteObserver: Any?
        private let exitMarker = FileManager.default.temporaryDirectory
            .appendingPathComponent("airship-term-\(UUID().uuidString)")
        private var exitTimer: Timer?

        init(fontSize: Double, onEnded: @escaping () -> Void, receivesAppNotifications: Bool) {
            self.onEnded = onEnded
            appliedFontSize = fontSize
            super.init()
            if receivesAppNotifications {
                focusObserver = NotificationCenter.default.addObserver(forName: .airshipFocusTerminal, object: nil, queue: .main) { [weak self] _ in
                    MainActor.assumeIsolated { _ = self?.view?.acquireProgrammaticFocus() }
                }
                pasteObserver = NotificationCenter.default.addObserver(forName: .airshipPasteTerminal, object: nil, queue: .main) { [weak self] n in
                    guard let text = n.object as? String else { return }
                    _ = MainActor.assumeIsolated {
                        if text.contains("\n") || text.contains("\r") { (self?.view as? AirshipGhosttyView)?.onSubmit?() }
                        return self?.view?.paste(text: text)
                    }
                }
            }
            keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard let self, let view = self.view, view.window?.firstResponder === view,
                      event.modifierFlags.intersection(.deviceIndependentFlagsMask).subtracting([.shift, .numericPad]) == .command
                else { return event }
                switch event.charactersIgnoringModifiers {
                case "c": view.copySelectedTextToPasteboard() // no selection preserves a remote OSC 52 copy
                case "v":
                    if let text = NSPasteboard.general.string(forType: .string), text.contains("\n") || text.contains("\r") { (view as? AirshipGhosttyView)?.onSubmit?() }
                    view.performBindingAction("paste_from_clipboard")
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


/// Independent native window: the agent's Chat and Terminal remain in the main window.
@MainActor final class PlainShellWindow: NSWindowController, NSWindowDelegate {
    private let onClose: () -> Void
    init(term: TermTarget, store: AirshipStore, onClose: @escaping () -> Void) {
        self.onClose = onClose
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 800, height: 520),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.title = "Shell · \(term.title) · \(store.label(term.host))"
        window.isReleasedWhenClosed = false
        window.contentViewController = NSHostingController(rootView: PlainShellPane(term: term).environment(store))
        super.init(window: window)
        window.delegate = self
        window.center()
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }
    func windowWillClose(_ notification: Notification) { window?.contentViewController = nil; onClose() }
}

struct PlainShellPane: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    @State private var ended = false
    @State private var generation = 0
    @State private var reader = TerminalAttachmentReader()
    var body: some View {
        let attachment = TerminalAttachment(target: term, generation: generation)
        VStack(spacing: 0) {
            if ended {
                HStack {
                    Text("Shell ended").foregroundStyle(.secondary)
                    Spacer()
                    AButton("Open Again", kind: .secondary, size: .sm) { reader.cancel(); ended = false; generation += 1 }
                }.padding(12)
                Text("airship " + Shell.join(["attach", term.host + ":" + term.target, "--shell"]))
                    .font(.caption.monospaced()).textSelection(.enabled).padding(.bottom, 8)
            }
            TerminalHost(term: term, attachment: attachment, reader: reader, runner: store.cli, isCurrent: { store.active && attachment.generation == generation }, freshRuntime: nil, underway: false, cli: store.cli.path, mock: store.mock,
                         fontSize: ZoomState.shared.terminalFontSize, themeRevision: ThemeState.shared.revision,
                         onEnded: { ended = true }, onDrop: { _ in }, onSubmit: {})
                .id(generation).padding(8)
        }.background(P.sidebar).onDisappear { reader.cancel() }
    }
}
