import Foundation

struct TerminalGate: Equatable {
    enum State: Equatable { case attach, starting, reconnecting }

    static let minimumAge: Double = 4
    static let limit: Double = 10
    static let recheck: Double = 2
    static let dialogLimit: Double = 60

    var shown: Double
    var relaunched: Double?
    var reattached: Double?

    static func settled(_ activity: String?) -> Bool {
        guard let activity else { return false }
        return !["starting", "unknown"].contains(activity)
    }

    func observing(process: String, generation: Int, seenProcess: String, seenGeneration: Int, now: Double) -> TerminalGate {
        var next = self
        if process != seenProcess {
            next.relaunched = now
            next.reattached = nil
        } else if generation != seenGeneration {
            next.reattached = now
        }
        return next
    }

    func state(started: Double?, activity: String?, dialog: Bool = false, now: Double) -> State {
        if let reattached, now - reattached < Self.recheck { return .reconnecting }
        let base = relaunched ?? shown
        let origin = [started, relaunched].compactMap({ $0 }).max()
        if dialog, now - base < Self.dialogLimit, origin.map({ base - $0 < Self.limit }) ?? true { return .starting }
        guard now - base < Self.limit else { return .attach }
        let settled = Self.settled(activity)
        guard let origin else { return settled ? .attach : .starting }
        let age = now - origin
        if age >= Self.limit { return .attach }
        return settled && age >= Self.minimumAge ? .attach : .starting
    }
}
