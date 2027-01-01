import XCTest
@testable import Airship

final class FixtureContractTests: XCTestCase {
    private let directory = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Fixtures")

    func testEveryFixtureUsesNativeEnvelope() throws {
        for url in try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil) where url.pathExtension == "json" {
            let envelope = try JSONDecoder().decode(Envelope.self, from: Data(contentsOf: url))
            XCTAssertEqual(envelope.schema, Schema.id, url.lastPathComponent)
            XCTAssertNotNil(envelope.command, url.lastPathComponent)
            XCTAssertNotNil(envelope.ok, url.lastPathComponent)
            XCTAssertNotNil(envelope.warnings, url.lastPathComponent)
            if envelope.succeeded { XCTAssertNotNil(envelope.data, url.lastPathComponent) }
            else { XCTAssertNotNil(envelope.error?.kind, url.lastPathComponent); XCTAssertNotNil(envelope.code, url.lastPathComponent) }
        }
    }

    func testRemoteOtherRowsAndPermissionModes() throws {
        let lines = try String(contentsOf: directory.appendingPathComponent("status.jsonl"), encoding: .utf8).split(separator: "\n")
        var hosts: [HostStatus] = []
        for line in lines {
            guard case .host(_, let host, _) = FeedParser.parse(Data(line.utf8)) else { return XCTFail("host frame") }
            hosts.append(host)
        }
        XCTAssertEqual(Set(hosts.compactMap { $0.permissions?.mode }), ["ask", "auto", "unattended"])
        let remote = try XCTUnwrap(hosts.first { $0.id == "box-a" })
        XCTAssertEqual(remote.other?.compactMap(\.activity), ["shell", "working", "needs_you"])
        XCTAssertNil(remote.other?.first?.runtime)
        XCTAssertEqual(remote.other?.first?.adoptable?.in_place, false)
        XCTAssertNotNil(remote.other?.last?.blocked?.fingerprint)
        XCTAssertEqual(Set((remote.other ?? []).compactMap(\.id)).count, 3)
    }

    func testSearchRangesAndMissingTranscript() throws {
        for name in ["search", "search-empty", "search-indexing"] {
            let envelope = try JSONDecoder().decode(Envelope.self, from: Data(contentsOf: directory.appendingPathComponent(name + ".json")))
            for hit in envelope.data?["results"]?.array ?? [] {
                let snippet = Array((hit["snippet"]?.string ?? "").unicodeScalars)
                for range in hit["ranges"]?.array ?? [] {
                    let values = try XCTUnwrap(range.array)
                    let start = Int(try XCTUnwrap(values.first?.number)), end = Int(try XCTUnwrap(values.last?.number))
                    XCTAssertGreaterThanOrEqual(start, 0); XCTAssertLessThanOrEqual(end, snippet.count)
                    XCTAssertEqual(String(String.UnicodeScalarView(snippet[start..<end])).lowercased(), "retry")
                }
            }
        }
        let envelope = try JSONDecoder().decode(Envelope.self, from: Data(contentsOf: directory.appendingPathComponent("transcript-awaiting.json")))
        let page = try XCTUnwrap(envelope.data(as: TranscriptPage.self))
        XCTAssertTrue(page.events?.isEmpty == true)
        XCTAssertNil(page.session_id)
        XCTAssertEqual(page.reason, "transcript_missing")
    }
}

private struct FixtureSchema {
    var root: JSONValue

    func errors(_ value: JSONValue, schema: JSONValue? = nil, path: String = "$") -> [String] {
        let schema = schema ?? root
        if schema == .bool(true) { return [] }
        if schema == .bool(false) { return [path + " is forbidden"] }
        if let reference = schema["$ref"]?.string {
            guard reference.hasPrefix("#/") else { return [path + " has an unsupported schema reference"] }
            var target: JSONValue? = root
            for key in reference.dropFirst(2).split(separator: "/") { target = target?[String(key)] }
            guard let target else { return [path + " has an unresolved schema reference"] }
            return errors(value, schema: target, path: path)
        }
        if let choices = schema["enum"]?.array, !choices.contains(value) { return [path + " is outside enum"] }
        if let constant = schema["const"], constant != value { return [path + " differs from const"] }
        var result: [String] = []
        if let all = schema["allOf"]?.array { result += all.flatMap { errors(value, schema: $0, path: path) } }
        for key in ["anyOf", "oneOf"] {
            if let options = schema[key]?.array {
                let count = options.filter { errors(value, schema: $0, path: path).isEmpty }.count
                if key == "oneOf" ? count != 1 : count == 0 { result.append(path + " does not satisfy " + key) }
            }
        }
        let types = schema["type"]?.array?.compactMap(\.string) ?? schema["type"]?.string.map { [$0] } ?? []
        func fits(_ type: String) -> Bool {
            switch (type, value) {
            case ("null", .null), ("object", .object), ("array", .array), ("string", .string), ("boolean", .bool), ("number", .number): return true
            case ("integer", .number(let number)): return number.isFinite && number == number.rounded()
            default: return false
            }
        }
        if !types.isEmpty && !types.contains(where: fits) { return result + [path + " has incorrect type"] }
        if let object = value.object {
            for key in schema["required"]?.array?.compactMap(\.string) ?? [] where object[key] == nil { result.append(path + "." + key + " is required") }
            for (key, child) in object {
                if let childSchema = schema["properties"]?[key] { result += errors(child, schema: childSchema, path: path + "." + key) }
                else if let additional = schema["additionalProperties"] { result += errors(child, schema: additional, path: path + "." + key) }
            }
        }
        if let array = value.array {
            if let minimum = schema["minItems"]?.number, Double(array.count) < minimum { result.append(path + " has too few elements") }
            if let maximum = schema["maxItems"]?.number, Double(array.count) > maximum { result.append(path + " has too many elements") }
            if let items = schema["items"] {
                for (index, child) in array.enumerated() { result += errors(child, schema: items, path: path + "[\(index)]") }
            }
        }
        if let string = value.string {
            if let minimum = schema["minLength"]?.number, Double(string.unicodeScalars.count) < minimum { result.append(path + " is too short") }
            if let maximum = schema["maxLength"]?.number, Double(string.unicodeScalars.count) > maximum { result.append(path + " is too long") }
            if let pattern = schema["pattern"]?.string, string.range(of: pattern, options: .regularExpression) == nil { result.append(path + " does not match pattern") }
        }
        if let number = value.number {
            if let minimum = schema["minimum"]?.number, number < minimum { result.append(path + " is below minimum") }
            if let maximum = schema["maximum"]?.number, number > maximum { result.append(path + " is above maximum") }
        }
        return result
    }
}

extension FixtureContractTests {
    func testNativePublishedSchemas() throws {
        let repository = directory.deletingLastPathComponent().deletingLastPathComponent()
        let schemas = repository.appendingPathComponent("crates/airship-protocol/data/schemas")
        let decoder = JSONDecoder()
        var fixtures: [String: (String, String)] = [
            "host-ls": ("host", "host ls"), "version": ("host", "version"), "doctor": ("check", "doctor"),
            "framework-describe": ("framework-describe", "framework describe"), "framework-ls": ("framework", "framework ls"),
            "models-ls": ("models", "models ls"), "models-defaults": ("models-defaults", "models defaults"),
            "host-show": ("host", "host show"), "move-show": ("move-show", "move show"),
            "move-check": ("move-report", "move check"), "move-check-dest": ("move-report", "move check"),
            "programmatic-tree": ("unit", "ls"), "peek-command": ("unit", "peek"),
            "runtimes-sign-in-status": ("sign-in", "runtimes sign-in-status"),
            "transcript-awaiting": ("transcript", "transcript")]
        for name in ["coordinator", "worker", "command", "finished", "orphan"] { fixtures["show-" + name] = ("unit", "show") }
        for kind in ["login", "trust", "bypass_confirm", "picker"] { fixtures["dialog-" + kind] = ("blocked", "dialog") }
        for runtime in RuntimeName.all {
            for phase in ["signed_out", "starting", "waiting", "cancelling", "signed_in", "failed", "expired", "cancelled", "not_installed"] { fixtures["sign-in-" + runtime + "-" + phase] = ("sign-in", "runtimes sign-in-status") }
        }
        fixtures["usage"] = ("usage", "usage")
        for name in ["search", "search-empty", "search-indexing"] { fixtures[name] = ("search", "search") }
        for (name, (schemaName, command)) in fixtures {
            let schema = try decoder.decode(JSONValue.self, from: Data(contentsOf: schemas.appendingPathComponent(schemaName + ".json")))
            var envelope = try decoder.decode(Envelope.self, from: Data(contentsOf: directory.appendingPathComponent(name + ".json")))
            XCTAssertEqual(envelope.command, command, name)
            if schemaName == "sign-in", schema["$defs"]?["sign_in_state"]?["properties"]?["account"] == nil {
                envelope.data = envelope.data?.object.map { .object($0.filter { !["account", "email"].contains($0.key) }) }
            }
            let definition = "data_" + command.replacingOccurrences(of: " ", with: "_")
            let selected = schema["$defs"]?[definition] ?? schema
            XCTAssertEqual(FixtureSchema(root: schema).errors(try XCTUnwrap(envelope.data), schema: selected), [], name)
        }
        let schema = try decoder.decode(JSONValue.self, from: Data(contentsOf: schemas.appendingPathComponent("status.json")))
        let lines = try String(contentsOf: directory.appendingPathComponent("status.jsonl"), encoding: .utf8).split(separator: "\n")
        let frames = try lines.map { line -> JSONValue in
            let event = try decoder.decode(JSONValue.self, from: Data(line.utf8))
            return try XCTUnwrap(event["event"]?["data"])
        }
        XCTAssertEqual(FixtureSchema(root: schema).errors(.object(["hosts": .array(frames)])), [])
    }
}
