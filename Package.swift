// swift-tools-version:5.9
// Swift Package Manager entry point for the Swift SDK, whose sources live in
// sdks/swift (develop and test there). SwiftPM resolves versions from the
// repository's release tags (vX.Y.Z), so applications depend on it with
//   .package(url: "https://github.com/startupjafari/jafari-storage", from: "X.Y.Z")
// Keep the target in sync with sdks/swift/Package.swift.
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
        .target(
            name: "JafariStorage",
            dependencies: [.product(name: "Crypto", package: "swift-crypto")],
            path: "sdks/swift/Sources/JafariStorage"
        ),
    ]
)
