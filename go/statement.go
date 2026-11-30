// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"errors"
	"fmt"
	"sort"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"

	"mnemic.io/go/internal/mql"
)

// QuoteName is the text that names name in MQL, as SQL Server writes a bracketed name: [, the name with each ]
// doubled, and ] (syntax.md#characters-in-a-bracketed-name), so O'Brien is [O'Brien] and a]b is [a]]b]. Every other
// character stands for itself between the brackets. It refuses only a name MQL reads no bracketed text as: one that is
// empty, white space alone, holds NUL or is not UTF-8.
func QuoteName(name string) (string, error) {
	switch mql.Writable(name) {
	case mql.Empty:
		return "", errors.New("mnemic: an empty name cannot be written in MQL")
	case mql.NotUTF8:
		return "", errors.New("mnemic: a name that is not UTF-8 cannot be written in MQL")
	case mql.Nul:
		return "", errors.New("mnemic: a name that holds NUL cannot be written in MQL")
	case mql.WhiteSpace:
		return "", fmt.Errorf("mnemic: the name %q is white space alone, which MQL reads as no name", name)
	}
	return mql.Quote(name), nil
}

func isNameRune(r rune) bool {
	return r == '_' || r == '@' || unicode.IsLetter(r) || unicode.IsNumber(r)
}

type partKind uint8

const (
	partText partKind = iota
	partName
	partValue
)

type statementPart struct {
	kind  partKind
	text  string
	value any
}

// Builder writes a statement whose values travel only as parameters: Text appends MQL as written, Name appends a
// bracketed name, and Value appends a parameter that binds the value, never its text, so no value can change what
// the statement means. Build returns the text and the arguments for Query or Exec. The builder reads the text as the
// lexer does (syntax.md#square-brackets-names-and-arrays): a value may stand wherever MQL takes a parameter, inside an
// array literal included, never inside a string literal, a bracketed name or a comment, nor touching a name; and a
// name stands only where MQL reads a name.
//
//	text, args, err := new(mnemic.Builder).
//		Text("FROM ").Name("Shop", "Orders").
//		Text(" WHERE [Total] > ").Value(minimum).
//		Build()
//	rows, err := conn.Query(ctx, text, args...)
type Builder struct {
	parts []statementPart
	err   error
}

// Text appends MQL text as written.
func (b *Builder) Text(mql string) *Builder {
	b.parts = append(b.parts, statementPart{kind: partText, text: mql})
	return b
}

// Name appends a name, each part bracketed by QuoteName and the parts joined by ., such as [Shop].[Orders]; a part
// QuoteName refuses fails the build. A name placed after a colon whose text begins as a value does, such as [1st],
// which MQL reads as an array there, is written in parentheses, ([1st]), the same field.
func (b *Builder) Name(parts ...string) *Builder {
	if len(parts) == 0 {
		b.setErr(errors.New("mnemic: a name has at least one part"))
		return b
	}
	quoted := make([]string, len(parts))
	for i, part := range parts {
		q, err := QuoteName(part)
		if err != nil {
			b.setErr(err)
			return b
		}
		quoted[i] = q
	}
	b.parts = append(b.parts, statementPart{kind: partName, text: strings.Join(quoted, ".")})
	return b
}

// Value appends a parameter bound to value.
func (b *Builder) Value(value any) *Builder {
	b.parts = append(b.parts, statementPart{kind: partValue, value: value})
	return b
}

// Append appends another builder's statement, its values still parameters.
func (b *Builder) Append(other *Builder) *Builder {
	if other.err != nil {
		b.setErr(other.err)
	}
	b.parts = append(b.parts, other.parts...)
	return b
}

func (b *Builder) setErr(err error) {
	if b.err == nil {
		b.err = err
	}
}

// placeholder stands for a value while the statement is checked: the lexer reads it as it reads every parameter's
// name, so what each [ opens and where every token ends is the same as in the text Build returns.
const placeholder = "@p"

// span is where a part's own text lies in a laid-out statement.
type span struct{ start, end int }

// layout writes the parts, each value as its name, or as the placeholder while names is nil, and each name in
// parentheses where wrapped says so.
func (b *Builder) layout(names []string, wrapped []bool) (string, []span) {
	var text strings.Builder
	spans := make([]span, len(b.parts))
	value := 0
	for i, part := range b.parts {
		written := part.text
		if part.kind == partValue {
			written = placeholder
			if names != nil {
				written = "@" + names[value]
			}
			value++
		}
		if wrapped[i] {
			text.WriteByte('(')
		}
		spans[i].start = text.Len()
		text.WriteString(written)
		spans[i].end = text.Len()
		if wrapped[i] {
			text.WriteByte(')')
		}
	}
	return text.String(), spans
}

// Build is the statement's text, with @p1, @p2 and on where values stand (skipping names the text already uses),
// and its parameters as arguments for Query and Exec.
func (b *Builder) Build() (string, []any, error) {
	if b.err != nil {
		return "", nil, b.err
	}
	wrapped := make([]bool, len(b.parts))
	var used map[string]bool
	for used == nil {
		text, spans := b.layout(nil, wrapped)
		wrap, names, err := b.check(text, spans)
		if err != nil {
			return "", nil, err
		}
		if wrap >= 0 {
			if wrapped[wrap] {
				return "", nil, fmt.Errorf("mnemic: a statement places the name %s where MQL reads an array", b.parts[wrap].text)
			}
			wrapped[wrap] = true
		}
		used = names
	}
	var names []string
	var args []any
	next := 1
	for _, part := range b.parts {
		if part.kind != partValue {
			continue
		}
		name := "p" + strconv.Itoa(next)
		for used[name] {
			next++
			name = "p" + strconv.Itoa(next)
		}
		next++
		names = append(names, name)
		args = append(args, Named(name, part.value))
	}
	text, _ := b.layout(names, wrapped)
	return text, args, nil
}

// check reads a laid-out statement as the lexer does: each value must be a parameter of its own, standing in code
// and touching no name; each name the tokens of that name alone, standing where MQL reads a name; and the text must
// not end inside a string, a name or a block comment. It returns the parameter names the text itself uses, or the
// index of the first name that must be written in parentheses to stay a name, with no names.
func (b *Builder) check(text string, spans []span) (int, map[string]bool, error) {
	var tokens []mql.Token
	scanner := mql.NewScanner(text)
	for {
		token, ok := scanner.Next()
		if !ok {
			break
		}
		tokens = append(tokens, token)
	}
	// at is the index of the token that holds offset, and whether the token starts there. A value's placeholder and a
	// name's [ are no white space, so a token always holds them.
	at := func(offset int) (int, bool) {
		i := max(sort.Search(len(tokens), func(i int) bool { return tokens[i].Start > offset })-1, 0)
		return i, tokens[i].Start == offset
	}
	touching := errors.New("mnemic: a statement places a value touching a name; separate it with a space or punctuation")
	values := map[int]bool{}
	previous := partText
	for i, part := range b.parts {
		s := spans[i]
		switch part.kind {
		case partValue:
			values[s.start] = true
			if previous == partValue {
				return 0, nil, errors.New("mnemic: a statement places two values side by side")
			}
			if k, starts := at(s.start); !starts {
				return 0, nil, fmt.Errorf("mnemic: a statement places a value inside a %s, where no parameter can stand", tokens[k].Kind)
			}
			if r, _ := utf8.DecodeLastRuneInString(text[:s.start]); s.start > 0 && isNameRune(r) {
				return 0, nil, touching
			}
			if r, _ := utf8.DecodeRuneInString(text[s.end:]); s.end < len(text) && isNameRune(r) {
				return 0, nil, touching
			}
		case partName:
			k, starts := at(s.start)
			if !starts {
				return 0, nil, fmt.Errorf("mnemic: a statement places the name %s inside a %s", part.text, tokens[k].Kind)
			}
			if tokens[k].Kind == mql.ArrayOpen {
				before := k - 1
				for before >= 0 && (tokens[before].Kind == mql.LineComment || tokens[before].Kind == mql.BlockComment) {
					before--
				}
				if before >= 0 && text[tokens[before].Start:tokens[before].End] == ":" {
					return i, nil, nil
				}
				return 0, nil, fmt.Errorf("mnemic: a statement places the name %s where MQL reads an array", part.text)
			}
			last := k
			for last+1 < len(tokens) && tokens[last].End < s.end {
				last++
			}
			if tokens[last].Kind != mql.Name || tokens[last].End != s.end {
				return 0, nil, fmt.Errorf("mnemic: the text after the name %s continues it", part.text)
			}
		}
		if part.kind != partText || part.text != "" {
			previous = part.kind
		}
	}
	used := map[string]bool{}
	for _, token := range tokens {
		if token.Kind == mql.Parameter && !values[token.Start] {
			used[text[token.Start+1:token.End]] = true
		}
	}
	if n := len(tokens); n > 0 && !tokens[n-1].Closed {
		switch tokens[n-1].Kind {
		case mql.String, mql.Name, mql.BlockComment:
			return 0, nil, fmt.Errorf("mnemic: a statement ends inside a %s", tokens[n-1].Kind)
		}
	}
	return -1, used, nil
}
