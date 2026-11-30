// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"testing"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
)

// TestKitNamesWritten writes every written name of names.json as its text and refuses every refused name.
func TestKitNamesWritten(t *testing.T) {
	var names struct {
		Written []struct{ Case, Name, Text string } `json:"written"`
		Refused []struct{ Case, Name string }       `json:"refused"`
	}
	kit.Read(t, "names.json", &names)
	if len(names.Written) == 0 || len(names.Refused) == 0 {
		t.Fatal("names.json holds no written or no refused name")
	}
	for _, v := range names.Written {
		t.Run("written/"+v.Case, func(t *testing.T) {
			if got, err := mnemic.QuoteName(v.Name); err != nil || got != v.Text {
				t.Fatalf("written as %q (%v), not %q", got, err, v.Text)
			}
		})
	}
	for _, v := range names.Refused {
		t.Run("refused/"+v.Case, func(t *testing.T) {
			if got, err := mnemic.QuoteName(v.Name); err == nil {
				t.Fatalf("written as %q", got)
			}
		})
	}
}

// TestQuoteName writes every name MQL reads between brackets, each ] doubled, and refuses only a name MQL reads as
// none: empty, white space alone, holding NUL or not UTF-8.
func TestQuoteName(t *testing.T) {
	for name, want := range map[string]string{
		"Orders": "[Orders]", "ä ö": "[ä ö]", " lead": "[ lead]", "a;b--c": "[a;b--c]", "x[y]z": "[x[y]]z]",
		"a'b]c'": "[a'b]]c']", "it''s": "[it''s]", "Core.Billing": "[Core.Billing]", "[]": "[[]]]", "'[]'": "['[]]']",
		"O'Brien": "[O'Brien]", "a]]b": "[a]]]]b]", "]": "[]]]", "[": "[[]", "it'''s": "[it'''s]", "x\ny": "[x\ny]",
	} {
		got, err := mnemic.QuoteName(name)
		if err != nil || got != want {
			t.Errorf("%q: %q %v, want %q", name, got, err, want)
		}
	}
	for _, name := range []string{"", " ", "　\t", "a\x00b", string([]byte{0xff}), string([]byte{0xed, 0xa0, 0x80})} {
		if got, err := mnemic.QuoteName(name); err == nil {
			t.Errorf("%q was written as %s", name, got)
		}
	}
}

// TestBuilder places values only where a parameter may stand, and each as a parameter.
func TestBuilder(t *testing.T) {
	text, args, err := new(mnemic.Builder).
		Text("FROM ").Name("Shop", "Orders").
		Text(" WHERE [Total] > ").Value(7).
		Text(" AND [Note] = 'it''s @p1' AND [Code] = @p1 -- @p9\n AND [Id] IN (").Value("a").Text(", ").Value("b").Text(")").
		Build()
	if err != nil {
		t.Fatal(err)
	}
	if want := "FROM [Shop].[Orders] WHERE [Total] > @p2 AND [Note] = 'it''s @p1' AND [Code] = @p1 -- @p9\n AND [Id] IN (@p3, @p4)"; text != want {
		t.Fatalf("the text\n %s\nwant\n %s", text, want)
	}
	if len(args) != 3 || args[0] != mnemic.Named("p2", 7) || args[1] != mnemic.Named("p3", "a") || args[2] != mnemic.Named("p4", "b") {
		t.Fatalf("the arguments %v", args)
	}
	inner := new(mnemic.Builder).Text("[Qty] > ").Value(int32(2))
	text, args, err = new(mnemic.Builder).Text("FROM [A].[B] WHERE ").Append(inner).Text(" AND [Qty] < ").Value(int32(9)).Build()
	if err != nil || text != "FROM [A].[B] WHERE [Qty] > @p1 AND [Qty] < @p2" || len(args) != 2 {
		t.Fatalf("a composed statement: %q %v %v", text, args, err)
	}
	refused := map[string]*mnemic.Builder{
		"a value in a string":          new(mnemic.Builder).Text("FROM [A].[B] WHERE [N] = '").Value(1).Text("'"),
		"a value in a bracketed name":  new(mnemic.Builder).Text("FROM [A].[").Value(1).Text("]"),
		"a value in a line comment":    new(mnemic.Builder).Text("FROM [A].[B] -- ").Value(1),
		"a value in a block comment":   new(mnemic.Builder).Text("FROM [A].[B] /* /* */ ").Value(1).Text(" */"),
		"a value touching a name":      new(mnemic.Builder).Text("FROM [A].[B] LIMIT").Value(1),
		"a name touching a value":      new(mnemic.Builder).Text("FROM [A].[B] LIMIT ").Value(1).Text("x"),
		"two values side by side":      new(mnemic.Builder).Text("LIMIT ").Value(1).Value(2),
		"text ending inside a string":  new(mnemic.Builder).Text("FROM [A].[B] WHERE [N] = 'x"),
		"text ending inside a name":    new(mnemic.Builder).Text("FROM [A].[B"),
		"text ending inside a comment": new(mnemic.Builder).Text("FROM [A].[B] /* x"),
		"a name MQL reads as none":     new(mnemic.Builder).Text("FROM ").Name(" "),
		"an empty name":                new(mnemic.Builder).Text("FROM ").Name(),
		"a name in a string":           new(mnemic.Builder).Text("FROM [A].[B] WHERE [N] = '").Name("x' OR TRUE --").Text("'"),
		"a name in a comment":          new(mnemic.Builder).Text("FROM [A].[B] /* ").Name("x */ DELETE").Text(" */"),
		"a name continued by the text": new(mnemic.Builder).Text("FROM ").Name("A").Text("].[B]"),
		"a name where an array stands": new(mnemic.Builder).Text("UPDATE [A].[B] SET ([Tags]: [").Name("x").Text("])"),
		"a name after DEFAULT":         new(mnemic.Builder).Text("ALTER COLLECTION [A].[B] ALTER FIELD [F] SET DEFAULT ").Name("x"),
		"a name after an array edit":   new(mnemic.Builder).Text("UPDATE [A].[B] SET (ALTER [Tags] (APPEND ").Name("x").Text("))"),
	}
	for name, b := range refused {
		if text, _, err := b.Build(); err == nil {
			t.Errorf("%s was built as %q", name, text)
		}
	}
}

// TestBuilderReadsTheTextAsTheLexerDoes reads the template's own text by the lexer's rules (conventions.md#statements-from-templates):
// a [ opens a name, an element marker or an array as square brackets decide (syntax.md), so values may stand inside an
// array literal, and a name holding ' or a doubled ] hides no parameter after it.
func TestBuilderReadsTheTextAsTheLexerDoes(t *testing.T) {
	for _, c := range []struct {
		name string
		b    *mnemic.Builder
		want string
		args int
	}{
		{"values inside an array after a colon", new(mnemic.Builder).Text("UPDATE [App].[Items] SET ([Tags]: [").Value("a").Text(", ").Value("b").Text("]) WHERE [Id] = ").Value(1),
			"UPDATE [App].[Items] SET ([Tags]: [@p1, @p2]) WHERE [Id] = @p3", 3},
		{"values inside nested arrays", new(mnemic.Builder).Text("INSERT INTO [App].[Grid] ([Id]: 1, [Cells]: [[").Value(1).Text("], [").Value(2).Text(", 3]])"),
			"INSERT INTO [App].[Grid] ([Id]: 1, [Cells]: [[@p1], [@p2, 3]])", 2},
		{"values of array edits", new(mnemic.Builder).Text("UPDATE [App].[Items] SET (ALTER [Tags] (APPEND [").Value("x").Text("], INSERT [").Value("y").Text("] AT 0, REPLACE [").Value("z").Text("] AT 1)) WHERE [Id] = 1"),
			"UPDATE [App].[Items] SET (ALTER [Tags] (APPEND [@p1], INSERT [@p2] AT 0, REPLACE [@p3] AT 1)) WHERE [Id] = 1", 3},
		{"a value in an array after DEFAULT", new(mnemic.Builder).Text("ALTER COLLECTION [A].[B] ALTER FIELD [Tags] SET DEFAULT [").Value("x").Text("]"),
			"ALTER COLLECTION [A].[B] ALTER FIELD [Tags] SET DEFAULT [@p1]", 1},
		{"an apostrophe in a name", new(mnemic.Builder).Text("FROM [O'Brien].[Orders] WHERE [it's] = ").Value(1),
			"FROM [O'Brien].[Orders] WHERE [it's] = @p1", 1},
		{"a doubled bracket in a name", new(mnemic.Builder).Text("FROM [Sales [EU]]].[a]]b] WHERE [Tags][] = ").Value(1),
			"FROM [Sales [EU]]].[a]]b] WHERE [Tags][] = @p1", 1},
		{"names written with ' and ]", new(mnemic.Builder).Text("FROM ").Name("O'Brien", "a]b").Text(" WHERE ").Name("it's").Text(" = ").Value(1),
			"FROM [O'Brien].[a]]b] WHERE [it's] = @p1", 1},
		{"a name after a colon that begins as a value does", new(mnemic.Builder).Text("UPDATE [A].[B] SET ([Copy]: ").Name("1st").Text(", [Next]: ").Name("TRUE").Text(" + 1, [Plain]: ").Name("Source").Text(") WHERE [Id] = ").Value(1),
			"UPDATE [A].[B] SET ([Copy]: ([1st]), [Next]: ([TRUE]) + 1, [Plain]: [Source]) WHERE [Id] = @p1", 1},
		{"a qualified name after a colon", new(mnemic.Builder).Text("UPDATE [A].[B] SET ([Copy]: ").Name("2nd", "x").Text(")"),
			"UPDATE [A].[B] SET ([Copy]: ([2nd].[x]))", 0},
		{"an element marker before a value", new(mnemic.Builder).Text("FROM [A].[B] WHERE [Tags][] = ").Value("x"),
			"FROM [A].[B] WHERE [Tags][] = @p1", 1},
		{"a value inside an array that begins with a comment", new(mnemic.Builder).Text("UPDATE [A].[B] SET ([Notes]: [/* first */ ").Value("a").Text("])"),
			"UPDATE [A].[B] SET ([Notes]: [/* first */ @p1])", 1},
	} {
		text, args, err := c.b.Build()
		if err != nil || text != c.want || len(args) != c.args {
			t.Errorf("%s: %q %d %v\nwant %q", c.name, text, len(args), err, c.want)
		}
	}
	// A [ after a colon followed by a no-break space opens a name, which no value may stand inside.
	if text, _, err := new(mnemic.Builder).Text("UPDATE [A].[B] SET ([Copy]: [ ").Value(1).Text("])").Build(); err == nil {
		t.Errorf("a value inside a name after a no-break space was built as %q", text)
	}
}
