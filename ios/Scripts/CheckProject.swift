import Foundation
import ImageIO
#if canImport(FoundationXML)
import FoundationXML
#endif

struct ProjectFailure: Error, CustomStringConvertible {
    let description: String
}

func require(_ condition: Bool, _ message: String) throws {
    if !condition { throw ProjectFailure(description: message) }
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
        func inputs(_ kind: String) throws -> [String] {
            let matches = phases.filter { $0["isa"] as? String == kind }
            guard matches.count == 1, let entries = matches.first?["files"] as? [String] else {
                throw ProjectFailure(description: "Expected one " + kind)
            }
            return entries
        }
        func phaseFiles(_ kind: String) throws -> Set<URL> {
            let paths = try inputs(kind).map { identifier in
                guard let ref = objects[identifier]?["fileRef"] as? String, let path = files[ref] else { throw ProjectFailure(description: "Missing build input") }
                return path
            }
            try require(Set(paths).count == paths.count, "Duplicate build input in " + kind)
            return Set(paths)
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
        guard let contents = fm.enumerator(at: app, includingPropertiesForKeys: nil) else {
            throw ProjectFailure(description: "Missing app directory")
        }
        let swift = Set(contents.compactMap { $0 as? URL }.filter { $0.pathExtension == "swift" }.map(\.standardizedFileURL))
        try require(phaseFiles("PBXSourcesBuildPhase") == swift, "Source files missing from build phase")
        let resources = Set(["Assets.xcassets", "PrivacyInfo.xcprivacy"].map { app.appendingPathComponent($0).standardizedFileURL.path })
        try require(Set(phaseFiles("PBXResourcesBuildPhase").map(\.path)) == resources, "Resource phase mismatch")
        guard let packages = projectRoot["packageReferences"] as? [String], packages.count == 1,
              let package = packages.first, let local = objects[package],
              local["isa"] as? String == "XCLocalSwiftPackageReference", local["relativePath"] as? String == ".",
              fm.fileExists(atPath: root.appendingPathComponent("Package.swift").path),
              let products = target["packageProductDependencies"] as? [String], products.count == 1,
              let coreID = products.first, let product = objects[coreID],
              product["isa"] as? String == "XCSwiftPackageProductDependency",
              product["package"] as? String == package, product["productName"] as? String == "AirshipMobileCore"
        else { throw ProjectFailure(description: "Expected the local AirshipMobileCore dependency") }
        let frameworks = try inputs("PBXFrameworksBuildPhase")
        try require(frameworks.compactMap { objects[$0]?["productRef"] as? String } == products, "Core is not linked")

        func settings(_ owner: [String: Any], _ name: String) throws -> [String: Any] {
            guard let list = owner["buildConfigurationList"] as? String,
                  let ids = objects[list]?["buildConfigurations"] as? [String],
                  let config = ids.compactMap({ objects[$0] }).first(where: { $0["name"] as? String == name }),
                  let values = config["buildSettings"] as? [String: Any] else {
                throw ProjectFailure(description: "Missing build settings for " + name)
            }
            return values
        }
        for name in ["Debug", "Release"] {
            let build = try settings(projectRoot, name).merging(settings(target, name)) { _, target in target }
            for (key, value) in ["IPHONEOS_DEPLOYMENT_TARGET": "27.1", "SDKROOT": "iphoneos",
                                 "SUPPORTED_PLATFORMS": "iphoneos iphonesimulator", "INFOPLIST_FILE": "App/Info.plist",
                                 "ASSETCATALOG_COMPILER_APPICON_NAME": "AppIcon",
                                 "ASSETCATALOG_COMPILER_GLOBAL_ACCENT_COLOR_NAME": "AccentColor"] {
                try require(build[key] as? String == value, "Unexpected " + name + " setting for " + key)
            }
        }
        guard let productID = target["productReference"] as? String,
              let productName = objects[productID]?["path"] as? String,
              let targetName = target["name"] as? String else { throw ProjectFailure(description: "Missing app product") }
        let scheme = root.appendingPathComponent("AirshipMobile.xcodeproj/xcshareddata/xcschemes/AirshipMobile.xcscheme")
        try checkScheme(scheme, targetID, targetName, productName)
        try checkAssets(app.appendingPathComponent("Assets.xcassets"))
        let info = try plist("App/Info.plist")
        try require(info["NSAppTransportSecurity"] == nil, "Unexpected transport security exception")
        try require(info["UIBackgroundModes"] == nil, "Unexpected background service mode")
        try require((info["NSLocalNetworkUsageDescription"] as? String)?.isEmpty == false, "Missing local network purpose")
        let privacy = try plist("App/PrivacyInfo.xcprivacy")
        try require(privacy["NSPrivacyTracking"] as? Bool == false &&
                    privacy["NSPrivacyTrackingDomains"] as? [String] == [] &&
                    privacy["NSPrivacyCollectedDataTypes"] as? [String] == [], "Unexpected tracking or data collection")
        guard let apis = privacy["NSPrivacyAccessedAPITypes"] as? [[String: Any]], apis.count == 1,
              apis.first?["NSPrivacyAccessedAPIType"] as? String == "NSPrivacyAccessedAPICategoryUserDefaults",
              apis.first?["NSPrivacyAccessedAPITypeReasons"] as? [String] == ["CA92.1"] else {
            throw ProjectFailure(description: "Expected only the app's UserDefaults privacy declaration")
        }
        print("Project sources, local package, scheme, assets, transport and privacy metadata: OK")
    }

    static func checkScheme(_ url: URL, _ target: String, _ name: String, _ product: String) throws {
        let scheme = try XMLDocument(data: Data(contentsOf: url), options: .nodeLoadExternalEntitiesNever)
        for path in ["BuildAction/BuildActionEntries/BuildActionEntry[@buildForRunning='YES' and @buildForArchiving='YES']",
                     "LaunchAction[@buildConfiguration='Debug']/BuildableProductRunnable",
                     "ProfileAction[@buildConfiguration='Release']/BuildableProductRunnable"] {
            let nodes = try scheme.nodes(forXPath: "/Scheme/" + path + "/BuildableReference")
            guard nodes.count == 1, let ref = nodes.first as? XMLElement,
                  ref.attribute(forName: "BlueprintIdentifier")?.stringValue == target,
                  ref.attribute(forName: "BlueprintName")?.stringValue == name,
                  ref.attribute(forName: "BuildableName")?.stringValue == product,
                  ref.attribute(forName: "ReferencedContainer")?.stringValue == "container:AirshipMobile.xcodeproj"
            else { throw ProjectFailure(description: "Broken scheme target in " + path) }
        }
        try require(scheme.nodes(forXPath: "/Scheme/ArchiveAction[@buildConfiguration='Release']").count == 1,
                    "Missing Release archive action")
    }

    static func checkAssets(_ root: URL) throws {
        func catalog(_ directory: URL) throws -> [String: Any] {
            let data = try Data(contentsOf: directory.appendingPathComponent("Contents.json"))
            guard let value = try JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let info = value["info"] as? [String: Any], info["version"] as? Int == 1 else {
                throw ProjectFailure(description: "Invalid catalog in " + directory.lastPathComponent)
            }
            return value
        }
        _ = try catalog(root)
        let icons = root.appendingPathComponent("AppIcon.appiconset")
        guard let images = try catalog(icons)["images"] as? [[String: String]], images.count == 1,
              let icon = images.first, icon["idiom"] == "universal", icon["platform"] == "ios",
              icon["size"] == "1024x1024", let file = icon["filename"], file == "AppIcon.png",
              let source = CGImageSourceCreateWithURL(icons.appendingPathComponent(file) as CFURL, nil),
              CGImageSourceGetType(source) as String? == "public.png",
              let image = CGImageSourceCreateImageAtIndex(source, 0, [kCGImageSourceShouldCacheImmediately: true] as CFDictionary),
              image.width == 1024, image.height == 1024, image.alphaInfo == .none ||
              image.alphaInfo == .noneSkipLast || image.alphaInfo == .noneSkipFirst else {
            throw ProjectFailure(description: "Expected a 1024px opaque iOS app icon")
        }
        let accent = try catalog(root.appendingPathComponent("AccentColor.colorset"))
        let colors = accent["colors"] as? [[String: Any]] ?? []
        try require(colors.contains { $0["appearances"] == nil } && colors.contains {
            $0["appearances"] as? [[String: String]] == [["appearance": "luminosity", "value": "dark"]]
        }, "Missing default or dark accent")
        for entry in colors {
            guard entry["idiom"] as? String == "universal", let color = entry["color"] as? [String: Any],
                  color["color-space"] as? String == "srgb", let components = color["components"] as? [String: String]
            else { throw ProjectFailure(description: "Invalid accent color") }
            for channel in ["red", "green", "blue", "alpha"] {
                let value = components[channel].flatMap(Double.init)
                try require((0...1).contains(value ?? -1), "Invalid accent channel " + channel)
            }
        }
    }
}
