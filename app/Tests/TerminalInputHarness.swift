import AppKit
import GhosttyTerminal

private final class InputBytes: @unchecked Sendable {
    private let lock = NSLock()
    private var data = Data()
    func append(_ bytes: Data) { lock.lock(); defer { lock.unlock() }; data.append(bytes) }
    func take() -> Data { lock.lock(); defer { lock.unlock() }; let result = data; data.removeAll(); return result }
}

@main struct TerminalInputHarness {
    @MainActor static func main() async throws {
        _ = NSApplication.shared
        let output = InputBytes()
        let session = InMemoryTerminalSession(write: { output.append($0) }, resize: { _ in })
        let view = AirshipGhosttyView(frame: NSRect(x: 0, y: 0, width: 640, height: 400))
        let controller = AirshipTerminal.controller(fontSize: 12)
        precondition(controller.lastConfigurationIssue == nil)
        view.configuration = TerminalSurfaceOptions(backend: .inMemory(session))
        view.controller = controller
        let window = NSWindow(contentRect: view.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = view
        defer { view.controller = nil; window.contentView = nil }
        func settle() async throws {
            for _ in 0..<10 { controller.tick(); try await Task.sleep(nanoseconds: 10_000_000) }
        }
        var checks = 0
        var submissions = 0
        view.onSubmit = { submissions += 1 }
        for (name, request) in [("legacy", ""), ("kitty1", "\u{1b}[>1u"), ("kitty31", "\u{1b}[>31u"), ("modifyOtherKeys2", "\u{1b}[>4;2m")] {
            session.receive("\u{1b}[<u\u{1b}[>4;0m" + request)
            try await settle(); _ = output.take()
            for code: UInt16 in [36, 76] {
                let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 1, windowNumber: window.windowNumber, context: nil, characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: false, keyCode: code)!
                view.keyDown(with: event)
                try await settle()
                precondition(output.take() == Data([13]), "\(name) key \(code) must submit as CR")
                checks += 1
                let release = NSEvent.keyEvent(with: .keyUp, location: .zero, modifierFlags: [], timestamp: 2, windowNumber: window.windowNumber, context: nil, characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: false, keyCode: code)!
                view.keyUp(with: release); try await settle()
                precondition(output.take().isEmpty, "A release must not submit twice")
                checks += 1
                let newline = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .shift, timestamp: 3, windowNumber: window.windowNumber, context: nil, characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: false, keyCode: code)!
                view.keyDown(with: newline); try await settle()
                precondition(output.take() == Data([27, 13]), "Shift Return stays a newline")
                checks += 1
            }
        }
        precondition(submissions == 8, "Only unshifted key-downs freeze session placement")
        print("Terminal input harness: \(checks + 1) checks passed")
    }
}
