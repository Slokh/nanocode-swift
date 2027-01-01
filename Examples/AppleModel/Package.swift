// swift-tools-version:6.0
import PackageDescription

let package = Package(
  name: "AppleModel",
  platforms: [.macOS("26.0"), .iOS("26.0")],
  dependencies: [.package(path: "../..")],
  targets: [
    .executableTarget(name: "AppleModel", dependencies: [.product(name: "Nanocode", package: "nanocode-swift"), .product(name: "NanocodeAppleModel", package: "nanocode-swift")]),
  ]
)
