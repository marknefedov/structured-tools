// Derive exact rename positions using Go type identity, including test code.
package main

import (
	"encoding/json"
	"go/ast"
	"go/build"
	"go/importer"
	"go/parser"
	"go/token"
	"go/types"
	"io"
	"os"
	"os/exec"
	"strings"
)

func must(err error) {
	if err != nil {
		panic(err)
	}
}
func main() {
	pkg, e := build.Default.ImportDir(".", 0)
	must(e)
	fset := token.NewFileSet()
	var files []*ast.File
	for _, p := range append(pkg.GoFiles, pkg.TestGoFiles...) {
		f, e := parser.ParseFile(fset, p, nil, parser.SkipObjectResolution)
		must(e)
		files = append(files, f)
	}
	data, e := exec.Command("go", "list", "-deps", "-test", "-export", "-f", "{{.ImportPath}}\t{{.Export}}", ".").Output()
	must(e)
	paths := map[string]string{}
	for _, line := range strings.Split(string(data), "\n") {
		if name, p, ok := strings.Cut(line, "\t"); ok && p != "" {
			paths[name] = p
		}
	}
	config := types.Config{Importer: importer.ForCompiler(fset, "gc", func(n string) (io.ReadCloser, error) { return os.Open(paths[n]) })}
	inf := types.Info{Defs: map[*ast.Ident]types.Object{}, Uses: map[*ast.Ident]types.Object{}}
	pack, e := config.Check(pkg.Name, fset, files, &inf)
	must(e)
	type result struct {
		File      string
		Line, Col int
		Def       bool
	}
	ans := map[string][]result{}
	for _, k := range os.Args[1:] {
		parts := strings.Split(k, ".")
		owner := pack.Scope().Lookup(parts[0]).Type()
		member, _, _ := types.LookupFieldOrMethod(types.NewPointer(owner), true, pack, parts[1])
		if member == nil {
			panic(k)
		}
		for i, t := range []map[*ast.Ident]types.Object{inf.Defs, inf.Uses} {
			for id, ref := range t {
				if ref != member {
					continue
				}
				p := fset.PositionFor(id.Pos(), false)
				ans[k] = append(ans[k], result{p.Filename, p.Line, p.Column, i == 0})
			}
		}
	}
	must(json.NewEncoder(os.Stdout).Encode(ans))
}
