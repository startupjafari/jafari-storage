import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

public struct JafariError: Error, CustomStringConvertible {
    public let status: Int, code: String, message: String, requestId: String?, retryable: Bool
    public var description: String { "\(status) \(code): \(message)" }
}

public struct WriteOptions {
    public var contentType: String?, intent: String?, cacheControl: String?
    public var metadata: [String: String] = [:], tags: [String: String] = [:]
    public init(contentType: String? = nil, intent: String? = nil, cacheControl: String? = nil,
                metadata: [String: String] = [:], tags: [String: String] = [:]) {
        self.contentType = contentType; self.intent = intent; self.cacheControl = cacheControl
        self.metadata = metadata; self.tags = tags
    }
    var json: [String: Any] {
        var out: [String: Any] = [:]
        if let v = contentType { out["contentType"] = v }
        if let v = intent { out["intent"] = v }
        if let v = cacheControl { out["cacheControl"] = v }
        if !metadata.isEmpty { out["metadata"] = metadata }
        if !tags.isEmpty { out["tags"] = tags }
        return out
    }
}

/// One page of search results; `next` is the cursor of the following page (`nil` on the last one).
public struct SearchPage {
    public let results: [[String: Any]]
    public let next: String?
}

public struct DeltaUpload { public let etag: String, versionId: String?, size: Int, chunks: Int, uploadedChunks: Int, uploadedBytes: Int }
public struct DeltaDownload { public let data: [UInt8], versionId: String, fetchedBytes: Int, reusedBytes: Int }

/// Jafari Storage SDK for Swift: JTP delta transfer, resumable uploads,
/// media manifests, presigned adaptive delivery, prefetch budgets.
public final class JafariClient {
    public let endpoint: String
    let host: String, accessKey: String, secretKey: String, region: String
    public var profile: Profile
    let session: URLSession

    public init(endpoint: String, accessKey: String, secretKey: String, region: String = "us-east-1",
                profile: Profile = .default, session: URLSession = .shared) {
        self.endpoint = endpoint.hasSuffix("/") ? String(endpoint.dropLast()) : endpoint
        let url = URL(string: self.endpoint)!
        self.host = url.port.map { "\(url.host!):\($0)" } ?? url.host!
        self.accessKey = accessKey; self.secretKey = secretKey; self.region = region
        self.profile = profile; self.session = session
    }

    @discardableResult
    public func request(_ method: String, _ path: String, query: [(String, String)] = [], body: [UInt8] = [],
                        contentType: String? = nil) async throws -> (Int, [AnyHashable: Any], [UInt8]) {
        let signed = SigV4.sign(method: method, host: host, path: path, query: query, body: body,
                                accessKey: accessKey, secretKey: secretKey, region: region)
        var req = URLRequest(url: URL(string: endpoint + path + (signed.query.isEmpty ? "" : "?\(signed.query)"))!)
        req.httpMethod = method
        if !body.isEmpty { req.httpBody = Data(body) }
        for (k, v) in signed.headers { req.setValue(v, forHTTPHeaderField: k) }
        if let ct = contentType { req.setValue(ct, forHTTPHeaderField: "content-type") }
        let (data, response) = try await session.data(for: req)
        let http = response as! HTTPURLResponse
        if http.statusCode >= 300 {
            let e = (try? JSONSerialization.jsonObject(with: data) as? [String: Any])?["error"] as? [String: Any]
            throw JafariError(status: http.statusCode, code: e?["code"] as? String ?? "Unknown",
                              message: e?["message"] as? String ?? String(decoding: data, as: UTF8.self),
                              requestId: e?["requestId"] as? String, retryable: e?["retryable"] as? Bool ?? (http.statusCode >= 500))
        }
        return (http.statusCode, http.allHeaderFields, [UInt8](data))
    }

    func call(_ method: String, _ path: String, query: [(String, String)] = [], json: [String: Any]? = nil) async throws -> [String: Any] {
        let body = try json.map { [UInt8](try JSONSerialization.data(withJSONObject: $0)) } ?? []
        let (_, _, data) = try await request(method, path, query: query, body: body, contentType: json == nil ? nil : "application/json")
        if data.isEmpty { return [:] }
        return (try JSONSerialization.jsonObject(with: Data(data)) as? [String: Any]) ?? [:]
    }

    func objectPath(_ prefix: String, _ bucket: String, _ key: String) -> String {
        "/jtp/v1/\(prefix)/\(bucket)/\(SigV4.uriEncode(key, keepSlash: true))"
    }

    // ---- minimal S3 -----------------------------------------------------
    public func createBucket(_ bucket: String) async throws { try await request("PUT", "/\(bucket)") }
    public func putObject(_ bucket: String, _ key: String, _ data: [UInt8], contentType: String? = nil) async throws {
        try await request("PUT", "/\(bucket)/\(SigV4.uriEncode(key, keepSlash: true))", body: data, contentType: contentType)
    }
    public func getObject(_ bucket: String, _ key: String) async throws -> [UInt8] {
        try await request("GET", "/\(bucket)/\(SigV4.uriEncode(key, keepSlash: true))").2
    }

    // ---- discovery, media -----------------------------------------------
    public func capabilities() async throws -> [String: Any] { try await call("GET", "/jtp/v1/capabilities") }
    public func intents() async throws -> [String: Any] { try await call("GET", "/jtp/v1/intents") }
    public func manifest(_ bucket: String, _ key: String) async throws -> [String: Any] {
        try await call("GET", objectPath("manifests", bucket, key))
    }
    public func prefetchBudget() async throws -> [String: Any] { try await call("GET", "/jtp/v1/prefetch") }

    /// Full-text, semantic or hybrid search over the buckets the caller may list: one page of results.
    public func search(_ q: String, bucket: String? = nil, prefix: String? = nil, mode: String? = nil,
                       limit: Int? = nil, type: String? = nil, intent: String? = nil,
                       after: String? = nil) async throws -> [[String: Any]] {
        try await searchPage(q, bucket: bucket, prefix: prefix, mode: mode, limit: limit, type: type,
                             intent: intent, after: after).results
    }

    /// One page of a search. `mode` is `text` (alias `keyword`), `semantic` or `hybrid`; `type` a
    /// content-type prefix; pass `next` back as `after` for the following page.
    public func searchPage(_ q: String, bucket: String? = nil, prefix: String? = nil, mode: String? = nil,
                           limit: Int? = nil, type: String? = nil, intent: String? = nil,
                           after: String? = nil) async throws -> SearchPage {
        var query: [(String, String)] = [("q", q)]
        if let v = bucket { query.append(("bucket", v)) }
        if let v = prefix { query.append(("prefix", v)) }
        if let v = mode { query.append(("mode", v)) }
        if let v = type { query.append(("type", v)) }
        if let v = intent { query.append(("intent", v)) }
        if let v = limit { query.append(("limit", String(v))) }
        if let v = after { query.append(("after", v)) }
        let page = try await call("GET", "/jtp/v1/search", query: query)
        return SearchPage(results: page["results"] as? [[String: Any]] ?? [], next: page["next"] as? String)
    }

    /// Every result of a search, page by page (up to the server's `maxResults`).
    public func searchAll(_ q: String, bucket: String? = nil, prefix: String? = nil, mode: String? = nil,
                          limit: Int? = nil, type: String? = nil, intent: String? = nil) async throws -> [[String: Any]] {
        var all: [[String: Any]] = []
        var after: String? = nil
        repeat {
            let page = try await searchPage(q, bucket: bucket, prefix: prefix, mode: mode, limit: limit, type: type,
                                            intent: intent, after: after)
            all += page.results
            after = page.next
        } while after != nil
        return all
    }

    /// The health passport of an object: status, verification, copies (JTP-SPEC §13).
    public func objectHealth(_ bucket: String, _ key: String, versionId: String? = nil) async throws -> [String: Any] {
        try await call("GET", objectPath("health", bucket, key), query: versionId.map { [("versionId", $0)] } ?? [])
    }

    /// A presigned adaptive-delivery URL.
    public func deliveryURL(_ bucket: String, _ key: String, width: Int? = nil, dpr: Double? = nil, formats: [String] = [],
                            variant: String? = nil, versionId: String? = nil, expiresSeconds: Int = 3600) -> String {
        var q: [(String, String)] = []
        if let w = width { q.append(("w", String(w))) }
        if let d = dpr { q.append(("dpr", String(d))) }
        if !formats.isEmpty { q.append(("formats", formats.joined(separator: ","))) }
        if let v = variant { q.append(("variant", v)) }
        if let v = versionId { q.append(("versionId", v)) }
        let path = objectPath("delivery", bucket, key)
        let signed = SigV4.sign(method: "GET", host: host, path: path, query: q, accessKey: accessKey,
                                secretKey: secretKey, region: region, expiresSeconds: expiresSeconds)
        return "\(endpoint)\(path)?\(signed.query)"
    }

    // ---- delta transfer ---------------------------------------------------
    public func uploadDelta(_ bucket: String, _ key: String, _ data: [UInt8], options: WriteOptions = WriteOptions()) async throws -> DeltaUpload {
        let cuts = Cdc.chunks(data, profile)
        let refs = cuts.map { (hash: blake3Hex(data[$0.offset..<($0.offset + $0.length)]), size: $0.length) }
        let chunksJSON = refs.map { ["hash": $0.hash, "size": $0.size] as [String: Any] }
        var attempt = 0
        while true {
            attempt += 1
            let answer = try await call("POST", "/jtp/v1/chunks/query", json: ["bucket": bucket, "key": key, "chunks": chunksJSON])
            var seen = Set<String>()
            let todo = (answer["missing"] as? [Int] ?? []).filter { seen.insert(refs[$0].hash).inserted }
            try await withThrowingTaskGroup(of: Void.self) { group in
                for i in todo {
                    let c = cuts[i]
                    let bytes = Array(data[c.offset..<(c.offset + c.length)])
                    group.addTask {
                        try await self.request("PUT", "/jtp/v1/chunks/\(refs[i].hash)", query: [("bucket", bucket), ("key", key)], body: bytes)
                    }
                }
                try await group.waitForAll()
            }
            var body = options.json
            body["bucket"] = bucket; body["key"] = key; body["chunks"] = chunksJSON
            do {
                let done = try await call("POST", "/jtp/v1/delta/commit", json: body)
                return DeltaUpload(etag: done["etag"] as? String ?? "", versionId: done["versionId"] as? String,
                                   size: done["size"] as? Int ?? 0, chunks: refs.count, uploadedChunks: todo.count,
                                   uploadedBytes: todo.reduce(0) { $0 + refs[$1].size })
            } catch let e as JafariError where e.code == "InvalidPart" && attempt < 3 {
                continue
            }
        }
    }

    public func downloadDelta(_ bucket: String, _ key: String, local: [UInt8] = []) async throws -> DeltaDownload {
        let manifest = try await call("GET", objectPath("delta", bucket, key))
        let versionId = manifest["versionId"] as? String ?? ""
        var have: [String: [UInt8]] = [:]
        for c in Cdc.chunks(local, profile) {
            let bytes = Array(local[c.offset..<(c.offset + c.length)])
            have[blake3Hex(bytes[...])] = bytes
        }
        let wanted = (manifest["chunks"] as? [[String: Any]] ?? []).compactMap { $0["hash"] as? String }
        var fetch: [String] = []
        for h in wanted where have[h] == nil && !fetch.contains(h) { fetch.append(h) }
        var fetchedBytes = 0
        for h in fetch {
            let bytes = try await request("GET", "/jtp/v1/chunks/\(h)", query: [("bucket", bucket), ("key", key), ("versionId", versionId)]).2
            guard blake3Hex(bytes[...]) == h else { throw JafariError(status: 0, code: "ChunkCorrupted", message: h, requestId: nil, retryable: true) }
            have[h] = bytes
            fetchedBytes += bytes.count
        }
        let out = wanted.flatMap { have[$0]! }
        return DeltaDownload(data: out, versionId: versionId, fetchedBytes: fetchedBytes, reusedBytes: out.count - fetchedBytes)
    }

    // ---- resumable uploads ------------------------------------------------
    public func resumable(_ bucket: String, _ key: String, options: WriteOptions = WriteOptions()) async throws -> ResumableUpload {
        var body = options.json
        body["bucket"] = bucket; body["key"] = key
        let created = try await call("POST", "/jtp/v1/uploads", json: body)
        return ResumableUpload(client: self, id: created["uploadId"] as? String ?? "", partSize: created["partSize"] as? Int ?? 8 << 20)
    }

    public func resume(_ id: String, partSize: Int) -> ResumableUpload { ResumableUpload(client: self, id: id, partSize: partSize) }
}

public final class ResumableUpload {
    let client: JafariClient
    public let id: String, partSize: Int
    init(client: JafariClient, id: String, partSize: Int) { self.client = client; self.id = id; self.partSize = partSize }

    public func received() async throws -> [Int] {
        let status = try await client.call("GET", "/jtp/v1/uploads/\(id)")
        return (status["parts"] as? [[String: Any]] ?? []).compactMap { $0["partNumber"] as? Int }
    }

    public func part(_ number: Int, _ data: [UInt8]) async throws {
        try await client.request("PUT", "/jtp/v1/uploads/\(id)/parts/\(number)", body: data)
    }

    /// Upload everything not yet received, then complete.
    public func upload(_ data: [UInt8]) async throws -> [String: Any] {
        let done = Set(try await received())
        var n = 1, o = 0
        while o < data.count {
            if !done.contains(n) { try await part(n, Array(data[o..<min(o + partSize, data.count)])) }
            n += 1; o += partSize
        }
        return try await complete()
    }

    public func complete() async throws -> [String: Any] { try await client.call("POST", "/jtp/v1/uploads/\(id)/complete", json: [:]) }
    public func abort() async throws { try await client.request("DELETE", "/jtp/v1/uploads/\(id)") }
}
