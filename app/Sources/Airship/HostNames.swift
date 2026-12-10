import Foundation

struct HostRenameFailure: Equatable {
    let message: String
    let hint: String?
    let command: String
}

enum HostNames {
    static let limit = 32

    static func display(_ id: String, inventory: String?, frame: String?) -> String {
        [inventory, frame].compactMap { $0?.trimmingCharacters(in: .whitespacesAndNewlines) }.first { !$0.isEmpty } ?? id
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
            return HostRenameFailure(message: "Machine names are changed on the controller", hint: "Run this command on the controller machine. The new name appears here once it syncs.", command: command)
        }
        return HostRenameFailure(message: envelope.error?.message ?? "Could not rename \(id)", hint: envelope.error?.hint, command: command)
    }
}
