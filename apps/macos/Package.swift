// swift-tools-version: 6.2

import PackageDescription

let package = Package(
  name: "Vapor",
  platforms: [.macOS("26.0")],
  products: [
    .executable(name: "Vapor", targets: ["Vapor"]),
    .library(name: "VaporCore", targets: ["VaporCore"]),
  ],
  targets: [
    .target(
      name: "VaporCore",
      resources: [
        .process("Resources")
      ]
    ),
    // The state of the app and its actions, apart from the views: only
    // this target can write the state.
    .target(name: "VaporShell", dependencies: ["VaporCore"]),
    .executableTarget(name: "Vapor", dependencies: ["VaporShell", "VaporCore"]),
    // The fakes that both test targets use. No product holds it.
    .target(
      name: "VaporTestSupport", dependencies: ["VaporCore"], path: "Tests/VaporTestSupport"),
    .testTarget(name: "VaporCoreTests", dependencies: ["VaporCore", "VaporTestSupport"]),
    .testTarget(
      name: "VaporAppTests", dependencies: ["Vapor", "VaporShell", "VaporCore", "VaporTestSupport"]),
  ]
)
