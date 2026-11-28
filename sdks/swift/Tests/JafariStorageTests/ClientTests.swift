import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import XCTest
@testable import JafariStorage

/// Answers every request with the next canned (status, body) pair and records the requests.
final class StubProtocol: URLProtocol {
    static var answers: [(Int, String)] = []
    static var seen: [URLRequest] = []
    static let lock = NSLock()

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        StubProtocol.lock.lock()
        StubProtocol.seen.append(request)
        let (status, body) = StubProtocol.answers.removeFirst()
        StubProtocol.lock.unlock()
        let response = HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: "HTTP/1.1",
                                       headerFields: ["content-type": "application/json"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

final class ClientTests: XCTestCase {
    func client(_ answers: [(Int, String)]) -> JafariClient {
        StubProtocol.answers = answers
        StubProtocol.seen = []
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [StubProtocol.self]
        return JafariClient(endpoint: "http://127.0.0.1:9400", accessKey: "AK", secretKey: "SK",
                            session: URLSession(configuration: config))
    }

    func query(_ request: URLRequest) -> [String: String] {
        let items = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?.queryItems ?? []
        return Dictionary(uniqueKeysWithValues: items.map { ($0.name, $0.value ?? "") })
    }

    func testSearchPageSendsFiltersAndCursor() async throws {
        let c = client([(200, #"{"query":"big budget","mode":"text","next":"20.abc","results":[{"key":"a"}]}"#)])
        let page = try await c.searchPage("big budget", bucket: "b", mode: "keyword", limit: 20, intent: "document",
                                          after: "0.abc")
        XCTAssertEqual(page.next, "20.abc")
        XCTAssertEqual(page.results.first?["key"] as? String, "a")
        let request = StubProtocol.seen[0]
        XCTAssertEqual(request.url?.path, "/jtp/v1/search")
        XCTAssertEqual(query(request), ["q": "big budget", "bucket": "b", "mode": "keyword", "intent": "document",
                                        "limit": "20", "after": "0.abc"])
        XCTAssertTrue(request.value(forHTTPHeaderField: "Authorization")?.hasPrefix("AWS4-HMAC-SHA256 Credential=AK/") ?? false)
    }

    func testSearchAllFollowsCursors() async throws {
        let c = client([(200, #"{"results":[{"key":"a"},{"key":"b"}],"next":"2.f"}"#),
                        (200, #"{"results":[{"key":"c"}],"next":null}"#)])
        let all = try await c.searchAll("q", limit: 2)
        XCTAssertEqual(all.compactMap { $0["key"] as? String }, ["a", "b", "c"])
        XCTAssertNil(query(StubProtocol.seen[0])["after"])
        XCTAssertEqual(query(StubProtocol.seen[1])["after"], "2.f")
    }

    func testObjectHealthAddressesTheObject() async throws {
        let c = client([(200, #"{"status":"healthy","readable":true}"#),
                        (404, #"{"error":{"code":"NoSuchKey","message":"no such key","requestId":"R1","retryable":false}}"#)])
        let passport = try await c.objectHealth("b", "dir/a b.txt", versionId: "v1")
        XCTAssertEqual(passport["status"] as? String, "healthy")
        XCTAssertTrue(StubProtocol.seen[0].url!.absoluteString.hasPrefix("http://127.0.0.1:9400/jtp/v1/health/b/dir/a%20b.txt?"))
        XCTAssertEqual(query(StubProtocol.seen[0]), ["versionId": "v1"])
        do {
            _ = try await c.objectHealth("b", "gone")
            XCTFail("expected an error")
        } catch let e as JafariError {
            XCTAssertEqual(e.status, 404)
            XCTAssertEqual(e.code, "NoSuchKey")
            XCTAssertEqual(e.requestId, "R1")
        }
    }
}
