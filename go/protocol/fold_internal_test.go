// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"bufio"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
)

// TestTheNameCaseTableIsTheRepositorys holds the embedded table to the repository's shared unicode/name-case-16.0.0.txt,
// mapping for mapping; go generate writes it again from that file.
func TestTheNameCaseTableIsTheRepositorys(t *testing.T) {
	file, err := os.Open(filepath.Join("..", "..", "unicode", "name-case-16.0.0.txt"))
	if err != nil {
		t.Fatalf("the shared table: %v", err)
	}
	defer file.Close()
	var want [][2]rune
	lines := bufio.NewScanner(file)
	for lines.Scan() {
		line := strings.TrimSpace(lines.Text())
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		from, to, _ := strings.Cut(line, ";")
		f, err1 := strconv.ParseUint(from, 16, 32)
		u, err2 := strconv.ParseUint(to, 16, 32)
		if err1 != nil || err2 != nil {
			t.Fatalf("the line %q", line)
		}
		want = append(want, [2]rune{rune(f), rune(u)})
	}
	if len(want) != len(nameCase) {
		t.Fatalf("%d mappings embedded, %d in the shared table", len(nameCase), len(want))
	}
	for i := range want {
		if nameCase[i] != want[i] {
			t.Fatalf("mapping %d is %X, the shared table's %X", i, nameCase[i], want[i])
		}
	}
}
