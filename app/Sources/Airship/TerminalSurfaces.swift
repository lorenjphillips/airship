import AppKit
import GhosttyTerminal

@MainActor protocol CachedTerminal: AnyObject {
    var attachment: TerminalAttachment { get }
    var ended: Bool { get }
    func close()
}

@MainActor final class TerminalCache<Terminal: CachedTerminal> {
    let capacity: Int
    private var entries: [Terminal] = []

    init(capacity: Int = 4) { self.capacity = max(1, capacity) }

    var keys: [String] { entries.map(\.attachment.key) }

    func peek(_ key: String) -> Terminal? { entries.first { $0.attachment.key == key } }

    func terminal(for attachment: TerminalAttachment, make: () -> Terminal) -> Terminal {
        if let index = entries.firstIndex(where: { $0.attachment.key == attachment.key }) {
            let found = entries.remove(at: index)
            if found.attachment == attachment, !found.ended {
                entries.append(found)
                return found
            }
            found.close()
        }
        let created = make()
        entries.append(created)
        while entries.count > capacity { entries.removeFirst().close() }
        return created
    }

    func release(_ key: String) {
        release { $0.attachment.key == key }
    }

    func release(where matches: (Terminal) -> Bool) {
        for terminal in entries where matches(terminal) { terminal.close() }
        entries.removeAll(where: matches)
    }

    func releaseAll() { release { _ in true } }
}

@MainActor final class AttachedTerminal: NSObject, CachedTerminal, TerminalSurfaceClipboardConfirmationDelegate, TerminalSurfaceLifecycleDelegate {
    let attachment: TerminalAttachment
    let view: AirshipGhosttyView
    private(set) var ended = false
    var onEnded: ((TimeInterval) -> Void)?
    private let started = Date()
    private var dropSurfaceID = UUID()
    private let exitMarker = FileManager.default.temporaryDirectory.appendingPathComponent("airship-term-\(UUID().uuidString)")
    private var exitWatch: DispatchSourceFileSystemObject?
    private var session: InMemoryTerminalSession?
    private weak var surface: TerminalSurface?
    private var fontSize: Double
    private var themeRevision = ThemeState.shared.revision

    init(attachment: TerminalAttachment, cli: String?, mock: Bool, banner: String, fontSize: Double) {
        self.attachment = attachment
        self.fontSize = fontSize
        view = AirshipGhosttyView(frame: .zero)
        super.init()
        view.delegate = self
        if mock || cli == nil {
            let session = InMemoryTerminalSession(write: { _ in }, resize: { _ in })
            self.session = session
            view.configuration = TerminalSurfaceOptions(backend: .inMemory(session))
            let text = mock ? banner : "The airship CLI was not found.\r\nChoose the CLI path in Settings, then reconnect.\r\n"
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { [weak session] in session?.receive(text) }
            if !mock { DispatchQueue.main.async { [weak self] in self?.finish() } }
        } else if let cli {
            var environment = CLIArgs.environment()
            environment.removeValue(forKey: "AIRSHIP_JSON")
            view.configuration = TerminalSurfaceOptions(
                workingDirectory: NSHomeDirectory(),
                envVars: environment.merging(["TERM": "xterm-ghostty", "COLORTERM": "truecolor"]) { _, value in value },
                command: attachment.command(cli: cli, exitMarker: exitMarker.path),
                waitAfterCommand: true
            )
            watchExit()
        }
        view.controller = AirshipTerminal.controller(fontSize: fontSize)
    }

    private func finish() {
        guard !ended else { return }
        ended = true
        stopWatching()
        onEnded?(Date().timeIntervalSince(started))
    }

    private func watchExit() {
        FileManager.default.createFile(atPath: exitMarker.path, contents: nil)
        let descriptor = open(exitMarker.path, O_EVTONLY)
        guard descriptor >= 0 else { return }
        let source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: descriptor, eventMask: [.attrib, .write, .extend, .delete, .rename], queue: .main)
        let path = exitMarker.path
        source.setEventHandler { [weak self] in
            let size = (try? FileManager.default.attributesOfItem(atPath: path)[.size] as? Int) ?? nil
            if size.map({ $0 > 0 }) ?? true { MainActor.assumeIsolated { self?.finish() } }
        }
        source.setCancelHandler { Darwin.close(descriptor) }
        source.resume()
        exitWatch = source
    }

    private func stopWatching() {
        exitWatch?.cancel()
        exitWatch = nil
        try? FileManager.default.removeItem(at: exitMarker)
    }

    func apply(fontSize size: Double, themeRevision revision: Int) {
        if themeRevision != revision {
            view.controller?.setTheme(P.terminalTheme)
            themeRevision = revision
        }
        if fontSize != size {
            view.controller?.setTerminalConfiguration(TerminalConfiguration().fontSize(Float(size)))
            fontSize = size
            if KeyRouter.debug { NSLog("Airship keys: terminal font %.1f", size) }
        }
    }

    var dropSurface: TerminalDropSurface {
        let mounted = (view.superview as? TerminalMount)?.terminal === self
            && view.window != nil && !view.isHiddenOrHasHiddenAncestor
        return TerminalDropSurface(attachment: attachment, id: dropSurfaceID, ended: ended || session != nil,
                                   ready: mounted && surface != nil && Date().timeIntervalSince(started) >= 1) { [weak self] text in
            guard let self, self.view.paste(text: text) else { return false }
            view.acquireProgrammaticFocus()
            return true
        }
    }

    func close() {
        stopWatching()
        onEnded = nil
        view.onSubmit = nil
        view.drops = nil
        view.delegate = nil
        view.controller = nil
        view.removeFromSuperview()
    }

    func terminalDidAttachSurface(_ surface: TerminalSurface) { self.surface = surface }
    func terminalDidDetachSurface() { surface = nil; dropSurfaceID = UUID() }

    func screenText() -> String {
        guard let surface, view.performBindingAction("select_all") else { return "" }
        return surface.readSelection() ?? ""
    }

    func terminalDidRequestClipboardConfirmation(_ request: TerminalClipboardConfirmationRequest) {
        request.respond(allow: request.kind == .paste)
    }
}

final class TerminalMount: NSView {
    private(set) weak var terminal: AttachedTerminal?

    func show(_ next: AttachedTerminal) {
        clear()
        next.view.removeFromSuperview()
        next.view.frame = bounds
        addSubview(next.view)
        terminal = next
    }

    func clear() {
        if let view = terminal?.view, view.superview === self { view.removeFromSuperview() }
        terminal = nil
    }

    override func layout() {
        super.layout()
        for view in subviews where view.frame != bounds { view.frame = bounds }
    }
}

extension AirshipStore {
    func terminalAttachment(_ target: TermTarget) -> TerminalAttachment {
        TerminalAttachment(target: target, unit: unitForDisplay(target))
    }

    var termEnded: Bool {
        get { terminal.map { endedTerminals.contains($0.id) } ?? false }
        set {
            guard let key = terminal?.id else { return }
            if newValue { endedTerminals.insert(key) } else { endedTerminals.remove(key) }
        }
    }

    func terminalEnded(_ key: String, lifetime: TimeInterval) {
        guard active else { return }
        guard let target = terminal, target.id == key else {
            terminals.release(key)
            terminalReconnects[key] = nil
            return
        }
        let unit = unitForDisplay(target)
        let reachable = frames[target.host]?.reachable != false && frames[target.host]?.error == nil
        var policy = terminalReconnects[key] ?? TerminalReconnect()
        guard !mock, reachable, unit?.isAlive != false, let delay = policy.next(lifetime: lifetime) else {
            terminalReconnects[key] = policy
            endedTerminals.insert(key)
            return
        }
        guard let ended = terminals.peek(key), ended.ended else { return }
        let retry = terminalRetry(ended.attachment, backoff: delay)
        policy.retry = retry
        terminalReconnects[key] = policy
        if unit != nil { refresh() }
        Task { [weak ended] in
            do { try await Task.sleep(until: retry.deadline, clock: .continuous) } catch { return }
            guard active, terminal?.id == key, let ended, terminals.peek(key) === ended,
                  terminalReconnects[key]?.retry == retry, terminalAttachment(target).process == retry.process else { return }
            reattachTerminal(key)
        }
    }

    private func terminalRetry(_ attachment: TerminalAttachment, backoff: TimeInterval) -> TerminalRetry {
        let target = attachment.target
        let fresh = canMutate(target.host) && isAnswering(target.host)
        let current = fresh ? unit(target.host, target.target) : nil
        return TerminalRetry(attachment: attachment, current: current, backoff: backoff)
    }

    private func reattachTerminal(_ key: String) {
        terminals.release(key)
        endedTerminals.remove(key)
        termGeneration += 1
    }

    func reconnectTerminal() {
        guard let target = terminal else { return }
        var policy = TerminalReconnect()
        policy.retry = terminalRetry(terminalAttachment(target), backoff: 0)
        terminalReconnects[target.id] = policy
        reattachTerminal(target.id)
    }

    func resumeEndedTerminal(host: String? = nil) {
        guard active, let target = terminal, host == nil || target.host == host, endedTerminals.contains(target.id) else { return }
        reconnectTerminal()
    }

    func releaseClosedTerminals(host: String, status: HostStatus) {
        let selected = terminal?.id
        terminals.release { terminal in
            let target = terminal.attachment.target
            guard target.host == host, target.id != selected else { return false }
            if target.isPane { return !(status.other ?? []).contains { $0.paneRef == target.target } }
            return !(status.units ?? []).contains { $0.displayName == target.target }
        }
        let kept = endedTerminals.filter { $0 == selected || terminals.peek($0) != nil }
        if kept != endedTerminals { endedTerminals = kept }
        terminalReconnects = terminalReconnects.filter { $0.key == selected || terminals.peek($0.key) != nil }
    }

    func releaseBackgroundTerminals() {
        let selected = terminal?.id
        let local = Set(inventory.filter(\.isLocal).compactMap(\.id))
        terminals.release { $0.attachment.key != selected && !local.contains($0.attachment.target.host) }
    }
}
