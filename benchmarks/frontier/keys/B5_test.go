package printer

import (
	"bytes"
	"go/ast"
	"go/parser"
	"go/token"
	"path/filepath"
	"strings"
	"testing"
)

// Compile the new internal contract, including all option types.
var _ func(*printer, []ast.Expr, exprListOptions) = (*printer).exprList
var _ = exprListOptions{prev: token.NoPos, next: token.NoPos, mode: exprListMode(0),
	depth: int(1), incomplete: bool(false)}

func TestFrontierCallers(t *testing.T) {
	files, err := filepath.Glob("*.go")
	if err != nil {
		t.Fatal(err)
	}
	found := 0
	fs := token.NewFileSet()
	for _, file := range files {
		if strings.HasSuffix(file, "_test.go") {
			continue
		}
		tree, err := parser.ParseFile(fs, file, nil, 0)
		if err != nil {
			t.Fatal(err)
		}
		ast.Inspect(tree, func(n ast.Node) bool {
			call, ok := n.(*ast.CallExpr)
			if !ok {
				return true
			}
			sel, ok := call.Fun.(*ast.SelectorExpr)
			if !ok || sel.Sel.Name != "exprList" {
				return true
			}
			found++
			if len(call.Args) != 2 {
				t.Fatalf("signature at %s", fs.Position(call.Pos()))
			}
			opts, ok := call.Args[1].(*ast.CompositeLit)
			if !ok {
				t.Fatalf("options literal at %s", fs.Position(call.Pos()))
			}
			for _, value := range opts.Elts {
				if _, ok := value.(*ast.KeyValueExpr); !ok {
					t.Errorf("unkeyed option at %s", fs.Position(value.Pos()))
				}
			}
			return true
		})
	}
	if found == 0 {
		t.Fatal("no migrated callers")
	}
}

// Golden strings emitted by the pinned, unmodified printer on the same ASTs.
func TestFrontierFiltered(t *testing.T) {
	cases := []struct{ source, want string }{
		{"T{}", "T{/* contains filtered or unexported fields */}"},
		{"T{A: 1}", "T{A: 1, /* contains filtered or unexported fields */}"},
		{"T{\n A: 1,\n B: 2,\n}", "T{\n\tA:\t1,\n\tB:\t2,\n\t// contains filtered or unexported fields\n}"},
		{"T{\n}", "T{\n\t// contains filtered or unexported fields\n}"},
		{"f(a,\nb...,\n)", "f(a,\n\tb...,\n)"},
	}
	for _, tc := range cases {
		fs := token.NewFileSet()
		expr, err := parser.ParseExprFrom(fs, "", tc.source, parser.ParseComments)
		if err != nil {
			t.Fatal(err)
		}
		if lit, ok := expr.(*ast.CompositeLit); ok {
			lit.Incomplete = true
		}
		var buf bytes.Buffer
		if err := Fprint(&buf, fs, expr); err != nil {
			t.Fatal(err)
		}
		if got := buf.String(); got != tc.want {
			t.Errorf("%q => %q, want %q", tc.source, got, tc.want)
		}
	}
}
