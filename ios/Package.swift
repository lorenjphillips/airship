// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "AirshipMobile",
    platforms: [.iOS("27.1"), .macOS(.v14)],
    products: [.library(name: "AirshipMobileCore", targets: ["AirshipMobileCore"])],
    targets: [
        .target(name: "AirshipMobileCore", resources: [.process("Fixtures")]),
        .executableTarget(name: "AirshipMobileChecks", dependencies: ["AirshipMobileCore"], path: "Tests/AirshipMobileCoreTests"),
    ],
    swiftLanguageModes: [.v6]
)
