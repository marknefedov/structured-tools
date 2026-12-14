package chi_test

import (
	"github.com/go-chi/chi/v5"
	"net/http"
	"net/http/httptest"
	"slices"
	"testing"
)

func m405Methods(t *testing.T, c *chi.Context, want ...string) {
	t.Helper()
	pub, ok := any(c).(interface{ AllowedMethods() []string })
	if !ok {
		t.Fatal("missing (*chi.Context).AllowedMethods() []string")
	}
	got := pub.AllowedMethods()
	if !slices.Equal(got, want) {
		t.Fatalf("AllowedMethods() = %q, want %q", got, want)
	}
	if len(got) > 0 {
		got[0] = "mutated"
	}
	if !slices.Equal(pub.AllowedMethods(), want) {
		t.Fatalf("mutation of returned values affected context, now %q", pub.AllowedMethods())
	}
}

func m405Router() *chi.Mux {
	chi.RegisterMethod("reindex")
	r := chi.NewRouter()
	ok := func(w http.ResponseWriter, req *http.Request) { w.WriteHeader(204) }
	r.Get("/files/42", ok)
	r.Post("/files/{id:[0-9]+}", ok)
	r.Get("/files/{file}", ok)
	r.MethodFunc("reindex", "/files/{file}", ok)
	r.Delete("/files/*", ok)
	r.Query("/else", ok)
	r.Get("/api/items", ok)
	r.Post("/api/orphan", ok)
	r.Get("/api/v2/b", ok)
	r.Route("/api", func(s chi.Router) {
		s.Post("/items", ok)
		s.Post("/v2/b", ok)
		s.Route("/v2", func(q chi.Router) { q.Patch("/b", ok) })
	})
	return r
}

func m405Request(r *chi.Mux, verb, path string) *httptest.ResponseRecorder {
	w := httptest.NewRecorder()
	r.ServeHTTP(w, httptest.NewRequest(verb, path, nil))
	return w
}

func TestExternalM405Custom(t *testing.T) {
	r := m405Router()
	var called int
	r.MethodNotAllowed(func(w http.ResponseWriter, req *http.Request) {
		called++
		m405Methods(t, chi.RouteContext(req.Context()), "DELETE", "GET", "POST", "REINDEX")
		w.Header().Set("X-Denied", "custom")
		w.WriteHeader(405)
	})
	w := m405Request(r, "PUT", "/files/42")
	if w.Code != 405 || called != 1 || w.Header().Get("X-Denied") != "custom" || len(w.Header().Values("Allow")) != 0 {
		t.Fatalf("wrong custom response: %v", w)
	}
}

func TestExternalM405Default(t *testing.T) {
	r := m405Router()
	for _, tc := range []struct {
		verb, path string
		code       int
		methods    []string
	}{
		{"PUT", "/files/42", 405, []string{"DELETE", "GET", "POST", "REINDEX"}},
		{"PATCH", "/files/a", 405, []string{"DELETE", "GET", "REINDEX"}},
		{"PUT", "/files/a/b", 405, []string{"DELETE"}},
		{"PATCH", "/else", 405, []string{"QUERY"}},
		{"M405UNKNOWN", "/files/42", 405, nil},
		{"PUT", "/bogus", 404, nil},
		{"POST", "/files/42", 204, nil},
	} {
		for i := 0; i < 8; i++ {
			w := m405Request(r, tc.verb, tc.path)
			if w.Code != tc.code || !slices.Equal(w.Header().Values("Allow"), tc.methods) {
				t.Fatalf("%s %s got %d %q, want %d %q", tc.verb, tc.path, w.Code, w.Header().Values("Allow"), tc.code, tc.methods)
			}
		}
	}
}

func TestExternalM405Lookup(t *testing.T) {
	r := m405Router()
	c := chi.NewRouteContext()
	m405Methods(t, c)
	c.URLParams.Add("scope", "existing")
	if r.Match(c, "PUT", "/files/42") {
		t.Fatal("unexpected match")
	}
	m405Methods(t, c, "DELETE", "GET", "POST", "REINDEX")
	if r.Find(c, "GET", "/else") != "" {
		t.Fatal("unexpected pattern")
	}
	m405Methods(t, c, "QUERY")
	if r.Find(c, "PATCH", "/absent") != "" {
		t.Fatal("expected miss")
	}
	m405Methods(t, c)
	if r.Find(c, "PUT", "/files/42") != "" {
		t.Fatal("unexpected match")
	}
	m405Methods(t, c, "DELETE", "GET", "POST", "REINDEX")
	if r.Match(c, "M405UNKNOWN", "/files/42") {
		t.Fatal("matched unknown method")
	}
	m405Methods(t, c)
	if !r.Match(c, "POST", "/files/42") {
		t.Fatal("lost POST")
	}
	m405Methods(t, c)
	if c.URLParam("scope") != "existing" || c.URLParam("id") != "42" {
		t.Fatalf("routing parameters lost on reuse: %+v", c.URLParams)
	}
}

func TestExternalM405Clone(t *testing.T) {
	r := m405Router()
	c := chi.NewRouteContext()
	r.Match(c, "PUT", "/files/42")
	copy := c.Clone()
	c.Reset()
	m405Methods(t, c)
	r.Find(c, "POST", "/else")
	m405Methods(t, c, "QUERY")
	m405Methods(t, copy, "DELETE", "GET", "POST", "REINDEX")
}

func TestExternalM405MountedLookup(t *testing.T) {
	r := m405Router()
	c := chi.NewRouteContext()
	if r.Match(c, "PUT", "/api/items") {
		t.Fatal("unexpected match")
	}
	m405Methods(t, c, "GET", "POST")
	if r.Find(c, "PUT", "/api/v2/b") != "" {
		t.Fatal("unexpected pattern")
	}
	m405Methods(t, c, "GET", "PATCH", "POST")
	if r.Find(c, "PATCH", "/api/v2/b") != "/api/v2/b" {
		t.Fatal("missing PATCH")
	}
	m405Methods(t, c)
	if r.Match(c, "GET", "/api/orphan") {
		t.Fatal("unexpected match")
	}
	m405Methods(t, c, "POST")
	if r.Match(c, "GET", "/api/none") {
		t.Fatal("unexpected match")
	}
	m405Methods(t, c)
}

func TestExternalM405MountedDispatch(t *testing.T) {
	for _, tc := range []struct {
		path    string
		methods []string
	}{
		{"/api/items", []string{"GET", "POST"}},
		{"/api/v2/b", []string{"GET", "PATCH", "POST"}},
		{"/api/orphan", []string{"POST"}},
	} {
		t.Run(tc.path, func(t *testing.T) {
			r := m405Router()
			w := m405Request(r, "PUT", tc.path)
			if w.Code != 405 || !slices.Equal(w.Header().Values("Allow"), tc.methods) {
				t.Fatalf("got %d %q, want 405 %q", w.Code, w.Header().Values("Allow"), tc.methods)
			}
			r.MethodNotAllowed(func(w http.ResponseWriter, req *http.Request) {
				m405Methods(t, chi.RouteContext(req.Context()), tc.methods...)
				w.WriteHeader(432)
			})
			if w := m405Request(r, "PUT", tc.path); w.Code != 432 {
				t.Fatalf("missing custom handler, got %d", w.Code)
			}
		})
	}
}

func TestExternalM405SuccessAndMiss(t *testing.T) {
	r := chi.NewRouter()
	called := 0
	check := func(w http.ResponseWriter, req *http.Request) {
		called++
		m405Methods(t, chi.RouteContext(req.Context()))
		w.WriteHeader(202)
	}
	r.Use(func(next http.Handler) http.Handler {
		return http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
			next.ServeHTTP(w, req)
			m405Methods(t, chi.RouteContext(req.Context()))
		})
	})
	r.NotFound(check)
	r.MethodNotAllowed(check)
	r.Get("/a/fixed", check)
	r.Post("/a/{id}", check)
	r.Delete("/a/*", check)
	r.Get("/b/fixed", check)
	r.Route("/b", func(s chi.Router) { s.Post("/fixed", check) })
	for i, tc := range [][2]string{{"POST", "/a/fixed"}, {"DELETE", "/a/fixed"}, {"POST", "/b/fixed"}, {"M405UNKNOWN", "/a/fixed"}, {"GET", "/missing"}} {
		if w := m405Request(r, tc[0], tc[1]); w.Code != 202 || called != i+1 {
			t.Fatalf("wrong handler %v", tc)
		}
	}
}
