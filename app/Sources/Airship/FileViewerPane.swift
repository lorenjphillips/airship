import SwiftUI
import AppKit
import PDFKit

final class ViewerHostingView<Content: View>: NSHostingView<Content> {
    override var acceptsFirstResponder: Bool { true }
}

struct ViewerScope<Content: View>: NSViewRepresentable {
    let content: Content
    var viewer: ViewerStore? = nil
    var identifier = "airship-file-viewer"
    func makeNSView(context: Context) -> ViewerHostingView<Content> {
        let host = ViewerHostingView(rootView: content)
        host.identifier = NSUserInterfaceItemIdentifier(identifier)
        host.setAccessibilityLabel(identifier == "airship-file-viewer" ? "File preview" : "Session")
        host.sizingOptions = []
        return host
    }
    func updateNSView(_ view: ViewerHostingView<Content>, context: Context) {
        view.rootView = content
        guard let viewer, !viewer.loading else { return }
        let request = viewer.focusRequest, tab = viewer.active?.id
        DispatchQueue.main.async { [weak view, weak viewer] in
            guard let view, let window = view.window, let viewer, viewer.consumeFocus(request, tab: tab) else { return }
            func target(_ node: NSView) -> NSView? {
                if node is ViewerTextView || node is PDFView { return node }
                for child in node.subviews { if let found = target(child) { return found } }
                return nil
            }
            window.makeFirstResponder(target(view) ?? view)
        }
    }
    func sizeThatFits(_ proposal: ProposedViewSize, nsView: ViewerHostingView<Content>, context: Context) -> CGSize? {
        CGSize(width: proposal.width ?? 400, height: proposal.height ?? 300)
    }
}

struct FileViewerPane: View {
    @Environment(AirshipStore.self) private var store
    @Bindable var viewer: ViewerStore
    @State private var byteInput = ""
    @State private var imageScale = 1.0
    @FocusState private var finding: Bool
    var body: some View {
        ViewerScope(content: contents.environment(store), viewer: viewer).frame(maxWidth: .infinity, maxHeight: .infinity).clipped()
    }
    private var contents: some View {
        VStack(spacing: 0) {
            HStack(spacing: 4) {
            ScrollView(.horizontal) {
                HStack(spacing: 2) {
                    ForEach(viewer.tabs) { tab in
                        HStack(spacing: 4) {
                            Button { viewer.select(tab.id) } label: {
                                Text(tab.location.name).font(tab.pinned ? .appSystem(size: 12) : Font.appSystem(size: 12).italic()).lineLimit(1)
                            }.buttonStyle(.plain)
                                .accessibilityLabel(tab.location.reference + (tab.pinned ? ", kept open" : ", preview"))
                                .accessibilityValue(tab.id == viewer.active?.id ? "Selected" : "")

                        }.padding(.horizontal, 8).padding(.vertical, 4)
                            .background(tab.id == viewer.active?.id ? P.surface : P.canvas)
                            .onTapGesture(count: 2) { viewer.keep() }
                    }
                }
            }.fixedSize(horizontal: false, vertical: true)
            if viewer.active?.pinned == false { Button("Keep Preview") { viewer.keep() }.buttonStyle(.plain).fixedSize() }
            AIconButton("xmark", help: "Close File") { viewer.close() }
            }.padding(.trailing, 4)
            Divider()
            if let tab = viewer.active {
                HStack(spacing: 6) {
                    Text(tab.location.reference).font(.appSystem(size: 11)).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle)
                        .help(tab.location.reference).accessibilityLabel(tab.location.reference)
                    Spacer(minLength: 0)
                    AIconButton("arrow.clockwise", help: "Refresh File") { viewer.refresh() }
                    AIconMenu(help: "File actions") {
                        Button("Keep Open") { viewer.keep() }.disabled(tab.pinned)
                        if viewer.canFind { Button("Find in Page") { viewer.findOpen = true } }
                        if viewer.canWrap {
                            Button(tab.wrap ? "Disable Wrap" : "Wrap Text") { viewer.updateTab { $0.wrap.toggle() } }
                        }
                        if let page = viewer.page, [.source, .text, .markdown].contains(page.kind) {
                            Text(page.interval)
                            if page.kind == .markdown, page.offset == 0, page.end == page.size {
                                Button(tab.rendered ? "Show Raw Markdown" : "Render Markdown") { viewer.selection = ""; viewer.updateTab { $0.rendered.toggle() } }
                            }
                        }
                        Button("Copy Path") { copyText(tab.location.reference) }
                        Button("Add Path to Composer") { store.addViewerPath() }.disabled(!store.viewerCanCompose)
                        Divider()
                        Button("Open in External App") { NSWorkspace.shared.open(URL(fileURLWithPath: tab.location.path)) }.disabled(!tab.location.local || viewer.page == nil)
                        Button("Reveal in Finder") { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: tab.location.path)]) }.disabled(!tab.location.local)
                        Button(viewer.workspace.maximized ? "Restore Split" : "Maximize File") { viewer.maximize() }
                        Button("Close File") { viewer.close() }
                    }
                }.padding(8)
                if !viewer.actionNotice.isEmpty {
                    Text(viewer.actionNotice).font(.appSystem(size: 11)).frame(maxWidth: .infinity, alignment: .leading).padding(8)
                }
                if viewer.findOpen, viewer.canFind {
                    HStack(spacing: 6) {
                        TextField(viewer.page?.kind == .pdf ? "Find in PDF" : "Find in Page", text: $viewer.query).textFieldStyle(.plain).focused($finding)
                            .accessibilityLabel(viewer.page?.kind == .pdf ? "Find in PDF" : "Find in loaded page")
                        Text(viewer.matchLabel).foregroundStyle(P.text3).fixedSize()
                        AIconButton("chevron.up", help: "Previous Match") { viewer.findStep -= 1 }
                        AIconButton("chevron.down", help: "Next Match") { viewer.findStep += 1 }
                        AIconButton("xmark", help: "Close Find") { viewer.findOpen = false }
                    }.padding(.horizontal, 8).padding(.vertical, 6).background(P.surface)
                }
                if !viewer.notice.isEmpty, viewer.page != nil {
                    Text(viewer.notice).font(.appSystem(size: 11)).foregroundStyle(P.text2)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(8).accessibilityLabel(viewer.notice)
                }
                if let page = viewer.page {
                    if page.size == 0 {
                        fallback("Empty file", detail: tab.location.reference)
                    } else if [.source, .text, .markdown].contains(page.kind) {
                        if page.kind == .markdown, page.size > LocalFileProvider.pageSize {
                            Text("Raw Markdown · rendered preview limited to 64 KiB").font(.appSystem(size: 10)).foregroundStyle(P.text3)
                        }
                        HStack(spacing: 4) {
                            AIconButton("chevron.left", help: "Previous Page") { viewer.movePage(-1) }.disabled(page.offset == 0)
                            AIconButton("chevron.right", help: "Next Page") { viewer.movePage(1) }.disabled(page.end >= page.size)
                            ViewThatFits(in: .horizontal) {
                                Text("\(page.offset)–\(page.end) / \(page.size) B · Select/copy: page").fixedSize()
                                Text("Select/copy: page").lineLimit(1).minimumScaleFactor(0.75)
                            }.font(.appSystem(size: 10)).foregroundStyle(P.text2).accessibilityLabel(page.interval).help(page.interval)
                            Spacer(minLength: 0)
                            Button("Go") { byteInput = String(page.offset); viewer.popoverOpen = true }
                                .popover(isPresented: $viewer.popoverOpen) {
                                    ViewerScope(content: VStack(alignment: .leading) {
                                        Text("Go to byte offset")
                                        Text(page.interval).font(.appSystem(size: 11))
                                        TextField("Byte offset", text: $byteInput).frame(width: 180)
                                        Button("Go") { if let value = Int64(byteInput), value >= 0, value < page.size { viewer.seek(value); viewer.popoverOpen = false } }
                                    }.padding(12).environment(store)).frame(width: 260, height: 180)
                                }

                        }.padding(.horizontal, 8).padding(.vertical, 4)
                        ViewerText(page: page, tab: tab, viewer: viewer, theme: ThemeState.shared.revision)
                    } else if page.kind == .image, let image = page.image {
                        VStack(spacing: 8) {
                            HStack {
                                Text(page.dimensions).font(.appSystem(size: 11))
                                Spacer()
                                Button("Fit") { imageScale = 1 }
                                Button("Zoom") { imageScale = imageScale >= 4 ? 1 : imageScale * 2 }
                            }.padding(8)
                            GeometryReader { geometry in
                                let fit = min(geometry.size.width / CGFloat(image.width), geometry.size.height / CGFloat(image.height))
                                ScrollView([.horizontal, .vertical]) {
                                    Image(decorative: image, scale: 1).resizable()
                                        .frame(width: CGFloat(image.width) * fit * imageScale, height: CGFloat(image.height) * fit * imageScale)
                                        .frame(minWidth: geometry.size.width, minHeight: geometry.size.height)
                                        .accessibilityLabel(tab.location.name + ", " + page.dimensions)
                                }
                            }
                        }
                    } else if page.kind == .pdf, page.pdf != nil {
                        HStack {
                            AIconButton("chevron.left", help: "Previous PDF Page") { viewer.pdfControl = ("previous", UUID()) }.disabled(viewer.pdfPosition <= 1)
                            Text("\(viewer.pdfPosition) / \(viewer.pdfPages)").fixedSize()
                            AIconButton("chevron.right", help: "Next PDF Page") { viewer.pdfControl = ("next", UUID()) }.disabled(viewer.pdfPosition >= viewer.pdfPages)
                            Spacer()
                            AIconButton("minus.magnifyingglass", help: "Zoom Out PDF") { viewer.pdfControl = ("out", UUID()) }
                            AIconButton("plus.magnifyingglass", help: "Zoom In PDF") { viewer.pdfControl = ("in", UUID()) }
                        }.font(.appSystem(size: 11)).padding(8)
                        ViewerPDF(page: page, viewer: viewer)
                    } else {
                        fallback(page.kind == .binary ? "Binary file" : "Preview exceeds media limits or is unsupported", detail: "\(page.size) bytes · Use File actions to open externally.")
                    }
                } else if viewer.loading {
                    fallback("Loading file…", detail: tab.location.reference)
                } else {
                    fallback(tab.location.local ? "File unavailable" : "Remote file unavailable", detail: viewer.notice + "\nUse File actions to copy the path or refresh.")
                }
            } else { fallback("No file open", detail: "Choose a file in Explorer.") }
        }
        .foregroundStyle(P.text).background(P.canvas).clipped()
        .font(.appSystem(size: 12))
        .onChange(of: viewer.findOpen) { _, open in finding = open }
        .onChange(of: viewer.active?.id) { _, _ in imageScale = 1; viewer.popoverOpen = false }
        .onDisappear { viewer.popoverOpen = false }
    }
    private func fallback(_ title: String, detail: String) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                Text(title).font(.appSystem(size: 16, weight: .semibold))
                Text(detail).foregroundStyle(P.text2).textSelection(.enabled)
            }.frame(maxWidth: .infinity, alignment: .leading).padding(20)
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

struct ViewerWorkspaceView<Session: View>: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    let session: Session
    var body: some View {
        @Bindable var viewer = store.viewer
        GeometryReader { geometry in
            let narrow = Self.compact(width: geometry.size.width, zoom: ZoomState.shared.scale, previous: viewer.compact)
            VStack(spacing: 0) {
                if !viewer.tabs.isEmpty {
                    HStack(spacing: 12) {
                        Button("Session") { viewer.showSession() }.fixedSize()
                        Button("Files (\(viewer.tabs.count))") { viewer.showFiles() }.fixedSize()
                        Spacer(minLength: 0)
                        if geometry.size.width >= 400 * ZoomState.shared.scale {
                            Text(store.displayTitle(term)).lineLimit(1).foregroundStyle(P.text3)
                            if let activity = store.unitForDisplay(term)?.activity { Text(activity).foregroundStyle(P.text3).lineLimit(1) }
                        } else {
                            AIconMenu(help: "Session details") {
                                Text(store.displayTitle(term))
                                if let activity = store.unitForDisplay(term)?.activity { Text(activity) }
                            }
                        }
                    }.buttonStyle(.plain).font(.appSystem(size: 11)).foregroundStyle(P.text).padding(8).background(P.surface)
                        .fixedSize(horizontal: false, vertical: true).layoutPriority(1)
                        .accessibilityIdentifier("viewer-session-switch")
                }
                if viewer.filesVisible, viewer.active != nil {
                    if narrow || viewer.workspace.maximized {
                        FileViewerPane(viewer: viewer)
                    } else {
                        HStack(spacing: 0) {
                            ViewerScope(content: session.environment(store), identifier: "airship-viewer-session").frame(width: (geometry.size.width - 1) / 2)
                            Divider()
                            FileViewerPane(viewer: viewer).frame(width: (geometry.size.width - 1) / 2)
                        }
                    }
                } else { session }
            }.frame(width: geometry.size.width, height: geometry.size.height, alignment: .top)
            .onChange(of: geometry.size.width, initial: true) { _, width in
                viewer.compact = Self.compact(width: width, zoom: ZoomState.shared.scale, previous: viewer.compact)
            }
            .onChange(of: ZoomState.shared.level) { _, _ in
                viewer.compact = Self.compact(width: geometry.size.width, zoom: ZoomState.shared.scale, previous: viewer.compact)
            }
        }
        .onAppear { store.activateViewer(term) }
        .onDisappear { if store.terminal?.id == term.id { store.viewer.suspend() } }
    }
    static func compact(width: CGFloat, zoom: CGFloat, previous: Bool) -> Bool { width < (previous ? 860 : 820) * zoom }
}
