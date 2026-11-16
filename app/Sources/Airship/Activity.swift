import SwiftUI

enum Activity: String, CaseIterable, Identifiable {
    case needsYou = "needs_you", asked, starting, working, refreshing, moving, idle, running, shell, done, failed, stopped, unknown
    var id: String { rawValue }

    var title: String {
        switch self {
        case .needsYou: return "Needs you"
        case .asked: return "Asked a question"
        case .starting: return "Starting"
        case .working: return "Working"
        case .refreshing: return "Refreshing context"
        case .moving: return "Moving"
        case .idle: return "Idle"
        case .running: return "Running"
        case .shell: return "Shell"
        case .done: return "Finished"
        case .failed: return "Failed"
        case .stopped: return "Stopped"
        case .unknown: return "Unknown"
        }
    }

    var meaning: String {
        switch self {
        case .needsYou: return "Blocked on you: a permission or question dialog, or an open decision"
        case .asked: return "Turn ended on a question; a guess from its last message, not a dialog"
        case .starting: return "Launching; not ready for messages yet"
        case .working: return "Mid-turn: the agent is thinking or running tools"
        case .refreshing: return "Writing a handoff or clearing context; resumes by itself"
        case .moving: return "Moving to another host; this row is the old copy"
        case .idle: return "Turn finished; waiting for its next instruction"
        case .running: return "A program that isn't an agent (server, script)"
        case .shell: return "A bare shell; no agent running"
        case .done: return "Lane exited cleanly"
        case .failed: return "Exited with an error"
        case .stopped: return "Process has exited; restart resumes it"
        case .unknown: return "Nothing readable on its screen right now"
        }
    }

    var color: Color {
        switch self {
        case .needsYou, .failed: return P.badDot
        case .asked: return P.warnDot
        case .working, .starting, .refreshing, .running: return P.accent
        case .idle, .done: return P.okDot
        case .moving, .shell, .stopped, .unknown: return P.text3
        }
    }

    var flagged: Bool { self == .needsYou || self == .asked }
}

struct ActivityInfo {
    var activity: Activity
    var reason: String = ""
    var since: Double?
    var runtime: String?
    var staleNote: String?

    init(activity: Activity, reason: String = "", since: Double? = nil, runtime: String? = nil, staleNote: String? = nil) {
        self.activity = activity; self.reason = reason; self.since = since; self.runtime = runtime; self.staleNote = staleNote
    }

    init(_ raw: String?, reason: String?, since: Double?, runtime: String? = nil, staleNote: String? = nil) {
        self.init(activity: raw.flatMap(Activity.init(rawValue:)) ?? .unknown, reason: reason ?? "",
                  since: since, runtime: runtime, staleNote: staleNote)
    }

    var tooltip: String {
        let who = runtime.map { $0 == "codex" ? "Codex · " : $0 == "claude" ? "Claude · " : "" } ?? ""
        let age = Fmt.elapsed(since: since)
        let r = reason.isEmpty ? "" : " — \(reason)"
        let head: String
        switch activity {
        case .working: head = "Working" + (age.isEmpty ? "" : " · \(age) into this turn") + r
        case .asked: head = "Asked a question" + (age.isEmpty ? "" : " · \(age) ago") + (reason.isEmpty ? "" : "\n“\(reason)”")
        case .idle: head = "Idle" + (age.isEmpty ? "" : " · \(age)") + r
        default: head = activity.title + r
        }
        var lines = [who + head, activity.meaning]
        if let staleNote { lines.insert(staleNote, at: 0) }
        return lines.joined(separator: "\n")
    }
}

struct StatusGlyph: View {
    let info: ActivityInfo
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    private var working: Bool { info.staleNote == nil && [.working, .starting, .refreshing].contains(info.activity) }

    var body: some View {
        Group {
            if working && !reduceMotion && !Motion.reduced {
                PulseDot(color: NSColor(info.activity.color))
            } else {
                Circle().fill(info.activity.color).opacity(info.staleNote != nil ? 0.45 : 1)
            }
        }
        .frame(width: 6, height: 6)
        .frame(width: 16, height: 16)
        .contentShape(Rectangle())
        .help(info.tooltip)
        .accessibilityLabel(info.tooltip)
    }
}

private struct PulseDot: NSViewRepresentable {
    let color: NSColor

    final class Dot: NSView {
        var color: NSColor = .clear { didSet { needsDisplay = true } }
        override func draw(_ dirtyRect: NSRect) { color.setFill(); NSBezierPath(ovalIn: bounds).fill() }
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            guard window != nil, let layer, layer.animation(forKey: "pulse") == nil else { return }
            let a = CABasicAnimation(keyPath: "opacity")
            a.fromValue = 1; a.toValue = 0.5; a.duration = 1.6
            a.autoreverses = true; a.repeatCount = .infinity
            a.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            a.isRemovedOnCompletion = false
            layer.add(a, forKey: "pulse")
        }
    }

    func makeNSView(context: Context) -> Dot {
        let v = Dot()
        v.wantsLayer = true
        return v
    }
    func updateNSView(_ v: Dot, context: Context) { v.color = color }
}

enum Fmt {
    static func tokens(_ n: Int) -> String {
        if n >= 1_000_000, n % 100_000 == 0 { return n % 1_000_000 == 0 ? "\(n / 1_000_000)M" : String(format: "%.1fM", Double(n) / 1e6) }
        return n >= 1000 ? "\(Int((Double(n) / 1000).rounded()))K" : "\(n)"
    }

    static func elapsed(since t: Double?, now: Date = Date()) -> String {
        guard let t else { return "" }
        let seconds = max(0, now.timeIntervalSince1970 - (t > 100_000_000_000 ? t / 1000 : t))
        guard seconds.isFinite, seconds < Double(Int.max) else { return "unknown" }
        let s = Int(seconds)
        if s < 60 { return "\(s)s" }
        let m = s / 60
        if m < 60 { return "\(m)m" }
        let h = m / 60
        if h < 24 { return m % 60 == 0 ? "\(h)h" : "\(h)h \(m % 60)m" }
        return "\(h / 24)d"
    }

    static func clock(_ t: Double?) -> String {
        guard let t, t.isFinite, abs(t) < 253402300800 else { return "" }
        let f = DateFormatter()
        f.dateFormat = "HH:mm"
        return f.string(from: Date(timeIntervalSince1970: t))
    }

    static func humanize(_ key: String) -> String {
        let leaf = key.split(separator: ".").last.map(String.init) ?? key
        let words = leaf.replacingOccurrences(of: "_", with: " ").replacingOccurrences(of: "-", with: " ").trimmingCharacters(in: .whitespaces)
        guard let first = words.first else { return key }
        return String(first).uppercased() + words.dropFirst()
    }

    static func clean(_ s: String) -> String {
        var out = s
        for (pattern, replacement) in [("\\bTrue\\b", "yes"), ("\\bFalse\\b", "no"), ("\\bNone\\b", "—"), ("\\((\\d+), (\\d+)\\)", "$1.$2")] {
            out = out.replacingOccurrences(of: pattern, with: replacement, options: .regularExpression)
        }
        return out
    }
}
