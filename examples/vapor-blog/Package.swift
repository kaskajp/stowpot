// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "StowpotVaporBlog",
    platforms: [.macOS(.v13)],
    dependencies: [
        .package(path: "../../sdks/swift"),
        .package(url: "https://github.com/vapor/vapor.git", exact: "4.122.4")
    ],
    targets: [
        .executableTarget(
            name: "StowpotVaporBlog",
            dependencies: [
                .product(name: "Stowpot", package: "swift"),
                .product(name: "Vapor", package: "vapor")
            ],
            resources: [.process("Resources")]
        )
    ]
)
