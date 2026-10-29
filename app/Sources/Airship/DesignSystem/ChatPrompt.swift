import SwiftUI
import AppKit

/// Native text editing, selection and IME. Only an unmodified Return submits.
struct ChatPrompt: NSViewRepresentable {
    @Binding var text: String
    @Environment(\.isEnabled) private var environmentEnabled
    var autofocus = false
    var enabled = true
    var onSend: () -> Void
    var onFiles: (([URL]) -> Void)? = nil
    var onImage: ((Data) -> Void)? = nil
    var onFileHover: ((Bool) -> Void)? = nil
    var onFocusChange: (Bool) -> Void = { _ in }
    var argumentHint = ""
    var onCommandKey: ((NSEvent) -> Bool)? = nil
    func makeCoordinator() -> Coordinator { Coordinator(self) }
    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.drawsBackground = false; scroll.hasVerticalScroller = true
        let editor = PromptTextView()
        editor.isRichText = false; editor.drawsBackground = false
        editor.font = .systemFont(ofSize: Space.scaled(14))
        editor.textContainerInset = NSSize(width: 0, height: Space.x6)
        editor.isVerticallyResizable = true; editor.isHorizontallyResizable = false
        editor.autoresizingMask = [.width]
        editor.textContainer?.widthTracksTextView = true
        editor.delegate = context.coordinator
        editor.setAccessibilityLabel("Message")
        editor.registerForDraggedTypes([.fileURL, .png, .tiff])
        if onFiles != nil {
            editor.onFiles = { [weak coordinator = context.coordinator] in coordinator?.parent.onFiles?($0) }
            editor.onFileHover = { [weak coordinator = context.coordinator] in coordinator?.parent.onFileHover?($0) }
        }
        if onImage != nil { editor.onImage = { [weak coordinator = context.coordinator] in coordinator?.parent.onImage?($0) } }
        editor.onSend = { [weak coordinator = context.coordinator] in coordinator?.parent.onSend() }
        editor.onCommandKey = { [weak coordinator = context.coordinator] in coordinator?.parent.onCommandKey?($0) ?? false }
        editor.onFocusChange = { [weak coordinator = context.coordinator] focused in
            DispatchQueue.main.async { coordinator?.parent.onFocusChange(focused) }
        }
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
        let fontSize = Space.scaled(14)
        context.coordinator.parent = self
        guard let editor = view.documentView as? PromptTextView else { return }
        if editor.font?.pointSize != fontSize { editor.font = .systemFont(ofSize: fontSize) }
        editor.textContainerInset = NSSize(width: 0, height: Space.x6)
        if editor.string != text {
            editor.string = text
            editor.setSelectedRange(NSRange(location: (text as NSString).length, length: 0))
        }
        editor.argumentHint = argumentHint
        editor.setAccessibilityHelp(argumentHint.isEmpty ? "Type / at the start for commands and skills" : argumentHint)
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
    var onCommandKey: ((NSEvent) -> Bool)?
    var argumentHint = ""
    var onFiles: (([URL]) -> Void)?
    var onImage: ((Data) -> Void)?
    func pasteAttachment(_ pasteboard: NSPasteboard) -> Bool {
        guard isEditable else { return false }
        let urls = pasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
        if !urls.isEmpty, let onFiles { onFiles(urls); return true }
        guard let onImage, pasteboard.availableType(from: [.png, .tiff]) != nil else { return false }
        if let png = pasteboard.data(forType: .png) { onImage(png); return true }
        if let tiff = pasteboard.data(forType: .tiff), let rep = NSBitmapImageRep(data: tiff),
           let png = rep.representation(using: .png, properties: [:]) { onImage(png); return true }
        return false
    }
    override func paste(_ sender: Any?) {
        if !pasteAttachment(.general) { super.paste(sender) }
    }
    var onFileHover: ((Bool) -> Void)?
    private func fileURLs(_ sender: NSDraggingInfo) -> [URL] {
        if let data = sender.draggingPasteboard.data(forType: NSPasteboard.PasteboardType(FileDropProviders.selectionType)),
           let paths = try? JSONDecoder().decode([String].self, from: data) {
            return paths.filter { $0.hasPrefix("/") }.map { URL(fileURLWithPath: $0) }
        }
        return sender.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
    }
    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        if isEditable && onFiles != nil && (!fileURLs(sender).isEmpty || sender.draggingPasteboard.availableType(from: [.png, .tiff]) != nil) { onFileHover?(true); return .copy }
        return super.draggingEntered(sender)
    }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation {
        if isEditable && onFiles != nil && (!fileURLs(sender).isEmpty || sender.draggingPasteboard.availableType(from: [.png, .tiff]) != nil) { onFileHover?(true); return .copy }
        return super.draggingUpdated(sender)
    }
    override func draggingExited(_ sender: NSDraggingInfo?) { onFileHover?(false); super.draggingExited(sender) }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        onFileHover?(false)
        guard isEditable else { return false }
        let urls = fileURLs(sender)
        if urls.isEmpty && pasteAttachment(sender.draggingPasteboard) { return true }
        if !urls.isEmpty, let onFiles { onFiles(urls); return true }
        return super.performDragOperation(sender)
    }
    var onFocusChange: ((Bool) -> Void)?
    override func becomeFirstResponder() -> Bool {
        let result = super.becomeFirstResponder(); if result { onFocusChange?(true) }; return result
    }
    override func resignFirstResponder() -> Bool {
        let result = super.resignFirstResponder(); if result { onFocusChange?(false) }; return result
    }
    override func keyDown(with event: NSEvent) {
        let flags = event.modifierFlags.intersection([.shift, .option, .command, .control])
        if flags.isEmpty, !hasMarkedText(), onCommandKey?(event) == true { return }
        if (Shortcuts.composerReturn.match(event) != nil || (event.keyCode == 76 && flags.isEmpty)), !hasMarkedText() { onSend?(); return }
        super.keyDown(with: event)
    }
    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        if string.isEmpty {
            ("Message…" as NSString).draw(at: NSPoint(x: 5, y: Space.x6), withAttributes: [.font: font ?? NSFont.systemFont(ofSize: Space.scaled(14)), .foregroundColor: P.nsColor("text3")])
        } else if !argumentHint.isEmpty, string.hasSuffix(" "), !string.contains("\n"), let layoutManager, let textContainer {
            let end = layoutManager.boundingRect(forGlyphRange: NSRange(location: 0, length: layoutManager.numberOfGlyphs), in: textContainer)
            (argumentHint as NSString).draw(at: NSPoint(x: end.maxX + textContainerOrigin.x + 4, y: textContainerOrigin.y), withAttributes: [.font: font ?? NSFont.systemFont(ofSize: Space.scaled(14)), .foregroundColor: P.nsColor("text3")])
        }
    }
}
