import Foundation

extension ChatAttachment {
    var copyablePath: String? {
        guard let host_path, !host_path.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        return host_path
    }
    var sizeLabel: String {
        guard let size else { return "Unknown size" }
        return ByteCountFormatter.string(fromByteCount: Int64(size), countStyle: .file)
    }
    var chipHelp: String {
        if let copyablePath { return copyablePath }
        return "\(name ?? (kind == "image" ? "Image" : "Attachment")) · \(sizeLabel)"
    }
}
