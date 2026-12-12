import AirshipMobileCore
import SwiftUI
import UIKit

enum MobilePalette {
    static let canvas = pair(0xFFFFFF, 0x0E0F12)
    static let sidebar = pair(0xF7F7F8, 0x14151A)
    static let surface = pair(0xFFFFFF, 0x18191D)
    static let inset = pair(0xF1F1F4, 0x1E1F24)
    static let text = pair(0x17171B, 0xEDEEF1)
    static let secondary = pair(0x5E5E68, 0x9EA1AA)
    static let accent = pair(0x4A58D8, 0x7C88F4)
    static let onAccent = pair(0xFFFFFF, 0x0E0F12)
    static let warning = pair(0x9A5A05, 0xE8B45A)
    static let warningSoft = pair(0xFBF1DF, 0x2D2412)
    static let bad = pair(0xC42D2D, 0xF27A77)
    static let good = pair(0x1C7A47, 0x5FD08A)

    private static func pair(_ light: UInt, _ dark: UInt) -> Color {
        Color(uiColor: UIColor { traits in
            let hex = traits.userInterfaceStyle == .dark ? dark : light
            return UIColor(red: Double((hex >> 16) & 255) / 255,
                           green: Double((hex >> 8) & 255) / 255,
                           blue: Double(hex & 255) / 255, alpha: 1)
        })
    }
}

struct AirshipLockup: View {
    var body: some View {
        let unit: CGFloat = 1.2
        let bounds = BrandMark.bounds()
        HStack(alignment: .center, spacing: 5.2 * unit) {
            BrandMarkShape(tight: true).fill(MobilePalette.text)
                .frame(width: 16 * bounds.width / bounds.height * unit, height: 16 * unit)
            BrandWordmarkShape().fill(MobilePalette.text)
                .frame(width: BrandWordmark.size.width * unit, height: BrandWordmark.size.height * unit)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("airship")
    }
}

struct BusyLabel: View {
    let text: String
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    var body: some View {
        HStack(spacing: 8) {
            if !reduceMotion { ProgressView().accessibilityHidden(true) }
            Text(text)
        }
        .accessibilityElement(children: .combine)
    }
}

struct IssueView: View {
    let issue: MobileError
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(issue.message).font(.headline).foregroundStyle(MobilePalette.bad)
            if let hint = issue.hint { Text(hint).font(.subheadline).foregroundStyle(MobilePalette.secondary).textSelection(.enabled) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}

struct PermissionLabel: View {
    let permissions: Permissions?
    var body: some View {
        Text(permissions?.displayName ?? "Permissions unknown")
            .font(.caption)
            .foregroundStyle(permissions?.mode == "unattended" ? MobilePalette.warning : MobilePalette.secondary)
            .padding(.horizontal, 8).padding(.vertical, 4)
            .background(permissions?.mode == "unattended" ? MobilePalette.warningSoft : MobilePalette.inset, in: Capsule())
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityLabel("Permissions: \(permissions?.displayName ?? "unknown")")
    }
}

struct ActivityLabel: View {
    let unit: UnitStatus
    private var colour: Color {
        switch unit.activity {
        case "needs_you", "failed": return MobilePalette.bad
        case "asked": return MobilePalette.warning
        case "working", "running", "starting", "refreshing": return MobilePalette.accent
        case "idle", "done": return MobilePalette.good
        default: return MobilePalette.secondary
        }
    }
    var body: some View {
        HStack(spacing: 6) {
            Circle().fill(colour).frame(width: 7, height: 7).accessibilityHidden(true)
            Text(unit.activityLabel).font(.caption).foregroundStyle(colour)
        }
        .accessibilityElement(children: .combine)
    }
}

@MainActor
struct ConnectionBanner: View {
    let store: MobileStore
    var body: some View {
        HStack(alignment: .center, spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(store.phase.label).font(.subheadline.weight(.semibold))
                if let updated = store.lastUpdated {
                    (Text("Last update ") + Text(updated, style: .relative)).font(.caption).monospacedDigit()
                }
            }
            Spacer(minLength: 8)
            if store.phase == .offline {
                Button("Refresh") { Task { await store.refresh() } }
                    .disabled(store.isRefreshing)
                    .frame(minHeight: 44)
            }
        }
        .foregroundStyle(MobilePalette.warning)
        .padding(.horizontal, 16).padding(.vertical, 4)
        .background(MobilePalette.warningSoft)
        .accessibilityElement(children: .contain)
    }
}

@MainActor
struct WriteFeedback: View {
    let store: MobileStore
    let key: WriteKey
    private var updatingQueue: Bool {
        if case .queue = key { return true }
        return false
    }
    var body: some View {
        if let state = store.writeStates[key] {
            switch state {
            case .sending: BusyLabel(text: updatingQueue ? "Updating queue…" : "Sending…").font(.subheadline)
            case .succeeded(let message): Text(message).font(.subheadline).foregroundStyle(MobilePalette.good)
            case .failed(let issue): IssueView(issue: issue)
            case .uncertain(let issue):
                VStack(alignment: .leading, spacing: 8) {
                    IssueView(issue: issue)
                    Button("I’ve checked") { store.acknowledgeUncertain(key) }
                        .frame(minHeight: 44)
                        .accessibilityHint(updatingQueue ? "Allows another queue change after review." : "Allows another explicit send after you have checked the previous delivery.")
                }
            }
        }
    }
}

struct ConnectionButton: View {
    let action: () -> Void
    var body: some View {
        Button("Connection", systemImage: "link", action: action)
            .labelStyle(.iconOnly)
            .frame(minWidth: 44, minHeight: 44)
    }
}
