import SwiftUI

struct AccountAction: Identifiable {
    let group: AccountMachines
    var signOut = false
    let id = UUID()
}

struct AccountMarkers: View {
    let group: AccountMachines
    @Environment(AirshipStore.self) private var store

    var body: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: Space.scaled(138)), alignment: .leading)], alignment: .leading, spacing: Space.x4) {
            ForEach(group.rows) { row in
                let different = group.different(row)
                let state = different ? "Different account" : row.marker
                let label = store.label(row.id)
                AChip(label + " · " + state, tone: different ? .bad : row.tone, hint: ([label, state] + [row.email].compactMap { $0 }).joined(separator: " · "), flexible: true)
            }
        }
    }
}

struct AccountMachinesSheet: View {
    @Environment(AirshipStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    let action: AccountAction
    @State var confirmed = false
    @State private var checking = false
    @State private var refusal: Envelope?
    private var group: AccountMachines { action.group }
    private var confirming: Bool { action.signOut && !confirmed }

    var body: some View {
        ScrollViewReader { proxy in
            sheet.onChange(of: group.current?.id, initial: true) { _, id in
                guard !action.signOut, let id else { return }
                proxy.scrollTo(id, anchor: .top)
                group.present()
            }
        }
        .onChange(of: group.done, initial: true) { _, done in if !action.signOut && done { dismiss() } }
    }

    private var sheet: some View {
        ASheet(action.signOut ? "Sign out everywhere" : "Sign in on every machine", width: .wide, onCancel: { dismiss() }) {
            Text(RuntimeName.label(group.runtime) + " · " + group.name).textStyle(.bodyMedium)
            if confirming {
                Text("Running threads on this account will stop working. Sign out on these machines?").textStyle(.body).foregroundStyle(P.text2)
                ForEach(group.rows) { row in Text(store.label(row.id)).textStyle(.bodyMedium) }
                if !store.mock, group.hosts != store.accountHosts {
                    Text("The machine list changed. Close this sheet and check the new list before signing out.").textStyle(.small).foregroundStyle(P.warnFg)
                } else if let refusal {
                    ErrorBlock(message: refusal.error?.message ?? "Could not check the machine list", hint: refusal.error?.hint, command: "airship host ls")
                }
            } else {
                ForEach(group.rows) { row in
                    VStack(alignment: .leading, spacing: Space.x8) {
                        Hairline()
                        HStack(spacing: Space.x8) {
                            Text(store.label(row.id)).textStyle(.bodyMedium)
                            if !action.signOut, let email = row.email { Text(email).textStyle(.small).foregroundStyle(P.text2).textSelection(.enabled) }
                            Spacer()
                            if !action.signOut {
                                if group.different(row) { AChip("Different account", tone: .bad) }
                                else { AChip(row.marker, tone: row.tone) }
                            }
                        }
                        if action.signOut { signOut(row) } else { signIn(row) }
                    }.id(row.id)
                }
            }
        } footer: {
            if confirming {
                ASheetActions(primary: "Sign out everywhere", primaryKind: .destructive, disabled: checking || group.working || group.hosts != store.accountHosts && !store.mock, onCancel: { dismiss() }) {
                    checking = true
                    Task {
                        refusal = await store.confirmSignOut(group)
                        checking = false
                        if refusal == nil { confirmed = true; logout() }
                    }
                }
            } else {
                Spacer()
                AButton("Close", kind: .secondary) { dismiss() }
            }
        }
    }

    @ViewBuilder private func signIn(_ row: AccountMachine) -> some View {
        let retry: () -> Void = { Task { await group.retry(row) } }
        if row.pending { ASpinner() }
        else if let error = row.error, error != row.model.failure || error.needsUpdate || error.needsTerminal || row.offline {
            problem(error, command: group.command(row), host: row.id, retry: retry)
            if error.needsTerminal {
                AButton("Use terminal instead", kind: .secondary, size: .sm, help: "Sign in from a managed terminal") { dismiss(); store.startSignIn(row.model, terminal: true) }
            }
        } else if row.model.phase != .idle {
            SignInFlow(model: row.model, current: group.current === row, retry: retry)
        } else if group.different(row) {
            AButton("Sign in with another account", kind: .secondary, size: .sm, action: retry)
        } else if !row.signedIn {
            if row.model.snapshot?.state == "not_installed" {
                Text("Install " + RuntimeName.label(group.runtime) + " on this machine, then retry.").textStyle(.small).foregroundStyle(P.text2)
            }
            AButton("Retry", kind: .secondary, size: .sm, action: retry)
        }
    }

    @ViewBuilder private func signOut(_ row: AccountMachine) -> some View {
        if let result = row.signOutResult {
            if result.succeeded, result.data?["state"]?.string == "signed_out" { AChip("Signed out", tone: .ok) }
            else {
                problem(result, command: result.notSent || result.code == "sign_out_failed" ? group.logout : group.status, host: row.id, retry: nil)
                if result.code == "busy" {
                    AButton("Sign out anyway", kind: .destructive, size: .sm) { logout(force: row) }.disabled(group.signingOut)
                }
            }
        } else { ASpinner() }
    }

    private func problem(_ result: Envelope, command: [String], host: String, retry: (() -> Void)?) -> some View {
        ErrorBlock(message: result.needsUpdate ? "Airship needs an update on " + store.label(host) : result.needsTerminal ? RuntimeName.label(group.runtime) + " needs a terminal sign-in on " + store.label(host) : result.error?.message ?? "Sign-out could not be verified",
                   hint: result.needsUpdate ? "Update the service on this machine, then try again." : result.needsTerminal ? "Finish the sign-in in a terminal, then retry here." : result.error?.hint ?? "Check this machine’s account status before trying again.",
                   command: "airship " + Shell.join(command + ["--host", host]), retry: retry, retryLabel: "Retry")
    }

    private func logout(force row: AccountMachine? = nil) {
        Task {
            await group.signOut(force: row)
            if !store.mock { store.refreshLaunchCatalog(force: true) }
        }
    }
}

@MainActor extension AccountMachines {
    static func preview(_ phase: String, store: AirshipStore) -> AccountMachines {
        let runtime = ["manual", "different"].contains(phase) ? "claude" : "codex"
        let group = AccountMachines(store: store, runtime: runtime, name: "work", hosts: ["studio", "box-a", "box-b", "box-c"])
        guard store.mock, let url = store.fixtures?.appendingPathComponent("account-machines.json"),
              let data = try? Data(contentsOf: url), let fixtures = try? JSONDecoder().decode([String: Envelope].self, from: data),
              let fixture = fixtures[phase] else { return group }
        for row in group.rows {
            let result = AccountFanout.response(fixture, host: row.id)
            if phase == "results" { group.record(result, row) }
            else {
                row.model.snapshot = result.data(as: RuntimeSignInState.self)
                row.missed = result.succeeded ? nil : (Date(), result)
            }
        }
        return group
    }
}

extension PreviewWindow {
    static let machineScreens: [Screen] = ["markers", "device", "manual", "different", "ended", "missing", "confirm", "results"].map { phase in
        Screen(name: "account-machines-" + phase, kind: .sheet(.wide), note: "Account on every machine, " + phase) { store in
            let group = AccountMachines.preview(phase, store: store)
            if phase == "markers" { return AnyView(AccountMarkers(group: group).padding(Space.x16).frame(width: 440).environment(store)) }
            let action = AccountAction(group: group, signOut: phase == "confirm" || phase == "results")
            return AnyView(AccountMachinesSheet(action: action, confirmed: phase == "results").environment(store))
        }
    }
}
