import Crypto
import Foundation

/// AWS Signature Version 4 (service s3), header and presigned forms.
public enum SigV4 {
    static let emptySHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"

    public static func uriEncode(_ value: String, keepSlash: Bool = false) -> String {
        var out = ""
        for b in value.utf8 {
            let c = Character(UnicodeScalar(b))
            if c.isASCII && (c.isLetter || c.isNumber || "-_.~".contains(c)) || (keepSlash && c == "/") {
                out.append(c)
            } else {
                out += String(format: "%%%02X", b)
            }
        }
        return out
    }

    static func hex<D: Sequence>(_ bytes: D) -> String where D.Element == UInt8 {
        bytes.map { String(format: "%02x", $0) }.joined()
    }

    public static func sha256Hex(_ data: [UInt8]) -> String { hex(SHA256.hash(data: data)) }

    static func canonicalQuery(_ params: [(String, String)]) -> String {
        params.map { (uriEncode($0.0), uriEncode($0.1)) }
            .sorted { $0.0 != $1.0 ? $0.0 < $1.0 : $0.1 < $1.1 }
            .map { "\($0.0)=\($0.1)" }
            .joined(separator: "&")
    }

    public struct Signed { public let headers: [String: String]; public let query: String }

    public static func sign(
        method: String, host: String, path: String, query: [(String, String)] = [], body: [UInt8] = [],
        accessKey: String, secretKey: String, region: String = "us-east-1",
        expiresSeconds: Int? = nil, now: Date = Date()
    ) -> Signed {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(identifier: "UTC")
        formatter.dateFormat = "yyyyMMdd'T'HHmmss'Z'"
        let stamp = formatter.string(from: now)
        let date = String(stamp.prefix(8))
        let scope = "\(date)/\(region)/s3/aws4_request"
        var params = query
        var headers = ["host": host]
        let payload: String
        if let expires = expiresSeconds {
            payload = "UNSIGNED-PAYLOAD"
            params += [
                ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"), ("X-Amz-Credential", "\(accessKey)/\(scope)"),
                ("X-Amz-Date", stamp), ("X-Amz-Expires", String(expires)), ("X-Amz-SignedHeaders", "host"),
            ]
        } else {
            payload = body.isEmpty ? emptySHA256 : sha256Hex(body)
            headers["x-amz-content-sha256"] = payload
            headers["x-amz-date"] = stamp
        }
        let names = headers.keys.sorted()
        let canonical = [
            method, path, canonicalQuery(params),
            names.map { "\($0):\(headers[$0]!.trimmingCharacters(in: .whitespaces))\n" }.joined(),
            names.joined(separator: ";"), payload,
        ].joined(separator: "\n")
        let toSign = ["AWS4-HMAC-SHA256", stamp, scope, sha256Hex(Array(canonical.utf8))].joined(separator: "\n")
        func mac(_ key: [UInt8], _ data: String) -> [UInt8] {
            Array(HMAC<SHA256>.authenticationCode(for: Array(data.utf8), using: SymmetricKey(data: key)))
        }
        let key = mac(mac(mac(mac(Array("AWS4\(secretKey)".utf8), date), region), "s3"), "aws4_request")
        let signature = hex(mac(key, toSign))
        if expiresSeconds != nil {
            params.append(("X-Amz-Signature", signature))
            return Signed(headers: [:], query: canonicalQuery(params))
        }
        var out = headers
        out.removeValue(forKey: "host")
        out["authorization"] = "AWS4-HMAC-SHA256 Credential=\(accessKey)/\(scope), SignedHeaders=\(names.joined(separator: ";")), Signature=\(signature)"
        return Signed(headers: out, query: canonicalQuery(params))
    }
}
