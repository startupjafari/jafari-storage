// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "JafariStorage",
    platforms: [.macOS(.v13), .iOS(.v16)],
    products: [.library(name: "JafariStorage", targets: ["JafariStorage"])],
    dependencies: [
        // SHA-256 / HMAC on every platform (CryptoKit API).
        .package(url: "https://github.com/apple/swift-crypto.git", "3.0.0"..<"6.0.0"),
    ],
    targets: [
        .target(name: "JafariStorage", dependencies: [.product(name: "Crypto", package: "swift-crypto")]),
        .testTarget(name: "JafariStorageTests", dependencies: ["JafariStorage"], resources: []),
    ]
)
