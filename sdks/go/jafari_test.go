package jafari

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"strings"
	"testing"
	"time"
)

func TestCDCVectors(t *testing.T) {
	raw, err := os.ReadFile("../cdc-vectors.json")
	if err != nil {
		t.Fatal(err)
	}
	var v struct {
		Gear  []string
		Cases []struct {
			Name    string
			Seed    uint64
			Length  int
			Profile struct{ Min, Avg, Max int }
			Lengths []int
			Blake3  []string
		}
	}
	if err := json.Unmarshal(raw, &v); err != nil {
		t.Fatal(err)
	}
	if got := fmt.Sprintf("%016x", gear[255]); got != v.Gear[255] {
		t.Fatalf("gear[255] = %s, want %s", got, v.Gear[255])
	}
	for _, c := range v.Cases {
		data := TestData(c.Seed, c.Length)
		got := Chunks(data, Profile{c.Profile.Min, c.Profile.Avg, c.Profile.Max})
		if len(got) != len(c.Lengths) {
			t.Fatalf("%s: %d chunks, want %d", c.Name, len(got), len(c.Lengths))
		}
		for i, ch := range got {
			if ch.Length != c.Lengths[i] || hashHex(data[ch.Offset:ch.Offset+ch.Length]) != c.Blake3[i] {
				t.Fatalf("%s: chunk %d differs", c.Name, i)
			}
		}
	}
}

func TestPresignAWSExample(t *testing.T) {
	s := Sign("GET", "examplebucket.s3.amazonaws.com", "/test.txt", nil, nil,
		"AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "us-east-1",
		86400*time.Second, time.Date(2013, 5, 24, 0, 0, 0, 0, time.UTC))
	if !strings.Contains(s.Query, "X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404") {
		t.Fatal(s.Query)
	}
}

func TestEndToEnd(t *testing.T) {
	endpoint := os.Getenv("JAFARI_ENDPOINT")
	if endpoint == "" {
		t.Skip("JAFARI_ENDPOINT not set")
	}
	ctx := context.Background()
	c, _ := New(endpoint, os.Getenv("JAFARI_ACCESS_KEY"), os.Getenv("JAFARI_SECRET_KEY"))
	c.Profile = Profile{4096, 16384, 65536}
	caps, err := c.Capabilities(ctx)
	if err != nil || caps["features"].(map[string]any)["deltaTransfer"] != true {
		t.Fatal(caps, err)
	}
	bucket := fmt.Sprintf("go-%d", time.Now().UnixMilli())
	if err := c.CreateBucket(ctx, bucket); err != nil {
		t.Fatal(err)
	}
	v1 := TestData(41, 900_000)
	first, err := c.UploadDelta(ctx, bucket, "doc.bin", v1, WriteOptions{})
	if err != nil || first.UploadedChunks != first.Chunks {
		t.Fatal(first, err)
	}
	v2 := append([]byte(nil), v1...)
	copy(v2[400_000:], bytes.Repeat([]byte{9}, 40))
	second, err := c.UploadDelta(ctx, bucket, "doc.bin", v2, WriteOptions{ContentType: "application/octet-stream"})
	if err != nil || second.UploadedChunks > 2 {
		t.Fatal(second, err)
	}
	if got, _ := c.GetObject(ctx, bucket, "doc.bin"); !bytes.Equal(got, v2) {
		t.Fatal("object differs")
	}
	down, err := c.DownloadDelta(ctx, bucket, "doc.bin", v1)
	if err != nil || !bytes.Equal(down.Data, v2) || down.FetchedBytes > 200_000 {
		t.Fatal(down.FetchedBytes, err)
	}
	data := TestData(42, 500_000)
	up, err := c.Resumable(ctx, bucket, "clip.mov", WriteOptions{ContentType: "video/quicktime"})
	if err != nil {
		t.Fatal(err)
	}
	up = c.Resume(up.ID, 200_000)
	if err := up.Part(ctx, 1, data[:200_000]); err != nil {
		t.Fatal(err)
	}
	if got, _ := up.Received(ctx); len(got) != 1 {
		t.Fatal(got)
	}
	if out, err := up.Upload(ctx, data); err != nil || int(out["size"].(float64)) != len(data) {
		t.Fatal(out, err)
	}
	if err := c.PutObject(ctx, bucket, "a b.txt", []byte("hello"), "text/plain"); err != nil {
		t.Fatal(err)
	}
	resp, err := http.Get(c.DeliveryURL(bucket, "a b.txt", DeliveryOptions{}))
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != 200 || string(body) != "hello" || resp.Header.Get("x-jafari-prefetch") == "" {
		t.Fatal(resp.StatusCode, string(body))
	}
	if b, err := c.Prefetch(ctx); err != nil || b.Concurrency < 1 {
		t.Fatal(b, err)
	}
	var hits []SearchResult
	for i := 0; i < 100 && len(hits) == 0; i++ {
		if hits, err = c.Search(ctx, "hello", SearchOptions{Bucket: bucket, Mode: "text"}); err != nil {
			t.Fatal(err)
		}
		if len(hits) == 0 {
			time.Sleep(100 * time.Millisecond)
		}
	}
	if len(hits) == 0 || hits[0].Key != "a b.txt" {
		t.Fatal("search", hits)
	}

	for _, k := range []string{"p1.txt", "p2.txt", "p3.txt"} {
		if err := c.PutObject(ctx, bucket, "pages/"+k, []byte("paged words"), "text/plain"); err != nil {
			t.Fatal(err)
		}
	}
	var all []SearchResult
	for i := 0; i < 100 && len(all) < 3; i++ {
		if all, err = c.SearchAll(ctx, "paged", SearchOptions{Bucket: bucket, Mode: "keyword", Limit: 2}); err != nil {
			t.Fatal(err)
		}
		if len(all) < 3 {
			time.Sleep(100 * time.Millisecond)
		}
	}
	if len(all) != 3 {
		t.Fatal("search pages", all)
	}
	firstPage, err := c.SearchPage(ctx, "paged", SearchOptions{Bucket: bucket, Mode: "text", Limit: 2})
	if err != nil || len(firstPage.Results) != 2 || firstPage.Next == "" {
		t.Fatal(firstPage, err)
	}
	last, err := c.SearchPage(ctx, "paged", SearchOptions{Bucket: bucket, Mode: "text", Limit: 2, After: firstPage.Next})
	if err != nil || len(last.Results) != 1 || last.Next != "" {
		t.Fatal(last, err)
	}

	if caps["features"].(map[string]any)["objectHealth"] != true {
		t.Fatal("objectHealth not advertised")
	}
	passport, err := c.ObjectHealth(ctx, bucket, "a b.txt", "")
	if err != nil || passport["status"] != "healthy" || passport["readable"] != true {
		t.Fatal(passport, err)
	}
	if copies := passport["copies"].(map[string]any); copies["minimum"].(float64) < 1 {
		t.Fatal(passport)
	}
	if _, err := c.ObjectHealth(ctx, bucket, "missing.txt", ""); err == nil || err.(*Error).Status != 404 {
		t.Fatal("missing object", err)
	}
}
