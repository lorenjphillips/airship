import SwiftUI
import AppKit
import PDFKit

final class ViewerTextView: NSTextView {
}

struct ViewerText: NSViewRepresentable {
    let page: ViewerPage
    let tab: ViewerTab
    @Bindable var viewer: ViewerStore
    let theme: Int
    func makeCoordinator() -> Coordinator { Coordinator() }
    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.hasVerticalScroller = true; scroll.hasHorizontalScroller = true
        scroll.autohidesScrollers = true; scroll.drawsBackground = false
        let text = ViewerTextView(frame: .zero)
        text.isEditable = false; text.isSelectable = true; text.isRichText = true
        text.isVerticallyResizable = true; text.isHorizontallyResizable = true
        text.autoresizingMask = [.width]
        text.textContainerInset = NSSize(width: 14, height: 12)
        text.minSize = .zero; text.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        text.layoutManager?.allowsNonContiguousLayout = true
        text.delegate = context.coordinator
        text.drawsBackground = false
        text.setAccessibilityLabel("File contents. " + page.interval)
        scroll.documentView = text
        context.coordinator.text = text
        scroll.contentView.postsBoundsChangedNotifications = true
        context.coordinator.observer = NotificationCenter.default.addObserver(forName: NSView.boundsDidChangeNotification, object: scroll.contentView, queue: .main) { [weak coordinator = context.coordinator] _ in
            MainActor.assumeIsolated { coordinator?.scrolled() }
        }
        return scroll
    }
    func updateNSView(_ scroll: NSScrollView, context: Context) {
        let coordinator = context.coordinator
        coordinator.viewer = viewer
        coordinator.tabID = tab.id; coordinator.workspaceKey = viewer.key
        guard let text = coordinator.text else { return }
        coordinator.applying = true
        defer { coordinator.applying = false }
        let identity = page.revision + ":\(page.offset):\(tab.rendered):\(theme):\(ZoomState.shared.level)"
        if coordinator.identity != identity {
            coordinator.identity = identity; coordinator.query = "\0"
            let oldSelection = viewer.selection.isEmpty ? NSRange(location: 0, length: 0) : text.selectedRange()
            let oldOrigin = NSPoint(x: scroll.contentView.bounds.minX, y: tab.scroll)
            let font = NSFont.monospacedSystemFont(ofSize: 12 * ZoomState.shared.scale, weight: .regular)
            let value = NSMutableAttributedString(string: page.text, attributes: [.font: font, .foregroundColor: NSColor(P.text)])
            if tab.rendered, page.kind == .markdown, page.end == page.size, page.offset == 0,
               let parsed = page.markdown {
                value.setAttributedString(NSAttributedString(string: parsed.text, attributes: [.font: NSFont.systemFont(ofSize: 13 * ZoomState.shared.scale), .foregroundColor: NSColor(P.text)]))
                for span in parsed.spans {
                    var font = span.code ? NSFont.monospacedSystemFont(ofSize: span.size * ZoomState.shared.scale, weight: .regular) : NSFont.systemFont(ofSize: span.size * ZoomState.shared.scale, weight: span.bold ? .semibold : .regular)
                    if span.italic { font = NSFontManager.shared.convert(font, toHaveTrait: .italicFontMask) }
                    value.addAttribute(.font, value: font, range: span.range)
                    if span.code { value.addAttribute(.backgroundColor, value: NSColor(P.surface), range: span.range) }
                }
            } else {
                let colors = [P.nsColor("accentText"), P.nsColor("warnFg"), P.nsColor("okFg"), P.nsColor("text3")]
                for token in page.tokens where token.range.location + token.range.length <= value.length {
                    value.addAttribute(.foregroundColor, value: colors[token.kind % colors.count], range: token.range)
                }
            }
            text.textStorage?.setAttributedString(value)
            if oldSelection.location + oldSelection.length <= value.length { text.setSelectedRange(oldSelection) }
            coordinator.restoreOrigin = oldOrigin
            text.setAccessibilityLabel("File contents. " + page.interval)
        }
        let width = max(120, scroll.contentSize.width - 28)
        if coordinator.wrap != tab.wrap || coordinator.width != width {
            coordinator.wrap = tab.wrap; coordinator.width = width
            text.textContainer?.containerSize = NSSize(width: tab.wrap ? width : 1_000_000, height: CGFloat.greatestFiniteMagnitude)
            text.textContainer?.widthTracksTextView = tab.wrap
            text.isHorizontallyResizable = !tab.wrap
            scroll.hasHorizontalScroller = !tab.wrap
            if tab.wrap { text.setFrameSize(NSSize(width: scroll.contentSize.width, height: max(text.frame.height, scroll.contentSize.height))) }
        }
        if let origin = coordinator.restoreOrigin {
            if origin.y > 0, let container = text.textContainer { text.layoutManager?.ensureLayout(for: container) }
            let maximum = max(0, text.frame.height - scroll.contentSize.height)
            scroll.contentView.scroll(to: NSPoint(x: origin.x, y: min(maximum, origin.y)))
            scroll.reflectScrolledClipView(scroll.contentView)
            coordinator.restoreOrigin = nil
        }
        if coordinator.query != viewer.query || coordinator.step != viewer.findStep {
            coordinator.query = viewer.query; coordinator.step = viewer.findStep
            let matches = ViewerFind.ranges(text.string, query: viewer.query)
            DispatchQueue.main.async { [weak viewer] in
                guard let viewer, viewer.active?.id == tab.id, viewer.query == coordinator.query else { return }
                viewer.textMatches = matches.count; viewer.matchesCapped = matches.count == 4096
            }
            if !matches.isEmpty {
                let index = ((viewer.findStep % matches.count) + matches.count) % matches.count
                text.setSelectedRange(matches[index]); text.scrollRangeToVisible(matches[index])
                coordinator.captureSelection()
                coordinator.captureScroll()
            }
        }
    }
    static func dismantleNSView(_ scroll: NSScrollView, coordinator: Coordinator) {
        if let observer = coordinator.observer { NotificationCenter.default.removeObserver(observer) }
    }
    @MainActor final class Coordinator: NSObject, NSTextViewDelegate {
        weak var text: NSTextView?
        weak var viewer: ViewerStore?
        var observer: NSObjectProtocol?
        var tabID: UUID?
        var workspaceKey = ""
        var restoreOrigin: NSPoint?
        func scrolled() {
            if !applying, viewer?.filesVisible == true, viewer?.active?.id == tabID { captureScroll() }
        }
        func captureScroll() {
            guard let viewer, let text, let tabID else { return }
            viewer.recordScroll(max(0, text.enclosingScrollView?.contentView.bounds.minY ?? 0), key: workspaceKey, tab: tabID)
        }
        var applying = false
        var identity = ""
        var query = ""
        var step = 0
        var wrap = false
        var width: CGFloat = 0
        func textViewDidChangeSelection(_ notification: Notification) {
            guard !applying else { return }
            captureSelection()
        }
        func captureSelection() {
            guard let text, let viewer, viewer.active?.id == tabID else { return }
            let range = text.selectedRange()
            guard range.location + range.length <= (text.string as NSString).length else { return }
            let selected = (text.string as NSString).substring(with: range)
            if viewer.selection != selected { viewer.selection = selected }
        }
    }
}

enum ViewerFind {
    static func ranges(_ text: String, query: String) -> [NSRange] {
        guard !query.isEmpty else { return [] }
        let source = text as NSString
        var start = 0, result: [NSRange] = []
        while start < source.length, result.count < 4096 {
            let match = source.range(of: query, options: [.caseInsensitive], range: NSRange(location: start, length: source.length - start))
            if match.location == NSNotFound { break }
            result.append(match); start = match.location + max(1, match.length)
        }
        return result
    }
}

struct ViewerPDF: NSViewRepresentable {
    let page: ViewerPage
    @Bindable var viewer: ViewerStore
    func makeNSView(context: Context) -> PDFView {
        let view = PDFView()
        view.delegate = context.coordinator
        view.autoScales = true; view.displayMode = .singlePageContinuous
        view.setAccessibilityLabel("PDF file preview")
        context.coordinator.view = view; context.coordinator.viewer = viewer
        context.coordinator.selectionObserver = NotificationCenter.default.addObserver(forName: .PDFViewSelectionChanged, object: view, queue: .main) { [weak coordinator = context.coordinator] _ in
            MainActor.assumeIsolated { coordinator?.viewer?.selection = coordinator?.view?.currentSelection?.string ?? "" }
        }
        context.coordinator.pageObserver = NotificationCenter.default.addObserver(forName: .PDFViewPageChanged, object: view, queue: .main) { [weak coordinator = context.coordinator] _ in
            MainActor.assumeIsolated { coordinator?.position() }
        }
        return view
    }
    func updateNSView(_ view: PDFView, context: Context) {
        let coordinator = context.coordinator
        if coordinator.revision != page.revision {
            coordinator.stopFind(); coordinator.revision = page.revision; coordinator.query = ""
            view.document = page.pdf?.document()
            DispatchQueue.main.async { coordinator.position() }
        }
        if let control = viewer.pdfControl, coordinator.control != control.1 {
            coordinator.control = control.1
            switch control.0 {
            case "previous": view.goToPreviousPage(nil)
            case "next": view.goToNextPage(nil)
            case "in": view.zoomIn(nil)
            case "out": view.zoomOut(nil)
            default: break
            }
        }
        if coordinator.query != viewer.query {
            coordinator.stopFind(); coordinator.query = viewer.query
            if !viewer.query.isEmpty, let document = view.document {
                coordinator.matchObserver = NotificationCenter.default.addObserver(forName: .PDFDocumentDidFindMatch, object: document, queue: .main) { [weak coordinator] note in
                    MainActor.assumeIsolated { coordinator?.found(note) }
                }
                document.beginFindString(viewer.query, withOptions: .caseInsensitive)
            }
        }
        if coordinator.step != viewer.findStep { coordinator.step = viewer.findStep; coordinator.select() }
    }
    static func dismantleNSView(_ view: PDFView, coordinator: Coordinator) {
        coordinator.stopFind()
        if let observer = coordinator.selectionObserver { NotificationCenter.default.removeObserver(observer) }
        if let observer = coordinator.pageObserver { NotificationCenter.default.removeObserver(observer) }
    }
    func makeCoordinator() -> Coordinator { Coordinator() }
    @MainActor final class Coordinator: NSObject, PDFViewDelegate {
        weak var view: PDFView?
        var control: UUID?
        nonisolated func pdfViewWillClick(onLink sender: PDFView, with url: URL) {
            Task { @MainActor [weak self] in self?.viewer?.notice = "PDF links are not opened automatically. Use File actions to open the original externally." }
        }
        weak var viewer: ViewerStore?
        var revision = ""
        var query = ""
        var step = 0
        var matches: [PDFSelection] = []
        var matchObserver: NSObjectProtocol?
        var selectionObserver: NSObjectProtocol?
        var pageObserver: NSObjectProtocol?
        func position() {
            guard let document = view?.document else { viewer?.pdfPosition = 0; viewer?.pdfPages = 0; return }
            viewer?.pdfPages = document.pageCount
            viewer?.pdfPosition = view?.currentPage.map { document.index(for: $0) + 1 } ?? 0
        }
        func stopFind() {
            view?.document?.cancelFindString()
            if let matchObserver { NotificationCenter.default.removeObserver(matchObserver); self.matchObserver = nil }
            matches = []; viewer?.pdfMatches = 0; viewer?.matchesCapped = false
        }
        func found(_ note: Notification) {
            guard let selection = note.userInfo?["PDFDocumentFoundSelection"] as? PDFSelection else { return }
            guard matches.count < 256 else { viewer?.matchesCapped = true; view?.document?.cancelFindString(); return }
            matches.append(selection); viewer?.pdfMatches = matches.count
            if matches.count == 1 { select() }
        }
        func select() {
            guard !matches.isEmpty else { return }
            let index = ((step % matches.count) + matches.count) % matches.count
            view?.setCurrentSelection(matches[index], animate: false)
            view?.scrollSelectionToVisible(nil)
            viewer?.selection = matches[index].string ?? ""
        }
    }
}
