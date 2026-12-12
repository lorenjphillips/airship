import Foundation
#if canImport(FoundationXML)
import FoundationXML
#endif

struct ProjectFailure: Error, CustomStringConvertible {
    let description: String
}

func require(_ condition: Bool, _ message: String) throws {
    if !condition { throw ProjectFailure(description: message) }
}

final class SchemeReferences: NSObject, XMLParserDelegate {
    var references: [[String: String]] = []
    func parser(_ parser: XMLParser, didStartElement elementName: String, namespaceURI: String?, qualifiedName qName: String?, attributes attributeDict: [String: String]) {
        if elementName == "BuildableReference" { references.append(attributeDict) }
    }
}

@main
struct CheckProject {
    static func main() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
        let fm = FileManager.default
        func plist(_ path: String) throws -> [String: Any] {
            let value = try PropertyListSerialization.propertyList(from: Data(contentsOf: root.appendingPathComponent(path)), format: nil)
            guard let dictionary = value as? [String: Any] else { throw ProjectFailure(description: "Invalid property list: " + path) }
            return dictionary
        }
        let project = try plist("AirshipMobile.xcodeproj/project.pbxproj")
        guard let objects = project["objects"] as? [String: [String: Any]],
              let rootID = project["rootObject"] as? String, let projectRoot = objects[rootID],
              let targets = projectRoot["targets"] as? [String], targets.count == 1,
              let targetID = targets.first, let target = objects[targetID] else { throw ProjectFailure(description: "Invalid project graph") }
        try require(target["productType"] as? String == "com.apple.product-type.application", "Application target required")
        var files: [String: URL] = [:]
        func walk(_ identifier: String, parent: URL) throws {
            guard let item = objects[identifier] else { throw ProjectFailure(description: "Missing project object") }
            if item["sourceTree"] as? String == "BUILT_PRODUCTS_DIR" { return }
            let path = (item["path"] as? String).map { parent.appendingPathComponent($0) } ?? parent
            if item["isa"] as? String == "PBXGroup" {
                for child in item["children"] as? [String] ?? [] { try walk(child, parent: path) }
            } else if item["isa"] as? String == "PBXFileReference" {
                try require(fm.fileExists(atPath: path.path), "Missing project input: " + path.lastPathComponent)
                files[identifier] = path.standardizedFileURL
            }
        }
        guard let group = projectRoot["mainGroup"] as? String else { throw ProjectFailure(description: "Missing main group") }
        try walk(group, parent: root)
        let phases = (target["buildPhases"] as? [String] ?? []).compactMap { objects[$0] }
        func phaseFiles(_ kind: String) throws -> Set<URL> {
            guard let phase = phases.first(where: { $0["isa"] as? String == kind }) else { throw ProjectFailure(description: "Missing build phase " + kind) }
            return try Set((phase["files"] as? [String] ?? []).map { identifier in
                guard let ref = objects[identifier]?["fileRef"] as? String, let path = files[ref] else { throw ProjectFailure(description: "Missing build input") }
                return path
            })
        }
        let core = "Sources/AirshipMobileCore/"
        for relative in [core + "NewThread.swift", core + "FolderBrowser.swift", core + "LaunchCatalog.swift", "App/NewThreadView.swift"] {
            let source = try String(contentsOf: root.appendingPathComponent(relative), encoding: .utf8)
            for api in ["FileManager", "FileHandle", "contentsOf:", "fileURLWithPath", "filePath:", "standardizingPath",
                        "expandingTildeInPath", "resolvingSymlinks", "NSHomeDirectory", "import Darwin"] {
                try require(!source.contains(api), "Remote folder selection must avoid local filesystem APIs in " + relative)
            }
        }
        let app = root.appendingPathComponent("App")
        let swift = try Set(fm.contentsOfDirectory(at: app, includingPropertiesForKeys: nil).filter { $0.pathExtension == "swift" })
        try require(phaseFiles("PBXSourcesBuildPhase") == swift, "Source files missing from build phase")
        let resources = Set(["Assets.xcassets", "PrivacyInfo.xcprivacy"].map { app.appendingPathComponent($0).standardizedFileURL.path })
        try require(Set(phaseFiles("PBXResourcesBuildPhase").map(\.path)) == resources, "Resource phase mismatch")
        let packageIDs = projectRoot["packageReferences"] as? [String] ?? []
        for identifier in packageIDs {
            guard let reference = objects[identifier], let path = reference["relativePath"] as? String else { throw ProjectFailure(description: "Missing package") }
            try require(reference["isa"] as? String == "XCLocalSwiftPackageReference", "Unexpected remote package")
            try require(fm.fileExists(atPath: root.appendingPathComponent(path).appendingPathComponent("Package.swift").path), "Missing local package")
        }
        for identifier in target["packageProductDependencies"] as? [String] ?? [] {
            let product = objects[identifier] ?? [:]
            try require(packageIDs.contains(product["package"] as? String ?? ""), "Unreferenced package")
            try require(product["productName"] as? String == "AirshipMobileCore", "Unexpected package product")
        }
        let scheme = SchemeReferences()
        guard let parser = XMLParser(contentsOf: root.appendingPathComponent("AirshipMobile.xcodeproj/xcshareddata/xcschemes/AirshipMobile.xcscheme")) else { throw ProjectFailure(description: "Missing scheme") }
        parser.delegate = scheme
        try require(parser.parse(), "Invalid scheme XML")
        guard let productID = target["productReference"] as? String, let productName = objects[productID]?["path"] as? String else { throw ProjectFailure(description: "Missing target product") }
        try require(!scheme.references.isEmpty, "Missing scheme target")
        for reference in scheme.references {
            try require(reference["BlueprintIdentifier"] == targetID && reference["BuildableName"] == productName, "Broken scheme reference")
        }
        if let enumerator = fm.enumerator(at: app.appendingPathComponent("Assets.xcassets"), includingPropertiesForKeys: nil) {
            for case let url as URL in enumerator where url.lastPathComponent == "Contents.json" {
                let catalog = try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any] ?? [:]
                for entry in catalog["images"] as? [[String: Any]] ?? [] {
                    guard let name = entry["filename"] as? String else { throw ProjectFailure(description: "Missing asset filename") }
                    let png = try Data(contentsOf: url.deletingLastPathComponent().appendingPathComponent(name))
                    try require(png.count >= 24 && Array(png.prefix(8)) == [137,80,78,71,13,10,26,10], "Invalid PNG")
                    let width = png[16..<20].reduce(UInt32(0)) { $0 << 8 | UInt32($1) }
                    let height = png[20..<24].reduce(UInt32(0)) { $0 << 8 | UInt32($1) }
                    try require(width == 1024 && height == 1024, "Icon dimensions must be 1024")
                }
            }
        }
        let info = try plist("App/Info.plist")
        _ = try plist("App/PrivacyInfo.xcprivacy")
        try require(info["NSAppTransportSecurity"] == nil, "Unexpected transport security exception")
        try require((info["UIBackgroundModes"] as? [String] ?? []).isEmpty, "Unexpected background service mode")
        print("Project sources, local package, scheme, assets and transport metadata: OK")
    }
}
