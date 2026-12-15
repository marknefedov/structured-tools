package check_test

import (
	"compress/flate"
	"compress/gzip"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"testing"

	"github.com/go-chi/chi/v5/middleware"
)

func TestNegotiation(t *testing.T) {
	c := middleware.NewCompressor(5, "application/*", "text/plain")
	c.SetEncoder("COMPRESS", func(w io.Writer, level int) io.Writer { return w })
	check := func(fields []string, content, prior, want string) {
		t.Helper()
		const body = "a repeated body for testing\n"
		request := httptest.NewRequest("GET", "/export", nil)
		for _, s := range fields {
			request.Header.Add("Accept-Encoding", s)
		}
		w := httptest.NewRecorder()
		c.Handler(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", content)
			w.Header().Set("Content-Length", fmt.Sprint(len(body)))
			w.Header().Add("Vary", "Origin")
			w.Header().Add("Vary", "Accept-Language")
			if prior != "" {
				w.Header().Set("Content-Encoding", prior)
			}
			io.WriteString(w, body)
		})).ServeHTTP(w, request)
		h := w.Result().Header
		if got := h.Get("Content-Encoding"); got != want {
			t.Fatalf("%v got %q want %q", fields, got, want)
		}
		encoded := prior == "" && want != ""
		vary := h.Values("Vary")
		if !slices.Contains(vary, "Origin") || !slices.Contains(vary, "Accept-Language") || slices.Contains(vary, "Accept-Encoding") != encoded {
			t.Fatalf("%v vary=%v", fields, vary)
		}
		length := fmt.Sprint(len(body))
		if encoded {
			length = ""
		}
		if h.Get("Content-Length") != length {
			t.Fatalf("%v content length", fields)
		}
		var stream io.Reader = w.Body
		if encoded && want == "gzip" {
			gz, err := gzip.NewReader(w.Body)
			if err != nil {
				t.Fatal(err)
			}
			defer gz.Close()
			stream = gz
		} else if encoded && want == "deflate" {
			z := flate.NewReader(w.Body)
			defer z.Close()
			stream = z
		}
		out, err := io.ReadAll(stream)
		if err != nil || string(out) != body {
			t.Fatalf("%v body=%q err=%v", fields, out, err)
		}
	}
	for _, tc := range []struct {
		fields []string
		want   string
	}{
		{[]string{"gzip", "gzip;q=0, deflate"}, "deflate"},
		{[]string{"gzip;q=0", "GZip", "deflate"}, "deflate"},
		{[]string{"x-gzip;q=0,gzip;q=0.1,deflate;q=1.0"}, "gzip"},
		{[]string{"x-gzip;q=1", "gzip;q=0"}, ""},
		{[]string{"gzip;q=0.0000, x-gzip"}, "gzip"},
		{[]string{"gzip;q=0.0001, deflate;q=1"}, "deflate"},
		{[]string{"x-gzip, x-gzip;q=0"}, ""},
		{[]string{"GZIP;q=1.1, DEFLATE; Q = 0.001"}, "deflate"},
		{[]string{"*", "x-Gzip"}, "gzip"},
		{[]string{"*", "gzip; q=1; bad=0"}, ""},
		{[]string{"deflate, gzip", "x-compress ; q=0.001"}, "compress"},
		{[]string{"X-COMPRESS;Q=0, Compress"}, "compress"},
		{[]string{"x-compress", "compress;q=0, gzip"}, "gzip"},
		{[]string{"X-Gzip", "x-gzip; q=0.000, gzip;q=.5"}, ""},
		{[]string{"", "DeFlAtE , GZip; q = 1."}, "gzip"},
		{nil, ""},
	} {
		check(tc.fields, "Application/JSON; charset=utf-8", "", tc.want)
	}
	check([]string{"gzip"}, "text/plain", "", "gzip")
	check([]string{"gzip"}, "image/jpeg", "", "")
	check([]string{"gzip"}, "text/plain", "br", "br")
}
