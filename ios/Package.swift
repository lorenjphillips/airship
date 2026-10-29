// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "AirshipMobile",
    platforms: [.iOS("27.1"), .macOS(.v14)],
    products: [.library(name: "AirshipMobileCore", targets: ["AirshipMobileCore"])],
    targets: [
        .target(name: "AirshipMobileCore", resources: [.process("Fixtures")]),
        // Command Line Tools do not include XCTest. These executable regression checks
        // need only the same system frameworks as the library.
        .executableTarget(name: "AirshipMobileChecks", dependencies: ["AirshipMobileCore"], path: "Tests/AirshipMobileCoreTests"),
    ],
    swiftLanguageModes: [.v6]
)
