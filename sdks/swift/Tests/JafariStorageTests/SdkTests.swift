import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import XCTest
@testable import JafariStorage

final class SdkTests: XCTestCase {
    func testBlake3OfficialVectors() {
        // From the BLAKE3 test vectors (input byte i = i % 251).
        func input(_ n: Int) -> [UInt8] { (0..<n).map { UInt8($0 % 251) } }
        XCTAssertEqual(blake3Hex(input(0)[...]), "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262")
        XCTAssertEqual(blake3Hex(input(1)[...]), "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213")
        XCTAssertEqual(blake3Hex(input(1024)[...]), "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7")
        XCTAssertEqual(blake3Hex(input(1025)[...]), "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444")
        XCTAssertEqual(blake3Hex(input(8193)[...]), "bab6c09cb8ce8cf459261398d2e7aef35700bf488116ceb94a36d0f5f1b7bc3b")
    }

    func testCdcVectors() throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../cdc-vectors.json").standardized
        let v = try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as! [String: Any]
        XCTAssertEqual((v["gear"] as! [String])[255], String(format: "%016llx", Cdc.gear[255]))
        for c in v["cases"] as! [[String: Any]] where (c["length"] as! Int) <= 2_000_000 {
            let p = c["profile"] as! [String: Int]
            let data = Cdc.testData(seed: UInt64(c["seed"] as! Int), length: c["length"] as! Int)
            let got = Cdc.chunks(data, Profile(min: p["min"]!, avg: p["avg"]!, max: p["max"]!))
            XCTAssertEqual(got.map(\.length), c["lengths"] as! [Int], c["name"] as! String)
            XCTAssertEqual(got.map { blake3Hex(data[$0.offset..<($0.offset + $0.length)]) }, c["blake3"] as! [String])
        }
    }

    func testPresignMatchesAwsExample() {
        let s = SigV4.sign(method: "GET", host: "examplebucket.s3.amazonaws.com", path: "/test.txt",
                           accessKey: "AKIAIOSFODNN7EXAMPLE", secretKey: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                           expiresSeconds: 86400, now: Date(timeIntervalSince1970: 1_369_353_600))
        XCTAssertTrue(s.query.contains("X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"), s.query)
    }

    func testEndToEnd() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let endpoint = env["JAFARI_ENDPOINT"] else { throw XCTSkip("JAFARI_ENDPOINT not set") }
        let c = JafariClient(endpoint: endpoint, accessKey: env["JAFARI_ACCESS_KEY"]!, secretKey: env["JAFARI_SECRET_KEY"]!,
                             profile: Profile(min: 4096, avg: 16384, max: 65536))
        let features = try await c.capabilities()["features"] as! [String: Any]
        XCTAssertEqual(features["deltaTransfer"] as? Bool, true)
        let bucket = "swift-\(Int(Date().timeIntervalSince1970 * 1000))"
        try await c.createBucket(bucket)
        let v1 = Cdc.testData(seed: 61, length: 300_000)
        let first = try await c.uploadDelta(bucket, "doc.bin", v1)
        XCTAssertEqual(first.uploadedChunks, first.chunks)
        var v2 = v1
        for i in 150_000..<150_040 { v2[i] = 3 }
        let second = try await c.uploadDelta(bucket, "doc.bin", v2, options: WriteOptions(contentType: "application/octet-stream"))
        XCTAssertLessThanOrEqual(second.uploadedChunks, 2)
        let stored = try await c.getObject(bucket, "doc.bin")
        XCTAssertEqual(stored, v2)
        let down = try await c.downloadDelta(bucket, "doc.bin", local: v1)
        XCTAssertEqual(down.data, v2)
        XCTAssertLessThan(down.fetchedBytes, 200_000)

        let data = Cdc.testData(seed: 62, length: 300_000)
        let started = try await c.resumable(bucket, "clip.mov", options: WriteOptions(contentType: "video/quicktime"))
        let up = c.resume(started.id, partSize: 100_000)
        try await up.part(1, Array(data[0..<100_000]))
        let received = try await up.received()
        XCTAssertEqual(received, [1])
        let done = try await up.upload(data)
        XCTAssertEqual(done["size"] as? Int, data.count)

        try await c.putObject(bucket, "a b.txt", Array("hello".utf8), contentType: "text/plain")
        let (body, response) = try await URLSession.shared.data(from: URL(string: c.deliveryURL(bucket, "a b.txt"))!)
        XCTAssertEqual((response as! HTTPURLResponse).statusCode, 200)
        XCTAssertEqual(String(decoding: body, as: UTF8.self), "hello")
        let budget = try await c.prefetchBudget()
        XCTAssertGreaterThanOrEqual(budget["concurrency"] as? Int ?? 0, 1)
        var hits: [[String: Any]] = []
        for _ in 0..<100 {
            hits = try await c.search("hello", bucket: bucket, mode: "text")
            if !hits.isEmpty { break }
            try await Task.sleep(nanoseconds: 100_000_000)
        }
        XCTAssertEqual(hits.first?["key"] as? String, "a b.txt")

        for k in ["p1.txt", "p2.txt", "p3.txt"] {
            try await c.putObject(bucket, "pages/\(k)", Array("paged words".utf8), contentType: "text/plain")
        }
        var all: [[String: Any]] = []
        for _ in 0..<100 {
            all = try await c.searchAll("paged", bucket: bucket, mode: "keyword", limit: 2)
            if all.count == 3 { break }
            try await Task.sleep(nanoseconds: 100_000_000)
        }
        XCTAssertEqual(all.compactMap { $0["key"] as? String }.sorted(), ["pages/p1.txt", "pages/p2.txt", "pages/p3.txt"])
        let firstPage = try await c.searchPage("paged", bucket: bucket, mode: "text", limit: 2)
        XCTAssertEqual(firstPage.results.count, 2)
        let lastPage = try await c.searchPage("paged", bucket: bucket, mode: "text", limit: 2, after: firstPage.next)
        XCTAssertEqual(lastPage.results.count, 1)
        XCTAssertNil(lastPage.next)

        XCTAssertEqual(features["objectHealth"] as? Bool, true)
        let passport = try await c.objectHealth(bucket, "a b.txt")
        XCTAssertEqual(passport["status"] as? String, "healthy")
        XCTAssertEqual(passport["readable"] as? Bool, true)
        XCTAssertGreaterThanOrEqual((passport["copies"] as? [String: Any])?["minimum"] as? Int ?? 0, 1)
        do {
            _ = try await c.objectHealth(bucket, "missing.txt")
            XCTFail("a missing object has no passport")
        } catch let e as JafariError {
            XCTAssertEqual(e.status, 404)
        }
    }
}
