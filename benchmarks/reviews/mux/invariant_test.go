package mux_test

import (
	"net/http/httptest"
	"testing"

	"github.com/gorilla/mux"
)

func TestReviewHeaderValues(t *testing.T) {
	req := httptest.NewRequest("GET", "/", nil)
	req.Header.Add("X-Tag", "red")
	req.Header.Add("X-Tag", "blue")
	for _, tc := range []struct {
		name  string
		route *mux.Route
		want  bool
	}{
		{"literal_first", new(mux.Route).Headers("x-tag", "red"), true},
		{"literal_later", new(mux.Route).Headers("X-Tag", "blue"), true},
		{"literal_absent", new(mux.Route).Headers("X-Tag", "green"), false},
		{"regex_later", new(mux.Route).HeadersRegexp("x-tag", "^blue$"), true},
		{"present", new(mux.Route).Headers("x-tag", ""), true},
		{"missing", new(mux.Route).Headers("x-missing", ""), false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := tc.route.Match(req, &mux.RouteMatch{}); got != tc.want {
				t.Fatalf("Match returned %t, want %t", got, tc.want)
			}
		})
	}
}
