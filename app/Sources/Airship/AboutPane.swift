import SwiftUI
import AppKit

// MARK: About

/// Settings → About (§4.2, §6.10): the stacked lockup (`BrandLockup`, mark 48 pt over the drawn wordmark),
/// versions, "Built by Marker.", and the licence texts in a `wide` sheet.
struct AboutPane: View {
    @State private var document: AboutDocument?
    var body: some View {
        let version = AppIdentity.version() ?? "Development"
        let cliVersion = AppIdentity.bundledCLIVersion() ?? "—"
        VStack(alignment: .leading, spacing: Space.x16) {
            VStack(alignment: .leading, spacing: Space.x4) {
                BrandLockup(unit: 48 / 26, stacked: true).padding(.bottom, Space.x12)
                Text("Airship \(version) · CLI \(cliVersion)").textStyle(.small).foregroundStyle(P.text2)
                Text("Built by Marker.").textStyle(.caption).foregroundStyle(P.text3)
            }
            HStack(spacing: Space.x16) {
                ForEach(AboutDocument.allCases) { doc in AButton(doc.title, kind: .link, help: "Read \(doc.title.lowercased())") { document = doc } }
            }
        }
        .sheet(item: $document) { AboutTextSheet(document: $0) }
    }
}

enum AboutDocument: String, CaseIterable, Identifiable {
    case licenses = "Terminal-Licenses", notices = "THIRD_PARTY_NOTICES"
    var id: String { rawValue }
    var title: String { self == .licenses ? "Licenses" : "Third-party notices" }
    var text: String {
        (Bundle.main.url(forResource: rawValue, withExtension: "txt").flatMap { try? String(contentsOf: $0, encoding: .utf8) }) ?? "See app/Resources/\(rawValue).txt"
    }
}

private struct AboutTextSheet: View {
    @Environment(\.dismiss) var dismiss
    let document: AboutDocument
    var body: some View {
        ASheet(document.title, width: .wide, onCancel: { dismiss() }) {
            Text(document.text).textStyle(.monoCaption).foregroundStyle(P.text).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
        } footer: {
            Spacer(minLength: Space.x8)
            AButton("Close", kind: .secondary, key: "⎋") { dismiss() }.keyboardShortcut(.cancelAction)
        }
    }
}
