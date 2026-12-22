import Foundation

struct HostRenameFailure: Equatable {
    let message: String
    let hint: String?
    let command: String
}

enum HostNames {
    static let limit = 32

    static func display(_ id: String, inventory: String?, frame: String?, fresh: Bool) -> String {
        (fresh ? [frame, inventory] : [inventory, frame]).compactMap { $0?.trimmingCharacters(in: .whitespacesAndNewlines) }.first { !$0.isEmpty } ?? id
    }

    static func qualified(_ id: String, label: String) -> String { label == id ? id : "\(label) · \(id)" }

    static func label(_ id: String, typed: String) -> String {
        let name = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        return name == id ? "" : name
    }

    static func problem(_ typed: String) -> String? {
        typed.trimmingCharacters(in: .whitespacesAndNewlines).count > limit ? "Use \(limit) characters or fewer" : nil
    }

    static func arguments(_ id: String, typed: String) -> [String] { ["host", "set", id, "--label", label(id, typed: typed)] }

    static func failure(_ envelope: Envelope, id: String, typed: String) -> HostRenameFailure {
        let command = "airship " + Shell.join(arguments(id, typed: typed))
        if envelope.code == "not_controller" {
            return HostRenameFailure(message: "Machine names are changed on the controller", hint: "Run this command on the controller machine. The new name shows here as soon as the machine reports it.", command: command)
        }
        return HostRenameFailure(message: envelope.error?.message ?? "Could not rename \(id)", hint: envelope.error?.hint, command: command)
    }
}

struct HostLabelWatch {
    private var asked: [String: String] = [:]

    mutating func stale(_ id: String, frame: String?, inventory: String?) -> Bool {
        guard let frame else { return false }
        let reported = HostNames.display(id, inventory: nil, frame: frame, fresh: true)
        guard reported != HostNames.display(id, inventory: inventory, frame: nil, fresh: false) else { asked[id] = nil; return false }
        guard asked[id] != reported else { return false }
        asked[id] = reported
        return true
    }

    mutating func forget(_ id: String) { asked[id] = nil }
}

struct InventoryWatch {
    private var labels = HostLabelWatch()
    private var modes = HostLabelWatch()
    static let floor: TimeInterval = 30
    var readAt = Date.distantPast

    mutating func due(now: Date = Date()) -> Bool {
        guard now.timeIntervalSince(readAt) >= Self.floor else { return false }
        readAt = now
        return true
    }

    mutating func stale(_ id: String, frame: HostStatus, inventory: InventoryHost?) -> Bool {
        let label = labels.stale(id, frame: frame.label, inventory: inventory?.label)
        let mode = modes.stale(id, frame: frame.permissions?.mode, inventory: inventory?.permissions?.mode)
        return label || mode
    }

    mutating func forget(_ id: String) { labels.forget(id); modes.forget(id) }
}
