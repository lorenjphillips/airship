import SwiftUI

struct ConnectionStatus: View {
    @Environment(AirshipStore.self) private var store
    var host: String?

    private var local: Bool { host == nil || host == store.localConnectionHost }
    private var error: BriefError? { host.flatMap { store.frames[$0]?.error } }
    private var name: String { host.map(store.label) ?? "This Mac" }
    private var unavailable: Bool { (local ? !store.feedUp : host.map { store.isStale($0) } ?? false) || error != nil }

    var body: some View {
        if unavailable {
            VStack(alignment: .leading, spacing: Space.x8) {
                HStack(spacing: Space.x8) {
                    if local && [.starting, .connecting, .reconnecting].contains(store.connection) {
                        ASpinner(size: 12, color: P.text3)
                    }
                    Text(name + " · " + (local ? store.connection.title : error == nil ? "Reconnecting…" : "Unavailable"))
                        .textStyle(.small).foregroundStyle(P.text2)
                    Spacer(minLength: 0)
                    AButton(local ? "Reconnect" : "Recheck", kind: .quiet, size: .sm) { store.recoverConnection(host) }
                }
                if local, let failure = store.connectionFailure {
                    ErrorBlock(message: failure.error?.message ?? "Connection unavailable", hint: CLIArgs.connectionFailure(failure) ? "Choose Reconnect to start the service again. If it keeps failing, run the command below to see why." : failure.error?.hint,
                               command: "airship " + Shell.join(CLIArgs.full(store.connectionCommand, host: nil)), maxDetailHeight: 80)
                } else if let error {
                    ErrorBlock(message: error.message ?? "Machine unavailable", hint: error.hint,
                               command: "airship " + Shell.join(CLIArgs.full(["status"], host: host)), maxDetailHeight: 80)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(Space.x12).background(P.surface).hairline(.bottom)
        }
    }
}
