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
    .executableTarget(name: "Vapor", dependencies: ["VaporCore"]),
    // The fakes that both test targets use. No product holds it.
    .target(
      name: "VaporTestSupport", dependencies: ["VaporCore"], path: "Tests/VaporTestSupport"),
    .testTarget(name: "VaporCoreTests", dependencies: ["VaporCore", "VaporTestSupport"]),
    .testTarget(
      name: "VaporAppTests", dependencies: ["Vapor", "VaporCore", "VaporTestSupport"]),
  ]
)
