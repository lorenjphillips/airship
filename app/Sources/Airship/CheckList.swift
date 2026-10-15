import SwiftUI
import AppKit

enum CheckGrouping {
    static let order = ["fail", "wait", "warn", "info", "pass"]
    static func sorted(_ checks: [Check]) -> [Check] {
        checks.enumerated().sorted {
            let a = order.firstIndex(of: $0.element.grade) ?? 3, b = order.firstIndex(of: $1.element.grade) ?? 3
            return a == b ? $0.offset < $1.offset : a < b
        }.map(\.element)
    }
}

func copyText(_ text: String) { NSPasteboard.general.clearContents(); NSPasteboard.general.setString(text, forType: .string) }

/// `CheckList(checks:)` (system.md §3.17): rows with a `CheckMark`, heading, detail and remedy; the command as a
/// `mono` chip with "Copy fix ⇧⌘C". Grouped fail → wait → warn → info; passes collapse into "N passed".
struct CheckList: View {
    let checks: [Check]
    @State private var passedOpen = false

    var body: some View {
        let open = CheckGrouping.sorted(checks.filter { $0.grade != "pass" })
        let passed = checks.filter { $0.grade == "pass" }
        VStack(alignment: .leading, spacing: Space.x4) {
            if checks.isEmpty {
                Text("No checks").textStyle(.small).foregroundStyle(P.text3)
            } else if open.isEmpty {
                HStack(spacing: Space.x8) { CheckMark("pass"); Text("All \(passed.count) \(passed.count == 1 ? "check" : "checks") passed").textStyle(.small).foregroundStyle(P.okFg) }
                    .frame(minHeight: 28)
            } else {
                ForEach(Array(open.enumerated()), id: \.offset) { _, check in CheckRow(check: check) }
                if !passed.isEmpty {
                    ADisclosure("\(passed.count) passed", inset: 0, isExpanded: $passedOpen) {
                        ForEach(Array(passed.enumerated()), id: \.offset) { _, check in CheckRow(check: check) }
                    }
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(open.count) open checks, \(passed.count) passed")
    }
}

/// One check: 28 h minimum, mark at x = 0, `small` heading in `text`, detail and remedy in `small` `text2`.
struct CheckRow: View {
    let check: Check
    var body: some View {
        HStack(alignment: .top, spacing: Space.x8) {
            CheckMark(check.grade).padding(.top, Space.x2)
            VStack(alignment: .leading, spacing: Space.x2) {
                Text(Fmt.clean(check.heading)).textStyle(.small).foregroundStyle(P.text).fixedSize(horizontal: false, vertical: true)
                if let detail = check.detail, !detail.isEmpty { Text(Fmt.clean(detail)).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true) }
                if let remedy = check.remedy, !remedy.isEmpty, check.grade != "pass" { Text(Fmt.clean(remedy)).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).textSelection(.enabled) }
                if let argv = check.command, !argv.isEmpty, check.grade != "pass" {
                    let command = Shell.join(argv)
                    HStack(spacing: Space.x8) {
                        Text(command).textStyle(.monoCaption).foregroundStyle(P.text).lineLimit(1).truncationMode(.middle)
                            .padding(.horizontal, Space.x6).frame(height: 18)
                            .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r1, style: .continuous))
                            .textSelection(.enabled)
                        AButton("Copy fix", kind: .quiet, size: .sm, key: KeyCap.copyCommand, help: "Copy fix") { copyText(command) }
                            .chord(KeyCap.copyCommand)
                    }.padding(.top, Space.x2)
                }
            }
            Spacer(minLength: 0)
        }
        .frame(minHeight: 28, alignment: .top)
        .padding(.vertical, Space.x2)
        .accessibilityElement(children: .combine)
    }
}
