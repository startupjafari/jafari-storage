package jafari

import (
	"context"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
)

// fake answers each request with the next canned (status, body) pair and
// records the requests.
func fake(t *testing.T, answers ...[2]string) (*Client, *[]*http.Request) {
	t.Helper()
	var seen []*http.Request
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seen = append(seen, r)
		answer := answers[0]
		answers = answers[1:]
		w.Header().Set("content-type", "application/json")
		if answer[0] != "200" {
			w.WriteHeader(http.StatusNotFound)
		}
		_, _ = w.Write([]byte(answer[1]))
	}))
	t.Cleanup(srv.Close)
	c, err := New(srv.URL, "AK", "SK")
	if err != nil {
		t.Fatal(err)
	}
	return c, &seen
}

func TestSearchPageSendsFiltersAndCursor(t *testing.T) {
	c, seen := fake(t, [2]string{"200", `{"query":"big budget","mode":"text","next":"20.abc","results":[{"key":"a","intent":"document"}]}`})
	page, err := c.SearchPage(context.Background(), "big budget", SearchOptions{Bucket: "b", Mode: "keyword", Intent: "document", Limit: 20, After: "0.abc"})
	if err != nil || page.Next != "20.abc" || page.Results[0].Key != "a" || page.Results[0].Intent != "document" {
		t.Fatal(page, err)
	}
	r := (*seen)[0]
	want := url.Values{"q": {"big budget"}, "bucket": {"b"}, "mode": {"keyword"}, "intent": {"document"}, "limit": {"20"}, "after": {"0.abc"}}
	if r.URL.Path != "/jtp/v1/search" || r.URL.Query().Encode() != want.Encode() {
		t.Fatal(r.URL)
	}
	if !strings.HasPrefix(r.Header.Get("Authorization"), "AWS4-HMAC-SHA256 Credential=AK/") {
		t.Fatal(r.Header)
	}
}

func TestSearchAllFollowsCursors(t *testing.T) {
	c, seen := fake(t,
		[2]string{"200", `{"results":[{"key":"a"},{"key":"b"}],"next":"2.f"}`},
		[2]string{"200", `{"results":[{"key":"c"}],"next":null}`},
	)
	all, err := c.SearchAll(context.Background(), "q", SearchOptions{Limit: 2})
	if err != nil || len(all) != 3 || all[2].Key != "c" {
		t.Fatal(all, err)
	}
	if (*seen)[0].URL.Query().Has("after") || (*seen)[1].URL.Query().Get("after") != "2.f" {
		t.Fatal((*seen)[0].URL, (*seen)[1].URL)
	}
}

func TestObjectHealthAddressesTheObject(t *testing.T) {
	c, seen := fake(t,
		[2]string{"200", `{"status":"healthy","readable":true}`},
		[2]string{"404", `{"error":{"code":"NoSuchKey","message":"no such key","requestId":"R1","retryable":false}}`},
	)
	passport, err := c.ObjectHealth(context.Background(), "b", "dir/a b.txt", "v1")
	if err != nil || passport["status"] != "healthy" {
		t.Fatal(passport, err)
	}
	if r := (*seen)[0]; r.URL.EscapedPath() != "/jtp/v1/health/b/dir/a%20b.txt" || r.URL.Query().Get("versionId") != "v1" {
		t.Fatal(r.URL)
	}
	_, err = c.ObjectHealth(context.Background(), "b", "gone", "")
	if e, ok := err.(*Error); !ok || e.Status != 404 || e.Code != "NoSuchKey" || e.RequestID != "R1" {
		t.Fatal(err)
	}
}
