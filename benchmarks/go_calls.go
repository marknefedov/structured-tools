// Print the direct calls in the active Go installation's math/big package,
// including its internal tests. Build the key outside the agent workspace.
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
	"path/filepath"
	"reflect"
	"sort"
	"strings"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func main() {
	const path = "math/big"
	pkg, err := build.Default.Import(path, "", 0)
	check(err)
	fset := token.NewFileSet()
	var files []*ast.File
	for _, name := range append(pkg.GoFiles, pkg.TestGoFiles...) {
		f, err := parser.ParseFile(fset, filepath.Join(pkg.Dir, name), nil, 0)
		check(err)
		files = append(files, f)
	}
	data, err := exec.Command("go", "list", "-deps", "-test", "-export", "-f", "{{.ImportPath}} {{.Export}}", path).Output()
	check(err)
	paths := map[string]string{}
	for _, line := range strings.Split(string(data), "\n") {
		if fields := strings.Fields(line); len(fields) == 2 {
			paths[fields[0]] = fields[1]
		}
	}
	conf := types.Config{Importer: importer.ForCompiler(fset, "gc", func(path string) (io.ReadCloser, error) { return os.Open(paths[path]) })}
	info := types.Info{Selections: map[*ast.SelectorExpr]*types.Selection{}}
	_, err = conf.Check(path, fset, files, &info)
	check(err)
	out := map[string]map[string][]int{}
	for _, typ := range []string{"Int", "Float", "Rat"} {
		for _, method := range []string{"Mul", "Quo"} {
			out[typ+"."+method] = map[string][]int{}
		}
	}
	for _, f := range files {
		ast.Inspect(f, func(node ast.Node) bool {
			call, ok := node.(*ast.CallExpr)
			if !ok {
				return true
			}
			sel, ok := ast.Unparen(call.Fun).(*ast.SelectorExpr)
			if !ok {
				return true
			}
			s := info.Selections[sel]
			if s == nil {
				return true
			}
			fn, ok := s.Obj().(*types.Func)
			if !ok || fn.Pkg() == nil || fn.Pkg().Path() != path {
				return true
			}
			sig := fn.Type().(*types.Signature)
			recv := types.TypeString(sig.Recv().Type(), func(*types.Package) string { return "" })
			rows, ok := out[strings.TrimPrefix(recv, "*")+"."+fn.Name()]
			if !ok {
				return true
			}
			p := fset.PositionFor(sel.Sel.Pos(), false)
			file := filepath.Base(p.Filename)
			rows[file] = append(rows[file], p.Line)
			return true
		})
	}
	for _, m := range out {
		for _, rows := range m {
			sort.Ints(rows)
		}
	}
	if len(os.Args) == 1 {
		check(json.NewEncoder(os.Stdout).Encode(out))
		return
	}
	if len(os.Args) != 2 {
		panic("expected at most one answer file")
	}
	raw, err := os.ReadFile(os.Args[1])
	check(err)
	var answer map[string]map[string][]int
	check(json.Unmarshal(raw, &answer))
	for _, m := range answer {
		for _, rows := range m {
			sort.Ints(rows)
		}
	}
	if !reflect.DeepEqual(answer, out) {
		panic("answer differs from type-checked calls")
	}
	println("exact")
}
