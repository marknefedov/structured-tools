package csv

import (
	"io"
	"reflect"
	"strings"
	"testing"
)

func TestFrontierSpace(t *testing.T) {
	for _, tc := range []struct {
		input          string
		enabled, trim  bool
		comment, comma rune
		want           [][]string
	}{
		{"  #x\n#x\n  a\n", false, false, '#', ',', [][]string{{"  #x"}, {"  a"}}},
		{"  #x\n#x\n  a\n", false, true, '#', ',', [][]string{{"#x"}, {"a"}}},
		{"\n  #x\n#x\n  a\n", true, false, '#', ',', [][]string{{"  a"}}},
		{" \t#x\n  a\n  #end", true, true, '#', ',', [][]string{{"a"}}},
		{"  #x\n#x\n", true, false, 0, ',', [][]string{{"  #x"}, {"#x"}}},
		{"\u2003\t日gone\r\n \u00a0日x\n  \n 日", true, false, '日', ',', [][]string{{"  "}}},
		{"\t#x\n \t#y\n \n", true, false, '#', '\t', [][]string{{"", "#x"}, {" ", "#y"}, {" "}}},
		{"#x\n  #y\n\"#z\"\n", true, true, '#', ',', [][]string{{"#z"}}},
		{strings.Repeat(" ", 9000) + "#x\nok\n", true, false, '#', ',', [][]string{{"ok"}}},
	} {
		r := NewReader(strings.NewReader(tc.input))
		r.Comment, r.Comma, r.FieldsPerRecord = tc.comment, tc.comma, -1
		r.TrimCommentSpace, r.TrimLeadingSpace = tc.enabled, tc.trim
		got, err := r.ReadAll()
		if err != nil || !reflect.DeepEqual(got, tc.want) {
			t.Errorf("input %.40q got %#v err %v, want %#v", tc.input, got, err, tc.want)
		}
	}
}

func TestFrontierPosition(t *testing.T) {
	prefix := " \t# skip\r\n  a,b\r\n"
	text := prefix + " \u2003# skip\n\"x\n  # data\",z\n\t# final"
	r := NewReader(strings.NewReader(text))
	r.Comment, r.TrimCommentSpace, r.ReuseRecord = '#', true, true
	row, err := r.Read()
	if err != nil || !reflect.DeepEqual(row, []string{"  a", "b"}) || r.InputOffset() != int64(len(prefix)) {
		t.Fatalf("row=%q err=%v offset=%d", row, err, r.InputOffset())
	}
	if line, col := r.FieldPos(1); line != 2 || col != 5 {
		t.Fatalf("position %d:%d", line, col)
	}
	row, err = r.Read()
	if err != nil || !reflect.DeepEqual(row, []string{"x\n  # data", "z"}) {
		t.Fatalf("row=%q err=%v", row, err)
	}
	if line, col := r.FieldPos(1); line != 5 || col != 11 {
		t.Fatalf("position %d:%d", line, col)
	}
	if _, err = r.Read(); err != io.EOF || r.InputOffset() != int64(len(text)) {
		t.Errorf("EOF %v offset=%d", err, r.InputOffset())
	}
}
