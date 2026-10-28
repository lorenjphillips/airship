import SwiftUI
import AppKit

/// Native text editing, selection and IME. Only an unmodified Return submits.
struct ChatPrompt: NSViewRepresentable {
    @Binding var text: String
    @Environment(\.isEnabled) private var environmentEnabled
    var autofocus = false
    var enabled = true
    var onSend: () -> Void
    func makeCoordinator() -> Coordinator { Coordinator(self) }
    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.drawsBackground = false; scroll.hasVerticalScroller = true
        let editor = PromptTextView()
        editor.isRichText = false; editor.drawsBackground = false
        editor.font = .systemFont(ofSize: 14)
        editor.textContainerInset = NSSize(width: 0, height: 6)
        editor.isVerticallyResizable = true; editor.isHorizontallyResizable = false
        editor.autoresizingMask = [.width]
        editor.textContainer?.widthTracksTextView = true
        editor.delegate = context.coordinator
        editor.setAccessibilityLabel("Message")
        editor.onSend = { [weak coordinator = context.coordinator] in coordinator?.parent.onSend() }
        scroll.documentView = editor
        context.coordinator.focusObserver = NotificationCenter.default.addObserver(forName: .airshipFocusTerminal, object: nil, queue: .main) { [weak editor] _ in
            if let editor, editor.window != nil { editor.window?.makeFirstResponder(editor) }
        }
        if autofocus { DispatchQueue.main.async { [weak editor] in
            if let editor, editor.window?.isKeyWindow == true { editor.window?.makeFirstResponder(editor) }
        } }
        return scroll
    }
    func updateNSView(_ view: NSScrollView, context: Context) {
        context.coordinator.parent = self
        guard let editor = view.documentView as? PromptTextView else { return }
        if editor.string != text { editor.string = text }
        editor.isEditable = enabled && environmentEnabled
        editor.textColor = P.nsColor(enabled && environmentEnabled ? "text" : "text4"); editor.insertionPointColor = P.nsColor("text")
        editor.needsDisplay = true
    }
    final class Coordinator: NSObject, NSTextViewDelegate {
        var parent: ChatPrompt
        var focusObserver: NSObjectProtocol?
        init(_ parent: ChatPrompt) { self.parent = parent }
        deinit { if let focusObserver { NotificationCenter.default.removeObserver(focusObserver) } }
        func textDidChange(_ notification: Notification) {
            if let editor = notification.object as? NSTextView { parent.text = editor.string }
        }
    }
}
final class PromptTextView: NSTextView {
    var onSend: (() -> Void)?
    override func keyDown(with event: NSEvent) {
        let flags = event.modifierFlags.intersection([.shift, .option, .command, .control])
        if [36, 76].contains(event.keyCode), flags.isEmpty, !hasMarkedText() { onSend?(); return }
        super.keyDown(with: event)
    }
    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        if string.isEmpty {
            ("Message…" as NSString).draw(at: NSPoint(x: 5, y: 6), withAttributes: [.font: NSFont.systemFont(ofSize: 14), .foregroundColor: P.nsColor("text3")])
        }
    }
}
