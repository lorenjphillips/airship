import SwiftUI
import AppKit

struct ComposerAttachments: View {
    @Bindable var chat: ChatSession
    var support: AttachmentSupport?
    var body: some View {
        if chat.preparingAttachments {
            HStack(spacing: Space.x6) {
                ProgressView().controlSize(.small)
                Text("Preparing attachments…").textStyle(.caption).foregroundStyle(P.text2)
            }.padding(.top, Space.x8)
        }
        let unsupported = chat.draftAttachments.filter { $0.isUnsupported(by: support) }
        if !unsupported.isEmpty {
            Text("Remove unsupported attachments to send: " + unsupported.map(\.name).joined(separator: ", "))
                .textStyle(.caption).foregroundStyle(P.badFg).padding(.horizontal, Space.x8).padding(.top, Space.x8)
        }
        if !chat.draftAttachments.isEmpty {
            ScrollView(.horizontal) {
                HStack(spacing: 4) {
                    ForEach(chat.draftAttachments) { item in
                        DraftAttachmentChip(item: item, busy: chat.sending,
                                            unsupported: item.isUnsupported(by: support)) { start, end in
                            guard let index = chat.draftAttachments.firstIndex(where: { $0.id == item.id }) else { return }
                            chat.draftAttachments[index].lineStart = start; chat.draftAttachments[index].lineEnd = end
                        } remove: {
                            chat.draftAttachments.removeAll { $0.id == item.id }
                            chat.attachmentFailure = nil
                        }
                    }
                }.padding(2)
            }.frame(height: 32).padding(.horizontal, 10).padding(.top, 6)
        }
    }
}

private struct DraftAttachmentChip: View {
    let item: DraftAttachment
    let busy: Bool
    let unsupported: Bool
    let setRange: (Int?, Int?) -> Void
    let remove: () -> Void
    @State private var rangeOpen = false
    @State private var range = ""
    private var validRange: [Int]? {
        let tokens = range.split(separator: ":", omittingEmptySubsequences: false)
        guard tokens.count == 2, let start = Int(tokens[0]), let end = Int(tokens[1]), start > 0, end >= start else { return nil }
        return [start, end]
    }
    var body: some View {
        HStack(spacing: 4) {
            if let data = item.thumbnail, let image = NSImage(data: data) {
                Image(nsImage: image).resizable().scaledToFill().frame(width: 20, height: 20).clipShape(RoundedRectangle(cornerRadius: 3)).accessibilityHidden(true)
            }
            if item.kind == "image" || item.path.lowercased().hasSuffix(".pdf") {
                Text(item.name).textStyle(.captionMedium).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle).frame(maxWidth: 160).help(item.path)
            } else {
                Button { range = item.lines; rangeOpen = true } label: {
                    Text(item.name + (item.lines.isEmpty ? "" : " · \(item.lines)"))
                        .textStyle(.captionMedium).lineLimit(1).truncationMode(.middle).frame(maxWidth: 160)
                }.buttonStyle(AChatToolStyle()).disabled(busy).help(item.path + " · Choose a line range")
                    .accessibilityLabel("Choose lines in \(item.name)")
            }
            Text(item.descriptor.sizeLabel).textStyle(.caption).foregroundStyle(P.text3).fixedSize()
            if unsupported || busy {
                if busy { ProgressView().controlSize(.mini).frame(width: 12, height: 12) }
                Text(unsupported ? "Unsupported" : "Uploading…")
                    .textStyle(.caption).foregroundStyle(unsupported ? P.badFg : P.text3).fixedSize()
            }
            AIconButton(.close, size: .sm, help: "Remove \(item.name)") { remove() }.disabled(busy)
        }.padding(.leading, Space.x6).frame(minHeight: Space.scaled(24))
        .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous)).stroked(P.border, radius: Radius.r2)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(item.kind) attachment, \(item.name), \(item.descriptor.sizeLabel)\(unsupported ? ", unsupported runtime" : "")")
        .popover(isPresented: $rangeOpen) {
            VStack(alignment: .leading, spacing: 8) {
                Text("Lines in \(item.name)").textStyle(.heading).lineLimit(1)
                AField("Range", text: $range, placeholder: "10:30 (inclusive)")
                HStack {
                    AButton("Whole file", kind: .quiet, size: .sm) { setRange(nil, nil); rangeOpen = false }
                    AButton("Use range", kind: .secondary, size: .sm) {
                        if let pair = validRange { setRange(pair[0], pair[1]); rangeOpen = false }
                    }.disabled(validRange == nil)
                }
            }.padding(12).frame(width: 260)
        }
    }
}

struct SentAttachments: View {
    let items: [ChatAttachment]
    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 4) { ForEach(Array(items.enumerated()), id: \.offset) { _, item in chip(item) } }
            Text("\(items.count) attachments · " + items.compactMap(\.name).joined(separator: ", "))
                .textStyle(.caption).foregroundStyle(P.text2).lineLimit(1)
                .help(items.map(\.chipHelp).joined(separator: "\n"))
        }.accessibilityLabel(items.map { "\($0.name ?? "File"), \($0.sizeLabel)" }.joined(separator: "; "))
    }
    private func chip(_ item: ChatAttachment) -> some View {
        HStack(spacing: 4) {
            Image(systemName: item.kind == "image" ? "photo" : "doc").accessibilityHidden(true)
            Text(item.name ?? "Attachment").lineLimit(1).truncationMode(.middle)
            Text(item.sizeLabel).foregroundStyle(P.text3)
        }.textStyle(.caption).foregroundStyle(P.text2).padding(.horizontal, Space.x8).frame(height: Space.scaled(24))
            .background(P.canvas, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous)).stroked(P.border, radius: Radius.r2)
            .help(item.chipHelp)
            .contextMenu {
                if let path = item.copyablePath {
                    Button("Copy host path") { copyText(path) }
                }
            }
    }
}

struct QueueAttachments: View {
    let items: [ChatAttachment]
    @State private var open = false
    var body: some View {
        AButton("\(items.count) attached", kind: .quiet, size: .sm, help: items.compactMap(\.name).joined(separator: ", ")) { open.toggle() }
            .accessibilityLabel("Show \(items.count) queued attachments")
            .popover(isPresented: $open) {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(items.enumerated()), id: \.offset) { _, item in SentAttachments(items: [item]) }
                }.padding(8).frame(maxWidth: 300)
            }
    }
}
