// Run in the pinned uint256 checkout. Resolve uses by declaration identity.
package main

import (
	"encoding/json"
	"go/ast"
	"go/build"
	"go/importer"
	"go/parser"
	"go/token"
	"go/types"
	"os"
	"sort"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func main() {
	pkg, err := build.Default.ImportDir(".", 0)
	check(err)
	if pkg.Name != "uint256" || len(pkg.CgoFiles) > 0 {
		panic("expected the uint256 Go package")
	}
	fset := token.NewFileSet()
	var files []*ast.File
	var defs []*ast.FuncDecl
	direct := map[*ast.Ident]bool{}
	for _, filename := range append(pkg.GoFiles, pkg.TestGoFiles...) {
		f, err := parser.ParseFile(fset, filename, nil, parser.SkipObjectResolution)
		check(err)
		files = append(files, f)
		ast.Inspect(f, func(n ast.Node) bool {
			switch n := n.(type) {
			case *ast.FuncDecl:
				if filename == "uint256.go" && n.Recv != nil {
					defs = append(defs, n)
				}
			case *ast.CallExpr:
				if expr, ok := ast.Unparen(n.Fun).(*ast.SelectorExpr); ok {
					direct[expr.Sel] = true
				}
			}
			return true
		})
	}
	cfg := types.Config{Importer: importer.Default()}
	info := types.Info{Defs: map[*ast.Ident]types.Object{}, Uses: map[*ast.Ident]types.Object{}}
	checked, err := cfg.Check("github.com/holiman/uint256", fset, files, &info)
	check(err)
	target := types.NewPointer(checked.Scope().Lookup("Int").Type())
	targets := map[types.Object]string{}
	out := map[string]map[string]map[string][]int{}
	for _, name := range []string{"Add", "Mul", "Lsh", "Uint64"} {
		out[name] = map[string]map[string][]int{"calls": {}, "other": {}}
	}
	for _, f := range defs {
		fn := info.Defs[f.Name].(*types.Func)
		if _, ok := out[fn.Name()]; ok && types.Identical(fn.Type().(*types.Signature).Recv().Type(), target) {
			targets[fn] = fn.Name()
		}
	}
	if len(targets) != len(out) {
		panic("missing target declaration")
	}
	for id, obj := range info.Uses {
		name, ok := targets[obj]
		if !ok {
			continue
		}
		category := "other"
		if direct[id] {
			category = "calls"
		}
		p := fset.PositionFor(id.Pos(), false)
		group := out[name][category]
		group[p.Filename] = append(group[p.Filename], p.Line)
	}
	for _, methods := range out {
		for _, group := range methods {
			for _, lines := range group {
				sort.Ints(lines)
			}
		}
	}
	check(json.NewEncoder(os.Stdout).Encode(out))
}
