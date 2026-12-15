package check_test

import (
	"fmt"
	a "github.com/cockroachdb/apd/v3"
	"strings"
	"testing"
)

func want(digits string, exp int, negative bool, f byte) string {
	sign := ""
	if negative {
		sign = "-"
	}
	adj := len(digits) - 1 + exp
	if f == 'f' || ((f == 'g' || f == 'G') && exp <= 0 && (adj >= -6 || (digits == "0" && exp >= -2000))) {
		if exp >= 0 {
			return sign + digits + strings.Repeat("0", exp)
		}
		if adj < 0 {
			return sign + "0." + strings.Repeat("0", -adj-1) + digits
		}
		return sign + digits[:adj+1] + "." + digits[adj+1:]
	}
	if f == 'g' {
		f = 'e'
	}
	if f == 'G' {
		f = 'E'
	}
	if len(digits) > 1 {
		digits = digits[:1] + "." + digits[1:]
	}
	return fmt.Sprintf("%s%s%c%+d", sign, digits, f, adj)
}
func TestScale(t *testing.T) {
	var d a.Decimal
	for _, m := range []string{"12.3400", "000.0100", "1.20", "0.0", "1", "1.", ".99", "102.03", "9.030000000000000000000000000000000010"} {
		left, right, _ := strings.Cut(m, ".")
		digits := strings.TrimLeft(left+right, "0")
		if digits == "" {
			digits = "0"
		}
		for _, exp := range []int{-2001, -2000, -1999, -13, -7, -6, -5, -2, -1, 0, 1, 3, 7, 18} {
			for _, sign := range []string{"-", "+", ""} {
				input := fmt.Sprintf("%s%sE%+d", sign, m, exp+len(right))
				out, c, err := d.SetString(input)
				if err != nil || c != 0 || out != &d || d.Form != a.Finite || d.Coeff.String() != digits || int(d.Exponent) != exp || d.Negative != (sign == "-") {
					t.Fatalf("bad parse %q", input)
				}
				for _, f := range []byte("fEeGg") {
					w := want(digits, exp, d.Negative, f)
					if d.Text(f) != w || string(d.Append([]byte("prev"), f)) != "prev"+w || f == 'G' && d.String() != w {
						t.Fatalf("%s format %c", input, f)
					}
				}
			}
		}
	}
	for _, s := range []string{"NaN", "-Infinity", "sNaN", "-0", "0.000"} {
		if _, _, err := d.SetString(s); err != nil || d.String() != s {
			t.Errorf("wrong output %s", s)
		}
	}
}
