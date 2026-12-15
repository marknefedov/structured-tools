package check_test

import (
	"go/ast"
	"go/parser"
	"go/token"
	"math/big"
	"math/rand"
	"os"
	"path/filepath"
	"testing"

	u "github.com/holiman/uint256"
)

func TestSharedConversion(t *testing.T) {
	f, err := parser.ParseFile(token.NewFileSet(), filepath.Join(os.Getenv("CANDIDATE_DIR"), "decimal.go"), nil, 0)
	if err != nil {
		t.Fatal(err)
	}
	for _, imp := range f.Imports {
		if imp.Path.Value == "\"math/big\"" {
			t.Fatal("fixed width required")
		}
	}
	seen := map[string]bool{}
	for _, d := range f.Decls {
		m, ok := d.(*ast.FuncDecl)
		if !ok || m.Recv == nil {
			continue
		}
		name := m.Name.Name
		if name != "Dec" && name != "PrettyDec" && name != "decimalDigits" {
			continue
		}
		typ, ptr := m.Recv.List[0].Type.(*ast.StarExpr)
		if !ptr {
			t.Fatal(name, "requires a pointer receiver")
		}
		id, ok := typ.X.(*ast.Ident)
		if !ok || id.Name != "Int" {
			continue
		}
		seen[name] = true
		calls, loops := map[string]int{}, 0
		ast.Inspect(m.Body, func(node ast.Node) bool {
			switch n := node.(type) {
			case *ast.ForStmt, *ast.RangeStmt:
				loops++
			case *ast.CallExpr:
				switch fun := n.Fun.(type) {
				case *ast.SelectorExpr:
					calls[fun.Sel.Name]++
				case *ast.Ident:
					calls[fun.Name]++
				}
			}
			return true
		})
		if name == "Dec" && (calls["IsUint64"] == 0 || calls["FormatUint"] == 0) {
			t.Error("missing direct uint64 fast path")
		}
		if name == "decimalDigits" {
			if calls["udivrem"] != 1 || loops == 0 {
				t.Error("shared conversion needs a loop and a single udivrem site")
			}
		} else if calls["decimalDigits"] == 0 || loops != 0 || calls["udivrem"] != 0 {
			t.Error(name, "must delegate")
		}
	}
	for _, n := range []string{"Dec", "PrettyDec", "decimalDigits"} {
		if !seen[n] {
			t.Error("missing", n)
		}
	}
}

func TestDigits(t *testing.T) {
	check := func(x u.Int) {
		orig := x
		bytes := x.Bytes32()
		want := new(big.Int).SetBytes(bytes[:]).String()
		if got := x.Dec(); got != want {
			t.Fatalf("Dec want %s got %s", want, got)
		}
		for _, sep := range []byte{0, ',', '0', 0xff, '_'} {
			var grouped []byte
			for i := range want {
				if i != 0 && (len(want)-i)%3 == 0 {
					grouped = append(grouped, sep)
				}
				grouped = append(grouped, want[i])
			}
			if got := x.PrettyDec(sep); got != string(grouped) {
				t.Fatalf("separator %d want %q got %q", sep, grouped, got)
			}
			if x != orig {
				t.Fatal("changed input")
			}
		}
	}
	check(u.Int{})
	check(u.Int{^uint64(0)})
	check(*new(u.Int).SetAllOne())
	p := big.NewInt(1)
	for i := 0; i <= 77; i++ {
		for _, delta := range []int64{-1, 0, 1, 7} {
			n := new(big.Int).Add(p, big.NewInt(delta))
			check(*new(u.Int).SetBytes(n.Bytes()))
		}
		p.Mul(p, big.NewInt(10))
	}
	rng := rand.New(rand.NewSource(43001))
	for i := 0; i < 256; i++ {
		check(u.Int{rng.Uint64(), rng.Uint64(), rng.Uint64(), rng.Uint64()})
	}
}
