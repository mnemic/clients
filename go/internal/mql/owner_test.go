// SPDX-License-Identifier: Apache-2.0

package mql_test

import (
	"go/ast"
	"go/parser"
	"go/token"
	"io/fs"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
)

// commentReaders lists every place outside this package that spells a comment's delimiter the way a scanner of MQL
// text does: a string literal that is a delimiter alone, "--", "/*" or "*/", the character '*', or a conjunction that
// compares two characters with '-' or with '/' and '*'. A literal that holds more, a statement a test sends, is no
// scanner's, and '-' alone is a sign or a separator. The command line of mnemic-codegen, which is no MQL text, spells
// "--" as the end of its options, so that literal alone is no reader's in its files (commandLines).
func commentReaders(t *testing.T, root string) []string {
	t.Helper()
	var found []string
	err := filepath.WalkDir(root, func(path string, d fs.DirEntry, err error) error {
		switch {
		case err != nil:
			return err
		case d.IsDir() && (d.Name() == "testdata" || filepath.ToSlash(path) == filepath.ToSlash(filepath.Join(root, "internal", "mql"))):
			return filepath.SkipDir
		case d.IsDir() || !strings.HasSuffix(path, ".go"):
			return nil
		}
		files := token.NewFileSet()
		file, err := parser.ParseFile(files, path, nil, 0)
		if err != nil {
			return err
		}
		report := func(n ast.Node, what string) {
			found = append(found, files.Position(n.Pos()).String()+": "+what)
		}
		relative, err := filepath.Rel(root, path)
		if err != nil {
			return err
		}
		commandLine := commandLines[filepath.ToSlash(relative)]
		ast.Inspect(file, func(n ast.Node) bool {
			switch n := n.(type) {
			case *ast.BasicLit:
				value, _ := strconv.Unquote(n.Value)
				switch {
				case n.Kind == token.STRING && value == "--" && commandLine:
				case n.Kind == token.STRING && (value == "--" || value == "/*" || value == "*/"):
					report(n, "the delimiter "+n.Value)
				case n.Kind == token.CHAR && value == "*":
					report(n, "the character "+n.Value)
				}
			case *ast.BinaryExpr:
				if n.Op != token.LAND {
					break
				}
				left, right := comparedWith(n.X), comparedWith(n.Y)
				if left == '-' && right == '-' || left == '/' && right == '*' {
					report(n, "two characters compared with a comment's opener")
				}
			}
			return true
		})
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return found
}

// commandLines are the files, relative to the module's root, that read and test mnemic-codegen's command line, whose
// "--" ends its options and opens no comment.
var commandLines = map[string]bool{"codegen/cli.go": true, "codegen/cli_test.go": true}

// comparedWith is the character an x == 'c' comparison tests for, or 0.
func comparedWith(e ast.Expr) rune {
	compare, ok := ast.Unparen(e).(*ast.BinaryExpr)
	if !ok || compare.Op != token.EQL {
		return 0
	}
	for _, side := range []ast.Expr{compare.X, compare.Y} {
		if lit, ok := side.(*ast.BasicLit); ok && lit.Kind == token.CHAR {
			value, _ := strconv.Unquote(lit.Value)
			if r := []rune(value); len(r) == 1 {
				return r[0]
			}
		}
	}
	return 0
}

// TestTheScannerIsTheOneReaderOfComments holds the module, the OpenTelemetry module, the tests and the code generator
// to one scanner of MQL text, Scanner: the operation name, the subscription's keyword, the builder and the scripted
// engine read statements through it, so a line comment ends at a CR as at an LF and block comments nest alike
// everywhere. A reader of its own would spell a comment's delimiters, which this test finds, and it finds each shape
// in a planted file first.
func TestTheScannerIsTheOneReaderOfComments(t *testing.T) {
	planted := t.TempDir()
	source := "package planted\n\nimport \"strings\"\n\nfunc lead(s string, i int) bool {\n" +
		"\treturn strings.HasPrefix(s, \"--\") || s[i] == '-' && s[i+1] == '-' || s[i] == '/' && s[i+1] == '*' || s[i] == '*'\n}\n"
	if err := os.WriteFile(filepath.Join(planted, "planted.go"), []byte(source), 0o644); err != nil {
		t.Fatal(err)
	}
	// The "--", the two conjunctions and both '*', the opener's and the one alone.
	if found := commentReaders(t, planted); len(found) != 5 {
		t.Fatalf("the planted reader's shapes, found as %q", found)
	}
	root := filepath.Join("..", "..")
	if _, err := os.Stat(filepath.Join(root, "go.mod")); err != nil {
		t.Fatal(err)
	}
	if found := commentReaders(t, root); len(found) != 0 {
		t.Fatalf("MQL text read past Scanner:\n%s", strings.Join(found, "\n"))
	}
}

// spaceTests are the language's own tests of white space, each of which skips characters MQL reads as tokens of their
// own, U+0085 and U+00A0 among them, and the protocol's White_Space test, which is for text a page calls blank.
var spaceTests = map[string]bool{"unicode.IsSpace": true, "strings.TrimSpace": true, "strings.Fields": true,
	"bytes.TrimSpace": true, "bytes.Fields": true, "protocol.IsWhiteSpace": true}

// spaceReaders lists every call outside this package and the protocol's own of a space test spaceTests names, in the
// production files under root: a reader of statement text skips the six characters MQL skips through IsSpace and
// TrimSpace (syntax.md#white-space), and a reader of text a page calls blank tests it with protocol.IsBlank, so no
// production file has a use for another.
func spaceReaders(t *testing.T, root string) []string {
	t.Helper()
	var found []string
	err := filepath.WalkDir(root, func(path string, d fs.DirEntry, err error) error {
		slashed := filepath.ToSlash(path)
		switch {
		case err != nil:
			return err
		case d.IsDir() && (d.Name() == "testdata" || slashed == filepath.ToSlash(filepath.Join(root, "internal", "mql"))):
			return filepath.SkipDir
		case d.IsDir() || !strings.HasSuffix(path, ".go") || strings.HasSuffix(path, "_test.go"):
			return nil
		}
		files := token.NewFileSet()
		file, err := parser.ParseFile(files, path, nil, 0)
		if err != nil {
			return err
		}
		ast.Inspect(file, func(n ast.Node) bool {
			selector, ok := n.(*ast.SelectorExpr)
			if !ok {
				return true
			}
			if pkg, ok := selector.X.(*ast.Ident); ok && spaceTests[pkg.Name+"."+selector.Sel.Name] {
				found = append(found, files.Position(n.Pos()).String()+": "+pkg.Name+"."+selector.Sel.Name)
			}
			return true
		})
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return found
}

// TestNoReaderTestsSpaceItsOwnWay holds the module, the OpenTelemetry module and the code generator to the two rules
// of white space (conventions.md#white-space): statement text skips U+0020 and U+0009 to U+000D through this
// package, and blank text is judged by the White_Space set through protocol.IsBlank. It finds each call in a planted
// file first.
func TestNoReaderTestsSpaceItsOwnWay(t *testing.T) {
	planted := t.TempDir()
	source := "package planted\n\nimport (\n\t\"strings\"\n\t\"unicode\"\n\n\t\"mnemic.io/go/protocol\"\n)\n\n" +
		"func lead(s string) bool {\n\treturn strings.TrimSpace(s) == \"\" || unicode.IsSpace(rune(s[0])) || " +
		"protocol.IsWhiteSpace(rune(s[0])) || len(strings.Fields(s)) > 1\n}\n"
	if err := os.WriteFile(filepath.Join(planted, "planted.go"), []byte(source), 0o644); err != nil {
		t.Fatal(err)
	}
	if found := spaceReaders(t, planted); len(found) != 4 {
		t.Fatalf("the planted reader's space tests, found as %q", found)
	}
	if found := spaceReaders(t, filepath.Join("..", "..")); len(found) != 0 {
		t.Fatalf("white space tested past IsSpace, TrimSpace and protocol.IsBlank:\n%s", strings.Join(found, "\n"))
	}
}
