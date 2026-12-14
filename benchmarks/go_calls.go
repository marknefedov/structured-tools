// Print direct calls in math/big or, with -apd Set or -apd Cmp, the
// current apd checkout. Internal tests count. Keep keys outside agent workspaces.
package main

import (
	"encoding/json"
	"flag"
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
	method := flag.String("apd", "", "audit apd Set or Cmp in the working directory")
	flag.Parse()
	path := "math/big"
	receivers, methods := []string{"Int", "Float", "Rat"}, []string{"Mul", "Quo"}
	var pkg *build.Package
	var err error
	if *method == "" {
		pkg, err = build.Default.Import(path, "", 0)
	} else {
		if *method != "Set" && *method != "Cmp" {
			panic("expected Set or Cmp")
		}
		path = "github.com/cockroachdb/apd/v3"
		pkg, err = build.Default.ImportDir(".", 0)
		receivers, methods = []string{"BigInt", "Decimal"}, []string{*method}
	}
	check(err)
	fset := token.NewFileSet()
	var files []*ast.File
	for _, name := range append(pkg.GoFiles, pkg.TestGoFiles...) {
		f, err := parser.ParseFile(fset, filepath.Join(pkg.Dir, name), nil, 0)
		check(err)
		files = append(files, f)
	}
	data, err := exec.Command("go", "list", "-deps", "-test", "-export", "-f", "{{.ImportPath}}\t{{.Export}}", path).Output()
	check(err)
	paths := map[string]string{}
	for _, line := range strings.Split(string(data), "\n") {
		if name, export, ok := strings.Cut(line, "\t"); ok && export != "" {
			paths[name] = export
		}
	}
	conf := types.Config{Importer: importer.ForCompiler(fset, "gc", func(path string) (io.ReadCloser, error) { return os.Open(paths[path]) })}
	info := types.Info{Selections: map[*ast.SelectorExpr]*types.Selection{}}
	_, err = conf.Check(path, fset, files, &info)
	check(err)
	out := map[string]map[string][]int{}
	for _, typ := range receivers {
		for _, method := range methods {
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
	if flag.NArg() == 0 {
		check(json.NewEncoder(os.Stdout).Encode(out))
		return
	}
	if flag.NArg() != 1 {
		panic("expected at most one answer file")
	}
	raw, err := os.ReadFile(flag.Arg(0))
	check(err)
	var answer map[string]map[string][]int
	check(json.Unmarshal(raw, &answer))
	if *method == "" {
		for _, m := range answer {
			for _, rows := range m {
				sort.Ints(rows)
			}
		}
	}
	if !reflect.DeepEqual(answer, out) {
		panic("answer differs from type-checked calls")
	}
	println("exact")
}
