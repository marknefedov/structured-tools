// Build as a single file inside a prepared chi checkout.
package main

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"

	"github.com/go-chi/chi/v5"
	"github.com/go-chi/chi/v5/middleware"
)

func marker(text string) http.HandlerFunc {
	return func(w http.ResponseWriter, _ *http.Request) {
		fmt.Fprint(w, text)
	}
}

func wrap(text string) func(http.Handler) http.Handler {
	return func(next http.Handler) http.Handler {
		return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			fmt.Fprint(w, text)
			next.ServeHTTP(w, r)
		})
	}
}

func serve(h http.Handler, method, path string) string {
	out := httptest.NewRecorder()
	h.ServeHTTP(out, httptest.NewRequest(method, path, nil))
	return fmt.Sprintf("%d:%s", out.Code, out.Body.String())
}

func want(got, expected string) {
	if got != expected {
		fmt.Fprintf(os.Stderr, "expected %q, got %q\n", expected, got)
		os.Exit(1)
	}
}

func main() {
	r := chi.NewRouter()
	switch os.Args[1] {
	case "1":
		parent := r.With()
		for i := 0; i < 10; i++ {
			parent.Use(wrap("p"))
			if len(parent.Middlewares()) < cap(parent.Middlewares()) {
				break
			}
		}
		if len(parent.Middlewares()) == cap(parent.Middlewares()) {
			os.Exit(2)
		}
		left, right := parent.With(wrap("L")), parent.With(wrap("R"))
		left.Get("/left", marker("!"))
		right.Get("/right", marker("!"))
		prefix := "200:" + strings.Repeat("p", len(parent.Middlewares()))
		want(serve(r, "GET", "/right"), prefix+"R!")
		want(serve(r, "GET", "/left"), prefix+"L!")
	case "2":
		r.Get("/{x:[a-z]+}/details", marker("letters"))
		r.Get("/{id:[0-9]+}/details", marker("digits"))
		want(serve(r, "GET", "/13/details"), "200:digits")
		want(serve(r, "GET", "/abc/details"), "200:letters")
	case "3":
		r.Route("/api", func(child chi.Router) {
			child.Get("/item", func(w http.ResponseWriter, req *http.Request) {
				fmt.Fprintf(w, "%q %q", req.PathValue("*"), chi.URLParam(req, "*"))
			})
		})
		want(serve(r, "GET", "/api/item"), "200:\"\" \"\"")
	case "4":
		r.Route("/v1", func(api chi.Router) {
			api.Route("/books", func(books chi.Router) {
				books.Get("/{id}", marker("get"))
			})
		})
		r.MethodNotAllowed(func(w http.ResponseWriter, _ *http.Request) {
			w.WriteHeader(http.StatusMethodNotAllowed)
			fmt.Fprint(w, "root")
		})
		want(serve(r, "POST", "/v1/books/22"), "405:root")
	case "5":
		want(chi.NewRouteContext().URLParam("id"), "")
		r.Route("/authors/{id}", func(author chi.Router) {
			author.Get("/books/{id}", func(w http.ResponseWriter, req *http.Request) {
				fmt.Fprint(w, chi.URLParam(req, "id"))
			})
		})
		want(serve(r, "GET", "/authors/22/books/14"), "200:14")
	case "6":
		r.Get("/{n}µs", marker("duration"))
		c := chi.NewRouteContext()
		want(r.Find(c, "GET", "/20µs"), "/{n}µs")
		want(c.URLParam("n"), "20")
	case "7":
		r.Route("/api", func(child chi.Router) {
			child.Get("/item", marker("one"))
			child.Get("//item", marker("two"))
		})
		want(serve(r, "GET", "/api/item"), "200:one")
		want(serve(r, "GET", "/api//item"), "200:two")
	case "8":
		r.With(wrap("a"), wrap("b")).NotFound(marker("missing"))
		want(serve(r, "GET", "/missing"), "200:abmissing")
		h := chi.Chain(wrap("prefix")).HandlerFunc(marker("body"))
		want(serve(h.(*chi.ChainHandler).Endpoint, "GET", "/"), "200:body")
	case "9":
		r.HandleFunc("/users/{id}", marker("all"))
		r.Get("/users/{id}", marker("specific"))
		want(serve(r, "GET", "/users/1"), "200:specific")
		want(serve(r, "POST", "/users/1"), "200:all")
	case "10":
		h := middleware.Maybe(wrap("tag-"), func(req *http.Request) bool {
			return req.Method == "GET"
		})(marker("next"))
		want(serve(h, "GET", "/"), "200:tag-next")
		want(serve(h, "POST", "/"), "200:next")
		want(serve(h, "GET", "/"), "200:tag-next")
	default:
		os.Exit(2)
	}
}
