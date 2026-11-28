// Package jafari is the Jafari Storage SDK for Go: JTP delta transfer,
// resumable uploads, media manifests, adaptive delivery and prefetch
// budgets. Requests are signed with AWS SigV4 (service s3).
package jafari

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"

	"lukechampine.com/blake3"
)

// Error is a JTP error answer.
type Error struct {
	Status    int
	Code      string
	Message   string
	RequestID string
	Retryable bool
}

func (e *Error) Error() string { return fmt.Sprintf("%d %s: %s", e.Status, e.Code, e.Message) }

// Client talks to one Jafari Storage endpoint.
type Client struct {
	Endpoint    string
	AccessKey   string
	SecretKey   string
	Region      string
	Profile     Profile
	Concurrency int
	HTTP        *http.Client
	host        string
}

// New creates a client with the default chunking profile.
func New(endpoint, accessKey, secretKey string) (*Client, error) {
	u, err := url.Parse(endpoint)
	if err != nil {
		return nil, err
	}
	return &Client{
		Endpoint: strings.TrimRight(endpoint, "/"), AccessKey: accessKey, SecretKey: secretKey,
		Region: "us-east-1", Profile: DefaultProfile, Concurrency: 4,
		HTTP: &http.Client{Timeout: 5 * time.Minute}, host: u.Host,
	}, nil
}

// Do sends a signed request and returns the body (errors as *Error).
func (c *Client) Do(ctx context.Context, method, path string, query []Param, body []byte, contentType string) ([]byte, http.Header, error) {
	s := Sign(method, c.host, path, query, body, c.AccessKey, c.SecretKey, c.Region, 0, time.Now())
	u := c.Endpoint + path
	if s.Query != "" {
		u += "?" + s.Query
	}
	req, err := http.NewRequestWithContext(ctx, method, u, bytes.NewReader(body))
	if err != nil {
		return nil, nil, err
	}
	for k, v := range s.Headers {
		req.Header.Set(k, v)
	}
	if contentType != "" {
		req.Header.Set("content-type", contentType)
	}
	req.ContentLength = int64(len(body))
	resp, err := c.HTTP.Do(req)
	if err != nil {
		return nil, nil, err
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, nil, err
	}
	if resp.StatusCode >= 300 {
		var e struct {
			Error struct {
				Code, Message, RequestID string
				Retryable                bool
			} `json:"error"`
		}
		_ = json.Unmarshal(data, &e)
		apiErr := &Error{Status: resp.StatusCode, Code: e.Error.Code, Message: e.Error.Message, RequestID: e.Error.RequestID, Retryable: e.Error.Retryable || resp.StatusCode >= 500}
		if apiErr.Code == "" {
			apiErr.Code, apiErr.Message = "Unknown", string(data)
		}
		return nil, nil, apiErr
	}
	return data, resp.Header, nil
}

func (c *Client) call(ctx context.Context, method, path string, query []Param, in, out any) error {
	var body []byte
	ct := ""
	if in != nil {
		var err error
		if body, err = json.Marshal(in); err != nil {
			return err
		}
		ct = "application/json"
	}
	data, _, err := c.Do(ctx, method, path, query, body, ct)
	if err != nil || out == nil || len(data) == 0 {
		return err
	}
	return json.Unmarshal(data, out)
}

func objectPath(prefix, bucket, key string) string {
	return "/jtp/v1/" + prefix + "/" + bucket + "/" + URIEncode(key, true)
}

// CreateBucket creates a bucket (S3 CreateBucket).
func (c *Client) CreateBucket(ctx context.Context, bucket string) error {
	_, _, err := c.Do(ctx, "PUT", "/"+bucket, nil, nil, "")
	return err
}

// PutObject stores an object (S3 PutObject).
func (c *Client) PutObject(ctx context.Context, bucket, key string, data []byte, contentType string) error {
	_, _, err := c.Do(ctx, "PUT", "/"+bucket+"/"+URIEncode(key, true), nil, data, contentType)
	return err
}

// GetObject reads an object (S3 GetObject).
func (c *Client) GetObject(ctx context.Context, bucket, key string) ([]byte, error) {
	data, _, err := c.Do(ctx, "GET", "/"+bucket+"/"+URIEncode(key, true), nil, nil, "")
	return data, err
}

// Capabilities returns the JTP capability document.
func (c *Client) Capabilities(ctx context.Context) (map[string]any, error) {
	var out map[string]any
	return out, c.call(ctx, "GET", "/jtp/v1/capabilities", nil, nil, &out)
}

// Manifest returns the media manifest of an object.
func (c *Client) Manifest(ctx context.Context, bucket, key string) (map[string]any, error) {
	var out map[string]any
	return out, c.call(ctx, "GET", objectPath("manifests", bucket, key), nil, nil, &out)
}

// DeliveryOptions are client hints for adaptive delivery.
type DeliveryOptions struct {
	Width     int
	DPR       float64
	Formats   []string
	Variant   string
	VersionID string
	MaxBytes  int64
	Expires   time.Duration
}

// DeliveryURL returns a presigned adaptive-delivery URL.
func (c *Client) DeliveryURL(bucket, key string, o DeliveryOptions) string {
	var q []Param
	if o.Width > 0 {
		q = append(q, Param{"w", fmt.Sprint(o.Width)})
	}
	if o.DPR > 0 {
		q = append(q, Param{"dpr", fmt.Sprint(o.DPR)})
	}
	if len(o.Formats) > 0 {
		q = append(q, Param{"formats", strings.Join(o.Formats, ",")})
	}
	if o.Variant != "" {
		q = append(q, Param{"variant", o.Variant})
	}
	if o.VersionID != "" {
		q = append(q, Param{"versionId", o.VersionID})
	}
	if o.MaxBytes > 0 {
		q = append(q, Param{"maxBytes", fmt.Sprint(o.MaxBytes)})
	}
	if o.Expires <= 0 {
		o.Expires = time.Hour
	}
	path := objectPath("delivery", bucket, key)
	s := Sign("GET", c.host, path, q, nil, c.AccessKey, c.SecretKey, c.Region, o.Expires, time.Now())
	return c.Endpoint + path + "?" + s.Query
}

// PrefetchBudget is what a client may prefetch under the current load.
type PrefetchBudget struct {
	Mode           string `json:"mode"`
	BytesPerMinute int64  `json:"bytesPerMinute"`
	Concurrency    int    `json:"concurrency"`
	TTLSeconds     int    `json:"ttlSeconds"`
}

// Prefetch returns the server's prefetch budget.
func (c *Client) Prefetch(ctx context.Context) (PrefetchBudget, error) {
	var out PrefetchBudget
	return out, c.call(ctx, "GET", "/jtp/v1/prefetch", nil, nil, &out)
}

// SearchOptions narrows a search; Mode is text (alias keyword), semantic or
// hybrid, Type a content-type prefix, Limit the page size (1-100) and After
// the Next cursor of the previous page.
type SearchOptions struct {
	Bucket, Prefix, Mode, Type, Intent string
	Limit                              int
	After                              string
}

// SearchPage is one page of results; Next is empty on the last page.
type SearchPage struct {
	Query   string         `json:"query"`
	Mode    string         `json:"mode"`
	Results []SearchResult `json:"results"`
	Next    string         `json:"next"`
}

// SearchResult is one hit; matched terms in Snippet are wrapped in [ ].
type SearchResult struct {
	Bucket       string  `json:"bucket"`
	Key          string  `json:"key"`
	VersionID    string  `json:"versionId"`
	ContentType  string  `json:"contentType"`
	Intent       string  `json:"intent"`
	Size         int64   `json:"size"`
	LastModified string  `json:"lastModified"`
	Score        float64 `json:"score"`
	Snippet      string  `json:"snippet"`
}

// Search runs a full-text, semantic or hybrid search over the buckets the
// caller may list and returns one page of results.
func (c *Client) Search(ctx context.Context, q string, o SearchOptions) ([]SearchResult, error) {
	page, err := c.SearchPage(ctx, q, o)
	return page.Results, err
}

// SearchPage returns one page of a search; pass Next as After for the next.
func (c *Client) SearchPage(ctx context.Context, q string, o SearchOptions) (SearchPage, error) {
	query := []Param{{"q", q}}
	for _, p := range []Param{{"bucket", o.Bucket}, {"prefix", o.Prefix}, {"mode", o.Mode}, {"type", o.Type}, {"intent", o.Intent}, {"after", o.After}} {
		if p.Value != "" {
			query = append(query, p)
		}
	}
	if o.Limit > 0 {
		query = append(query, Param{"limit", fmt.Sprint(o.Limit)})
	}
	var out SearchPage
	err := c.call(ctx, "GET", "/jtp/v1/search", query, nil, &out)
	return out, err
}

// SearchAll returns every result of a search, page by page (up to the
// server's maxResults).
func (c *Client) SearchAll(ctx context.Context, q string, o SearchOptions) ([]SearchResult, error) {
	var all []SearchResult
	for {
		page, err := c.SearchPage(ctx, q, o)
		if err != nil {
			return all, err
		}
		all = append(all, page.Results...)
		if page.Next == "" {
			return all, nil
		}
		o.After = page.Next
	}
}

// ObjectHealth returns the health passport of an object (latest version
// unless versionID is set): status, verification, copies (JTP-SPEC §13).
func (c *Client) ObjectHealth(ctx context.Context, bucket, key, versionID string) (map[string]any, error) {
	var q []Param
	if versionID != "" {
		q = append(q, Param{"versionId", versionID})
	}
	var out map[string]any
	return out, c.call(ctx, "GET", objectPath("health", bucket, key), q, nil, &out)
}

// ChunkRef identifies a chunk by BLAKE3 and size.
type ChunkRef struct {
	Hash string `json:"hash"`
	Size int    `json:"size"`
}

// WriteOptions are object attributes for writes.
type WriteOptions struct {
	ContentType  string            `json:"contentType,omitempty"`
	Intent       string            `json:"intent,omitempty"`
	CacheControl string            `json:"cacheControl,omitempty"`
	Metadata     map[string]string `json:"metadata,omitempty"`
	Tags         map[string]string `json:"tags,omitempty"`
}

// DeltaResult reports a delta upload.
type DeltaResult struct {
	ETag           string `json:"etag"`
	VersionID      string `json:"versionId"`
	Size           int64  `json:"size"`
	Chunks         int    `json:"chunks"`
	UploadedChunks int    `json:"-"`
	UploadedBytes  int64  `json:"-"`
}

func hashHex(b []byte) string {
	sum := blake3.Sum256(b)
	return fmt.Sprintf("%x", sum[:])
}

func (c *Client) parallel(n int, fn func(i int) error) error {
	limit := c.Concurrency
	if limit < 1 {
		limit = 1
	}
	sem := make(chan struct{}, limit)
	var wg sync.WaitGroup
	var once sync.Once
	var first error
	for i := 0; i < n; i++ {
		wg.Add(1)
		sem <- struct{}{}
		go func(i int) {
			defer wg.Done()
			defer func() { <-sem }()
			if err := fn(i); err != nil {
				once.Do(func() { first = err })
			}
		}(i)
	}
	wg.Wait()
	return first
}

// UploadDelta uploads data sending only the chunks the server lacks.
func (c *Client) UploadDelta(ctx context.Context, bucket, key string, data []byte, opts WriteOptions) (DeltaResult, error) {
	cuts := Chunks(data, c.Profile)
	refs := make([]ChunkRef, len(cuts))
	for i, ch := range cuts {
		refs[i] = ChunkRef{hashHex(data[ch.Offset : ch.Offset+ch.Length]), ch.Length}
	}
	for attempt := 1; ; attempt++ {
		var answer struct{ Missing []int }
		if err := c.call(ctx, "POST", "/jtp/v1/chunks/query", nil, map[string]any{"bucket": bucket, "key": key, "chunks": refs}, &answer); err != nil {
			return DeltaResult{}, err
		}
		seen := map[string]bool{}
		var todo []int
		for _, i := range answer.Missing {
			if !seen[refs[i].Hash] {
				seen[refs[i].Hash] = true
				todo = append(todo, i)
			}
		}
		err := c.parallel(len(todo), func(j int) error {
			i := todo[j]
			ch := cuts[i]
			_, _, err := c.Do(ctx, "PUT", "/jtp/v1/chunks/"+refs[i].Hash, []Param{{"bucket", bucket}, {"key", key}}, data[ch.Offset:ch.Offset+ch.Length], "")
			return err
		})
		if err != nil {
			return DeltaResult{}, err
		}
		body := map[string]any{"bucket": bucket, "key": key, "chunks": refs}
		raw, _ := json.Marshal(opts)
		_ = json.Unmarshal(raw, &body)
		body["bucket"], body["key"], body["chunks"] = bucket, key, refs
		var out DeltaResult
		err = c.call(ctx, "POST", "/jtp/v1/delta/commit", nil, body, &out)
		if e, ok := err.(*Error); ok && e.Code == "InvalidPart" && attempt < 3 {
			continue
		}
		if err != nil {
			return DeltaResult{}, err
		}
		out.UploadedChunks = len(todo)
		for _, i := range todo {
			out.UploadedBytes += int64(refs[i].Size)
		}
		return out, nil
	}
}

// DeltaDownload reports a delta download.
type DeltaDownload struct {
	Data         []byte
	VersionID    string
	FetchedBytes int64
	ReusedBytes  int64
}

// DownloadDelta downloads an object fetching only chunks missing from local.
func (c *Client) DownloadDelta(ctx context.Context, bucket, key string, local []byte) (DeltaDownload, error) {
	var manifest struct {
		VersionID string     `json:"versionId"`
		Size      int64      `json:"size"`
		Chunks    []ChunkRef `json:"chunks"`
	}
	if err := c.call(ctx, "GET", objectPath("delta", bucket, key), nil, nil, &manifest); err != nil {
		return DeltaDownload{}, err
	}
	have := map[string][]byte{}
	for _, ch := range Chunks(local, c.Profile) {
		b := local[ch.Offset : ch.Offset+ch.Length]
		have[hashHex(b)] = b
	}
	var fetch []string
	seen := map[string]bool{}
	for _, ch := range manifest.Chunks {
		if _, ok := have[ch.Hash]; !ok && !seen[ch.Hash] {
			seen[ch.Hash] = true
			fetch = append(fetch, ch.Hash)
		}
	}
	var mu sync.Mutex
	var fetched int64
	err := c.parallel(len(fetch), func(i int) error {
		h := fetch[i]
		b, _, err := c.Do(ctx, "GET", "/jtp/v1/chunks/"+h, []Param{{"bucket", bucket}, {"key", key}, {"versionId", manifest.VersionID}}, nil, "")
		if err != nil {
			return err
		}
		if hashHex(b) != h {
			return fmt.Errorf("chunk %s failed verification", h)
		}
		mu.Lock()
		have[h] = b
		fetched += int64(len(b))
		mu.Unlock()
		return nil
	})
	if err != nil {
		return DeltaDownload{}, err
	}
	out := make([]byte, 0, manifest.Size)
	for _, ch := range manifest.Chunks {
		out = append(out, have[ch.Hash]...)
	}
	if int64(len(out)) != manifest.Size {
		return DeltaDownload{}, fmt.Errorf("assembled object has the wrong size")
	}
	return DeltaDownload{Data: out, VersionID: manifest.VersionID, FetchedBytes: fetched, ReusedBytes: manifest.Size - fetched}, nil
}

// Upload is a resumable upload session.
type Upload struct {
	c        *Client
	ID       string
	PartSize int
}

// Resumable starts a resumable upload.
func (c *Client) Resumable(ctx context.Context, bucket, key string, opts WriteOptions) (*Upload, error) {
	body := map[string]any{}
	raw, _ := json.Marshal(opts)
	_ = json.Unmarshal(raw, &body)
	body["bucket"], body["key"] = bucket, key
	var out struct {
		UploadID string `json:"uploadId"`
		PartSize int    `json:"partSize"`
	}
	if err := c.call(ctx, "POST", "/jtp/v1/uploads", nil, body, &out); err != nil {
		return nil, err
	}
	return &Upload{c, out.UploadID, out.PartSize}, nil
}

// Resume re-attaches to an upload started earlier.
func (c *Client) Resume(id string, partSize int) *Upload { return &Upload{c, id, partSize} }

// Received lists the part numbers the server has.
func (u *Upload) Received(ctx context.Context) ([]int, error) {
	var out struct {
		Parts []struct {
			PartNumber int `json:"partNumber"`
		} `json:"parts"`
	}
	if err := u.c.call(ctx, "GET", "/jtp/v1/uploads/"+u.ID, nil, nil, &out); err != nil {
		return nil, err
	}
	nums := make([]int, len(out.Parts))
	for i, p := range out.Parts {
		nums[i] = p.PartNumber
	}
	return nums, nil
}

// Part uploads one part.
func (u *Upload) Part(ctx context.Context, n int, data []byte) error {
	_, _, err := u.c.Do(ctx, "PUT", fmt.Sprintf("/jtp/v1/uploads/%s/parts/%d", u.ID, n), nil, data, "")
	return err
}

// Upload sends every part not yet received, then completes.
func (u *Upload) Upload(ctx context.Context, data []byte) (map[string]any, error) {
	got, err := u.Received(ctx)
	if err != nil {
		return nil, err
	}
	done := map[int]bool{}
	for _, n := range got {
		done[n] = true
	}
	for n, o := 1, 0; o < len(data); n, o = n+1, o+u.PartSize {
		if done[n] {
			continue
		}
		if err := u.Part(ctx, n, data[o:min(o+u.PartSize, len(data))]); err != nil {
			return nil, err
		}
	}
	return u.Complete(ctx)
}

// Complete assembles the received parts.
func (u *Upload) Complete(ctx context.Context) (map[string]any, error) {
	var out map[string]any
	return out, u.c.call(ctx, "POST", "/jtp/v1/uploads/"+u.ID+"/complete", nil, map[string]any{}, &out)
}

// Abort forgets the upload.
func (u *Upload) Abort(ctx context.Context) error {
	_, _, err := u.c.Do(ctx, "DELETE", "/jtp/v1/uploads/"+u.ID, nil, nil, "")
	return err
}
