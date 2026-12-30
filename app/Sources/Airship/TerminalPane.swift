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

struct TerminalPane: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    private var fontSize: Double { ZoomState.shared.terminalFontSize }

    var body: some View {
        let attachment = store.terminalAttachment(term)
        VStack(spacing: 0) {
            if let unit = store.unitForDisplay(term),
               unit.blocked?.kind == "login", let runtime = unit.runtime {
                RuntimeSignInView(host: term.host, runtime: runtime, target: unit.commandTarget, loginBlocked: true, blockedSince: unit.blocked?.since, blockedFingerprint: unit.blocked?.fingerprint)
                    .padding(.horizontal, Space.x12).padding(.vertical, Space.x4)
            }
            if let unit = store.unitForDisplay(term), let blocked = unit.blocked, blocked.kind == "limit" {
                LimitCard(term: term, unit: unit, blocked: blocked).padding(.horizontal, Space.x12).padding(.vertical, Space.x4)
            }
            if let unit = store.unitForDisplay(term), let blocked = unit.blocked, !blocked.terminalOnly, blocked.kind != "limit",
               blocked.fingerprint != nil, blocked.options?.isEmpty == false {
                TerminalDialogBar(term: term, unit: unit, blocked: blocked).id(blocked.fingerprint)
            }
            if store.endedTerminals.contains(term.id) {
                HStack(spacing: 8) {
                    Image(systemName: "bolt.horizontal.circle").foregroundStyle(P.warnFg)
                    Text("Attach ended · the unit keeps running").textStyle(.small).foregroundStyle(P.text)
                    Spacer(minLength: 8)
                    AButton("Reconnect", kind: .secondary, size: .sm, key: Shortcuts.key(.reconnect)) { store.reconnectTerminal() }.help(Shortcuts.help("Reconnect", .reconnect))
                }
                .modifier(ANoticeBar())
                .transition(.move(edge: .top).combined(with: .opacity))
            }
            FileTransferFeedback(target: term).padding(.horizontal, 12)
            if !term.isPane, let unit = store.unitForDisplay(term), unit.runtime != nil {
                ScrollView(.horizontal, showsIndicators: false) {
                    UnitComposerBar(term: term, unit: unit).padding(.horizontal, Space.x12).padding(.top, Space.x4).padding(.bottom, Space.x8)
                }
            }
            TerminalStartGate(attachment: attachment, generation: store.termGeneration, unit: store.unitForDisplay(term),
                              bypass: store.mock || store.unitForDisplay(term) == nil || store.terminals.peek(attachment.key).map { $0.attachment == attachment && !$0.ended } ?? false) {
                TerminalHost(attachment: attachment, cache: store.terminals, cli: store.cli.path, mock: store.mock,
                             banner: AirshipTerminal.mockScreen(term, runtime: store.mock ? store.unitForDisplay(term)?.runtime : nil, underway: true),
                             fontSize: fontSize, themeRevision: ThemeState.shared.revision, autofocus: ShellState.shared.terminalAutofocus, drops: store.fileDrops,
                             onEnded: { [weak store] lifetime in store?.terminalEnded(attachment.key, lifetime: lifetime) },
                             onSubmit: {})
                    .id(attachment.key + "|" + attachment.process + "|" + String(store.termGeneration))
            }
            .id(attachment.key)
            .padding(.leading, Space.x12).padding(.trailing, Space.x4).padding(.top, Space.x4).padding(.bottom, Space.x8)
        }
        .animation(Motion.fast, value: store.endedTerminals.contains(term.id))
        .background(P.canvas)
        .overlay(alignment: .bottom) {
            if store.chat.failedSendTargetID == term.id, let failure = store.chat.sendFailure {
                ErrorBlock(message: failure.error?.message ?? "Command was not sent", hint: failure.error?.hint ?? "Return to Chat to edit or retry the preserved draft.", command: "airship " + Shell.join(CLIArgs.full(store.chat.failedSendCommand, host: term.host)))
                    .padding(16).background(P.surface)
            }
        }
    }
}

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
            $0.withCustom("cursor-style-blink", "false")
            $0.withCustom("clipboard-read", "deny")
            $0.withCustom("clipboard-write", "allow")
            $0.withCustom("copy-on-select", "clipboard")
            $0.withCustom("mouse-shift-capture", "never")
            $0.withCustom("keybind", "shift+enter=text:\\x1b\\r")
        }
    }

    static func mockScreen(_ term: TermTarget, runtime: String?, underway: Bool) -> String {
        guard let runtime else {
            let swatches = (0..<16).map { "\u{1b}[48;5;\($0)m  " }.joined() + "\u{1b}[0m"
            return "\u{1b}[2J\u{1b}[H\u{1b}[36mAirship synthetic terminal\u{1b}[0m\r\n\r\nAttached to \(term.host):\(term.target) (fixture)\r\nNo agent session or shell is running.\r\n\r\nWaiting for your next instruction…\r\n\r\nANSI palette · normal and bright\r\n" + swatches + "\r\n"
        }
        var text = "\u{1b}[2J\u{1b}[H\r\n  \(RuntimeName.label(runtime))  \u{1b}[90m· synthetic preview\u{1b}[0m\r\n\r\n"
        if underway {
            text += "  \u{1b}[90m› Review the project and suggest the next step.\u{1b}[0m\r\n\r\n  I’ll look through the project structure first.\r\n\r\n  \u{1b}[90mReading src/…\u{1b}[0m\r\n\r\n"
        }
        return text + "  \u{1b}[90m──────────────────────────────────────────────\u{1b}[0m\r\n  › \u{1b}[90mAsk anything\u{1b}[0m\r\n  \u{1b}[90m──────────────────────────────────────────────\u{1b}[0m\r\n"
    }
}

final class AirshipGhosttyView: AppTerminalView {
    private var wheel = TerminalWheel()
    private var terminalWindow = TerminalWindow()
    var drops: FileDropForwarder?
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
        updateVisibility()
        registerForDraggedTypes(FileDropDecoder.types)
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        let center = NotificationCenter.default
        for name in [NSWindow.didChangeOcclusionStateNotification, NSWindow.didMiniaturizeNotification, NSWindow.didDeminiaturizeNotification] {
            center.removeObserver(self, name: name, object: nil)
            if let window {
                center.addObserver(self, selector: #selector(occlusionChanged(_:)), name: name, object: window)
            }
        }
        updateVisibility()
    }

    @objc private func occlusionChanged(_ notification: Notification) { updateVisibility() }

    override func viewDidHide() { super.viewDidHide(); updateVisibility() }
    override func viewDidUnhide() { super.viewDidUnhide(); updateVisibility() }

    private func updateVisibility() {
        terminalWindow.update(occlusionVisible: window?.occlusionState.contains(.visible),
                              minimized: window?.isMiniaturized == true, hidden: isHiddenOrHasHiddenAncestor,
                              apply: setSurfaceVisible)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { drops?.entered(sender.draggingPasteboard) ?? [] }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { drops?.entered(sender.draggingPasteboard) ?? [] }
    override func draggingExited(_ sender: NSDraggingInfo?) { drops?.exited() }
    override func draggingEnded(_ sender: NSDraggingInfo) { drops?.exited() }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool { drops?.perform(sender.draggingPasteboard) ?? false }

    override func scrollWheel(with event: NSEvent) {
        switch wheel.action(delta: event.scrollingDeltaY, precise: event.hasPreciseScrollingDeltas,
                            captured: isMouseCaptured, shift: event.modifierFlags.contains(.shift)) {
        case .report:
            let point = convert(event.locationInWindow, from: nil)
            sendMousePos(x: point.x, y: bounds.height - point.y,
                         modifiers: TerminalInputModifiers(from: event.modifierFlags))
            super.scrollWheel(with: event)
        case .scroll(let lines):
            if lines != 0 { performBindingAction("scroll_page_lines:\(lines)") }
        }
    }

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
    let attachment: TerminalAttachment
    let cache: TerminalCache<AttachedTerminal>?
    let cli: String?
    let mock: Bool
    let banner: String
    let fontSize: Double
    let themeRevision: Int
    var autofocus = true
    var drops: FileDropForwarder?
    let onEnded: (TimeInterval) -> Void
    let onSubmit: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> TerminalMount {
        let mount = TerminalMount()
        let make = { AttachedTerminal(attachment: attachment, cli: cli, mock: mock, banner: banner, fontSize: fontSize) }
        let terminal = cache?.terminal(for: attachment, make: make) ?? make()
        if cache == nil { context.coordinator.owned = terminal }
        bind(terminal)
        mount.show(terminal)
        context.coordinator.start(mount, receivesAppNotifications: !attachment.target.isShell)
        if autofocus { DispatchQueue.main.async { [weak terminal] in _ = terminal?.view.acquireProgrammaticFocus() } }
        return mount
    }

    func updateNSView(_ mount: TerminalMount, context: Context) {
        guard let terminal = mount.terminal else { return }
        bind(terminal)
    }

    private func bind(_ terminal: AttachedTerminal) {
        terminal.onEnded = onEnded
        terminal.view.onSubmit = onSubmit
        terminal.view.drops = drops
        terminal.apply(fontSize: fontSize, themeRevision: themeRevision)
    }

    static func dismantleNSView(_ mount: TerminalMount, coordinator: Coordinator) {
        coordinator.stop()
        mount.clear()
        coordinator.owned?.close()
        coordinator.owned = nil
    }

    @MainActor final class Coordinator {
        var owned: AttachedTerminal?
        private weak var mount: TerminalMount?
        private var keyMonitor: Any?
        private var observers: [Any] = []

        func start(_ mount: TerminalMount, receivesAppNotifications: Bool) {
            self.mount = mount
            if receivesAppNotifications {
                observers.append(NotificationCenter.default.addObserver(forName: .airshipFocusTerminal, object: nil, queue: .main) { [weak mount] _ in
                    MainActor.assumeIsolated { _ = mount?.terminal?.view.acquireProgrammaticFocus() }
                })
                observers.append(NotificationCenter.default.addObserver(forName: .airshipPasteTerminal, object: nil, queue: .main) { [weak mount] note in
                    guard let text = note.object as? String else { return }
                    let key = note.userInfo?["target"] as? String
                    MainActor.assumeIsolated {
                        guard let terminal = mount?.terminal, key == nil || key == terminal.attachment.key else { return }
                        terminal.paste(text)
                    }
                })
            }
            keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak mount] event in
                guard event.modifierFlags.intersection(.deviceIndependentFlagsMask).subtracting([.shift, .numericPad]) == .command,
                      let mount, let view = mount.terminal?.view, view.superview === mount, let window = view.window,
                      TerminalWindow.acceptsClipboard(eventWindow: event.window, window: window, isKey: window.isKeyWindow,
                                                      responder: window.firstResponder, terminal: view, composing: view.hasMarkedText())
                else { return event }
                switch event.charactersIgnoringModifiers {
                case "c": view.copySelectedTextToPasteboard()
                case "v":
                    if let text = NSPasteboard.general.string(forType: .string), text.contains("\n") || text.contains("\r") { view.onSubmit?() }
                    view.performBindingAction("paste_from_clipboard")
                default: return event
                }
                return nil
            }
        }

        func stop() {
            if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
            keyMonitor = nil
            for observer in observers { NotificationCenter.default.removeObserver(observer) }
            observers = []
        }
    }
}

@MainActor final class PlainShellWindow: NSWindowController, NSWindowDelegate {
    private let onClose: () -> Void
    init(term: TermTarget, store: AirshipStore, onClose: @escaping () -> Void) {
        self.onClose = onClose
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 800, height: 520),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.title = "Shell · \(store.displayTitle(term)) · \(store.label(term.host))"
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
    var body: some View {
        VStack(spacing: 0) {
            if ended {
                HStack {
                    Text("Shell ended").foregroundStyle(.secondary)
                    Spacer()
                    AButton("Open Again", kind: .secondary, size: .sm) { ended = false; generation += 1 }
                }.padding(12)
                Text("airship " + Shell.join(["attach", term.host + ":" + term.target, "--shell"]))
                    .font(.caption.monospaced()).textSelection(.enabled).padding(.bottom, 8)
            }
            TerminalHost(attachment: TerminalAttachment(target: term), cache: nil, cli: store.cli.path, mock: store.mock,
                         banner: AirshipTerminal.mockScreen(term, runtime: nil, underway: false),
                         fontSize: ZoomState.shared.terminalFontSize, themeRevision: ThemeState.shared.revision,
                         onEnded: { _ in ended = true }, onSubmit: {})
                .id(generation).padding(Space.x12)
        }.background(P.canvas)
    }
}
