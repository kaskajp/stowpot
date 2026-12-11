// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "Stowpot",
    platforms: [.macOS(.v13), .iOS(.v16)],
    products: [.library(name: "Stowpot", targets: ["Stowpot"])],
    targets: [
        .target(name: "Stowpot"),
        .executableTarget(name: "StowpotSDKContract", dependencies: ["Stowpot"], path: "Tests/Contract"),
        .testTarget(name: "StowpotTests", dependencies: ["Stowpot"])
    ]
)
