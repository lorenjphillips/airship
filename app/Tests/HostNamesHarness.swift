import Foundation

@main struct HostNamesHarness {
    static func main() {
        var checks = 0
        func check(_ condition: Bool, _ message: String) {
            checks += 1
            precondition(condition, message)
        }
        check(HostNames.display("box-a", inventory: "Studio", frame: "Renamed", fresh: true) == "Renamed", "a reporting host's own label wins over the cached inventory")
        check(HostNames.display("box-a", inventory: "Studio", frame: "Old name", fresh: false) == "Studio", "the inventory label wins while a host is not reporting")
        check(HostNames.display("box-a", inventory: "Studio", frame: "box-a", fresh: true) == "box-a", "a reporting host that dropped its label shows its id")
        check(HostNames.display("box-a", inventory: nil, frame: "Reported", fresh: false) == "Reported", "a reported label fills in for a missing inventory label")
        check(HostNames.display("box-a", inventory: "Studio", frame: nil, fresh: true) == "Studio", "a frame without a label falls back to the inventory")
        check(HostNames.display("box-a", inventory: nil, frame: nil, fresh: true) == "box-a", "an unlabelled host shows its id")
        check(HostNames.display("box-a", inventory: "  ", frame: "", fresh: false) == "box-a", "blank labels fall back to the id")

        var watch = HostLabelWatch()
        check(!watch.stale("box-a", frame: "Studio", inventory: "Studio"), "matching labels need no inventory reload")
        check(!watch.stale("box-a", frame: "box-a", inventory: nil), "an unlabelled host reporting its id matches an unlabelled inventory row")
        check(!watch.stale("box-a", frame: nil, inventory: "Studio"), "a frame without a label requests nothing")
        check(watch.stale("box-a", frame: "Renamed", inventory: "Studio"), "a changed frame label requests an inventory reload")
        check(!watch.stale("box-a", frame: "Renamed", inventory: "Studio"), "the same mismatch requests only one reload")
        check(watch.stale("box-a", frame: "Again", inventory: "Studio"), "a further rename requests another reload")
        check(!watch.stale("box-a", frame: "Again", inventory: "Again"), "a caught-up inventory settles the watch")
        check(watch.stale("box-a", frame: "box-a", inventory: "Again"), "a reset seen in a frame requests a reload")
        watch.forget("box-a")
        check(watch.stale("box-a", frame: "box-a", inventory: "Again"), "a forgotten host is watched afresh")
        check(HostNames.qualified("box-a", label: "Studio") == "Studio · box-a", "a labelled host keeps its id visible")
        check(HostNames.qualified("box-a", label: "box-a") == "box-a", "an unlabelled host is not repeated")

        check(HostNames.arguments("box-a", typed: "  Build box ") == ["host", "set", "box-a", "--label", "Build box"], "the typed name is trimmed and the id stays the key")
        check(HostNames.arguments("box-a", typed: "") == ["host", "set", "box-a", "--label", ""], "an empty name resets the label")
        check(HostNames.arguments("box-a", typed: "box-a") == ["host", "set", "box-a", "--label", ""], "naming a host after its id resets the label")
        check(HostNames.problem(String(repeating: "n", count: 32)) == nil, "32 characters are accepted")
        check(HostNames.problem(String(repeating: "n", count: 33)) != nil, "33 characters are refused before any command runs")
        check(HostNames.problem("  " + String(repeating: "é", count: 32) + "  ") == nil, "the limit counts trimmed characters")

        let refused = HostNames.failure(.local("not_controller", "configuration changes require the controller"), id: "box-a", typed: "Build box")
        check(refused.message.contains("controller") && refused.hint?.contains("controller machine") == true && refused.hint?.contains("reports") == true, "a non-controller refusal says where to rename")
        check(refused.command == "airship host set box-a --label 'Build box'", "the refusal carries a copyable command")
        let reset = HostNames.failure(.local("not_controller", "configuration changes require the controller"), id: "box-a", typed: "")
        check(reset.command == "airship host set box-a --label ''", "the reset command quotes the empty label")
        let other = HostNames.failure(.local("config_invalid", "hosts.box-a.label: at most 32 characters", hint: "shorten it"), id: "box-a", typed: "x")
        check(other.message == "hosts.box-a.label: at most 32 characters" && other.hint == "shorten it", "other failures keep the service message and hint")

        let hosts = try? JSONDecoder().decode(HostList.self, from: Data(#"{"hosts":[{"id":"box-a","label":"Studio","local":true},{"id":"box-b","label":null},{"id":"box-c"}]}"#.utf8))
        let names = (hosts?.hosts ?? []).map { HostNames.display($0.id ?? "", inventory: $0.label, frame: nil, fresh: false) }
        check(names == ["Studio", "box-b", "box-c"], "host ls labels decode with null and missing labels falling back")
        print("host-names: \(checks) checks")
    }
}
