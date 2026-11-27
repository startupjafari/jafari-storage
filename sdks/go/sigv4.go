package jafari

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"sort"
	"strconv"
	"strings"
	"time"
)

const emptySHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"

// URIEncode encodes as SigV4 requires (RFC 3986 unreserved kept).
func URIEncode(s string, keepSlash bool) string {
	var b strings.Builder
	for i := 0; i < len(s); i++ {
		c := s[i]
		switch {
		case c >= 'A' && c <= 'Z', c >= 'a' && c <= 'z', c >= '0' && c <= '9', c == '-', c == '_', c == '.', c == '~':
			b.WriteByte(c)
		case c == '/' && keepSlash:
			b.WriteByte(c)
		default:
			b.WriteString("%" + strings.ToUpper(hex.EncodeToString([]byte{c})))
		}
	}
	return b.String()
}

// Param is one query parameter.
type Param struct{ Name, Value string }

func canonicalQuery(params []Param) string {
	pairs := make([][2]string, len(params))
	for i, p := range params {
		pairs[i] = [2]string{URIEncode(p.Name, false), URIEncode(p.Value, false)}
	}
	sort.Slice(pairs, func(i, j int) bool {
		if pairs[i][0] != pairs[j][0] {
			return pairs[i][0] < pairs[j][0]
		}
		return pairs[i][1] < pairs[j][1]
	})
	parts := make([]string, len(pairs))
	for i, p := range pairs {
		parts[i] = p[0] + "=" + p[1]
	}
	return strings.Join(parts, "&")
}

func mac(key []byte, data string) []byte {
	h := hmac.New(sha256.New, key)
	h.Write([]byte(data))
	return h.Sum(nil)
}

// Signed is the outcome of signing: headers to send and the query string.
type Signed struct {
	Headers map[string]string
	Query   string
}

// Sign signs a request (presigned when expires > 0). path must be encoded.
func Sign(method, host, path string, query []Param, body []byte, accessKey, secretKey, region string, expires time.Duration, now time.Time) Signed {
	stamp := now.UTC().Format("20060102T150405Z")
	date := stamp[:8]
	scope := date + "/" + region + "/s3/aws4_request"
	params := append([]Param(nil), query...)
	var payload string
	headers := map[string]string{"host": host}
	if expires > 0 {
		payload = "UNSIGNED-PAYLOAD"
		params = append(params,
			Param{"X-Amz-Algorithm", "AWS4-HMAC-SHA256"},
			Param{"X-Amz-Credential", accessKey + "/" + scope},
			Param{"X-Amz-Date", stamp},
			Param{"X-Amz-Expires", strconv.FormatInt(int64(expires/time.Second), 10)},
			Param{"X-Amz-SignedHeaders", "host"},
		)
	} else {
		payload = emptySHA256
		if len(body) > 0 {
			sum := sha256.Sum256(body)
			payload = hex.EncodeToString(sum[:])
		}
		headers["x-amz-content-sha256"] = payload
		headers["x-amz-date"] = stamp
	}
	names := make([]string, 0, len(headers))
	for n := range headers {
		names = append(names, n)
	}
	sort.Strings(names)
	var canonHeaders strings.Builder
	for _, n := range names {
		canonHeaders.WriteString(n + ":" + strings.TrimSpace(headers[n]) + "\n")
	}
	canonical := strings.Join([]string{method, path, canonicalQuery(params), canonHeaders.String(), strings.Join(names, ";"), payload}, "\n")
	digest := sha256.Sum256([]byte(canonical))
	toSign := strings.Join([]string{"AWS4-HMAC-SHA256", stamp, scope, hex.EncodeToString(digest[:])}, "\n")
	key := mac(mac(mac(mac([]byte("AWS4"+secretKey), date), region), "s3"), "aws4_request")
	signature := hex.EncodeToString(mac(key, toSign))
	if expires > 0 {
		params = append(params, Param{"X-Amz-Signature", signature})
		return Signed{Headers: map[string]string{}, Query: canonicalQuery(params)}
	}
	delete(headers, "host")
	headers["authorization"] = "AWS4-HMAC-SHA256 Credential=" + accessKey + "/" + scope +
		", SignedHeaders=" + strings.Join(names, ";") + ", Signature=" + signature
	return Signed{Headers: headers, Query: canonicalQuery(params)}
}
