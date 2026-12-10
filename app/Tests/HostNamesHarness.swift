import Foundation

@main struct HostNamesHarness {
    static func main() {
        var checks = 0
        func check(_ condition: Bool, _ message: String) {
            checks += 1
            precondition(condition, message)
        }
        check(HostNames.display("box-a", inventory: "Studio", frame: "Old name") == "Studio", "the inventory label wins over a host's own report")
        check(HostNames.display("box-a", inventory: nil, frame: "Reported") == "Reported", "a reported label fills in for a missing inventory label")
        check(HostNames.display("box-a", inventory: nil, frame: nil) == "box-a", "an unlabelled host shows its id")
        check(HostNames.display("box-a", inventory: "  ", frame: "") == "box-a", "blank labels fall back to the id")
        check(HostNames.qualified("box-a", label: "Studio") == "Studio · box-a", "a labelled host keeps its id visible")
        check(HostNames.qualified("box-a", label: "box-a") == "box-a", "an unlabelled host is not repeated")

        check(HostNames.arguments("box-a", typed: "  Build box ") == ["host", "set", "box-a", "--label", "Build box"], "the typed name is trimmed and the id stays the key")
        check(HostNames.arguments("box-a", typed: "") == ["host", "set", "box-a", "--label", ""], "an empty name resets the label")
        check(HostNames.arguments("box-a", typed: "box-a") == ["host", "set", "box-a", "--label", ""], "naming a host after its id resets the label")
        check(HostNames.problem(String(repeating: "n", count: 32)) == nil, "32 characters are accepted")
        check(HostNames.problem(String(repeating: "n", count: 33)) != nil, "33 characters are refused before any command runs")
        check(HostNames.problem("  " + String(repeating: "é", count: 32) + "  ") == nil, "the limit counts trimmed characters")

        let refused = HostNames.failure(.local("not_controller", "configuration changes require the controller"), id: "box-a", typed: "Build box")
        check(refused.message.contains("controller") && refused.hint?.contains("controller machine") == true, "a non-controller refusal says where to rename")
        check(refused.command == "airship host set box-a --label 'Build box'", "the refusal carries a copyable command")
        let reset = HostNames.failure(.local("not_controller", "configuration changes require the controller"), id: "box-a", typed: "")
        check(reset.command == "airship host set box-a --label ''", "the reset command quotes the empty label")
        let other = HostNames.failure(.local("config_invalid", "hosts.box-a.label: at most 32 characters", hint: "shorten it"), id: "box-a", typed: "x")
        check(other.message == "hosts.box-a.label: at most 32 characters" && other.hint == "shorten it", "other failures keep the service message and hint")

        let hosts = try? JSONDecoder().decode(HostList.self, from: Data(#"{"hosts":[{"id":"box-a","label":"Studio","local":true},{"id":"box-b","label":null},{"id":"box-c"}]}"#.utf8))
        let names = (hosts?.hosts ?? []).map { HostNames.display($0.id ?? "", inventory: $0.label, frame: nil) }
        check(names == ["Studio", "box-b", "box-c"], "host ls labels decode with null and missing labels falling back")
        print("host-names: \(checks) checks")
    }
}
