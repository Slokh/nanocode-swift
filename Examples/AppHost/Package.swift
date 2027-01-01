// swift-tools-version:6.0
import PackageDescription

let package = Package(
  name: "AppHost",
  platforms: [.macOS("26.0"), .iOS("26.0")],
  dependencies: [.package(path: "../..")],
  targets: [
    .executableTarget(
      name: "AppHost",
      dependencies: [.product(name: "NanocodeAppHost", package: "nanocode-swift"), .product(name: "NanocodeAppleModel", package: "nanocode-swift")],
      swiftSettings: [.swiftLanguageMode(.v5)]
    ),
  ]
)
