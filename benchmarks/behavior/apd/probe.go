// Each check exercises public APIs in the supplied apd module.
package main

import (
	"fmt"
	"math"
	"os"
	"strings"

	"github.com/cockroachdb/apd/v3"
)

func check(ok bool, detail ...any) {
	if !ok {
		fmt.Fprintln(os.Stderr, detail...)
		os.Exit(1)
	}
}

func parse(s string) *apd.Decimal {
	d, _, err := apd.NewFromString(s)
	if err != nil {
		panic(err)
	}
	return d
}

func main() {
	switch os.Args[1] {
	case "1":
		b := apd.NewBigInt(7)
		b.Lsh(b, 200)
		b.Rsh(b, 200)
		d := apd.NewWithBigInt(b, -1)
		b.Lsh(b, 1)
		check(d.String() == "0.7", "coefficient after modifying constructor input", d)
	case "2":
		c := apd.BaseContext.WithPrecision(22)
		c.Rounding = apd.Round05Up
		for _, last := range []int64{0, 1, 5, 8, 9} {
			prefix := strings.Repeat("3", 21)
			d := parse(fmt.Sprintf("%s%d.1", prefix, last))
			_, err := c.Round(d, d)
			want := last
			if last == 0 || last == 5 {
				want++
			}
			check(err == nil && d.String() == fmt.Sprintf("%s%d", prefix, want), "05up", last, d, err)
		}
	case "3":
		c := apd.BaseContext.WithPrecision(2)
		c.Traps = apd.Inexact
		ed := apd.MakeErrDecimal(c)
		d := ed.Round(new(apd.Decimal), apd.New(123, -2))
		check(ed.Err() != nil && ed.Flags == apd.Inexact|apd.Rounded, "trapped rounding", d, ed.Err(), ed.Flags)
	case "4":
		var d apd.NullDecimal
		if err := d.Scan(float64(1000)); err != nil {
			panic(err)
		}
		val, err := d.Value()
		check(err == nil && val == "1E+3", "database round trip", val, err)
	case "5":
		for _, shift := range []uint{0, 200} {
			x := apd.New(-9, 0)
			x.Coeff.Lsh(&x.Coeff, shift)
			x.Coeff.Rsh(&x.Coeff, shift)
			var out apd.Decimal
			_, err := apd.BaseContext.Abs(&out, x)
			out.Coeff.Lsh(&out.Coeff, 1)
			check(err == nil && x.String() == "-9" && out.String() == "18", "absolute value and original", &out, x, err)
		}
	case "6":
		x := parse("2." + strings.Repeat("0", 128) + "1")
		var frac apd.Decimal
		x.Modf(x, &frac)
		check(x.String() == "2" && frac.Cmp(apd.New(1, -129)) == 0, "in-place split", x, &frac)
	case "7":
		for _, s := range []string{"-0.00", "0E+4", "Infinity", "-Infinity", "NaN", "sNaN", "-0.1"} {
			x := parse(s)
			check(x.IsZero() == (s == "-0.00" || s == "0E+4"), "zero classification", s)
		}
	case "8":
		c := apd.BaseContext.WithPrecision(2)
		c.Traps = 0
		ed := apd.MakeErrDecimal(c)
		d := ed.Round(new(apd.Decimal), apd.New(123, -2))
		c.Traps = apd.Inexact
		first := ed.Err()
		c.Traps = 0
		ed.Add(d, apd.New(1, 0), apd.New(1, 0))
		check(first != nil && ed.Err() == first && d.String() == "1.2", "error after disabling trap", first, ed.Err(), d)
	case "9":
		var d apd.Decimal
		for _, v := range []int64{math.MinInt64, -1, 0, 1, math.MaxInt64} {
			d.SetInt64(v)
			check(d.String() == fmt.Sprint(v), "signed input", v, &d)
		}
	case "10":
		x := parse("9223372036854775809.5")
		c := apd.BaseContext.WithPrecision(19)
		c.Rounding = apd.RoundHalfEven
		_, err := c.Round(x, x)
		check(err == nil && x.String() == "9223372036854775810", "large tie", x, err)
	default:
		panic("unknown case")
	}
}
