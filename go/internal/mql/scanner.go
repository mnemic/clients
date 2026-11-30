// SPDX-License-Identifier: Apache-2.0

package mql

import (
	"strings"
	"unicode/utf8"

	"mnemic.io/go/protocol"
)

// Kind is what a token of MQL text is.
type Kind uint8

const (
	// Word is a keyword or a function's name: an ASCII letter or _, then ASCII letters, digits and _.
	Word Kind = iota + 1
	// Parameter is @ and the ASCII letters, digits and _ of its name.
	Parameter
	// Number is ASCII digits, with a fraction after a . when digits follow it.
	Number
	// String is a string literal, a doubled ' standing for one.
	String
	// Name is a bracketed name, a doubled ] standing for one.
	Name
	// ElementMarker is the [] of a field path, such as [Tags][].
	ElementMarker
	// ArrayOpen is the [ that opens an array literal.
	ArrayOpen
	// ArrayClose is the ] that closes the innermost open array.
	ArrayClose
	// Symbol is punctuation or an operator, and any other character, which is a symbol of its own.
	Symbol
	// LineComment runs from -- to the end of its line.
	LineComment
	// BlockComment runs from /* to the */ that closes it, nested ones included.
	BlockComment
)

var kindNames = [...]string{"", "word", "parameter", "number", "string literal", "bracketed name", "element marker",
	"array", "array's end", "symbol", "line comment", "block comment"}

// String names the kind as a message does.
func (k Kind) String() string {
	if int(k) < len(kindNames) {
		return kindNames[k]
	}
	return "token"
}

// Token is one token or comment of MQL text: its kind, its byte offsets in the text, and whether it closed, false for a
// string, a name or a comment the text ends inside and for a ] or ) that closes nothing.
type Token struct {
	Kind       Kind
	Start, End int
	Closed     bool
}

// cue is what a token tells the bracket rule about a [ after it; white space and comments are no tokens.
type cue uint8

const (
	cueOther cue = iota
	cueLeftParen
	cueRightParen
	cueComma
	cueColon
	cueDefault
	cueVector
	cueEditVerb
	cueArrayOpen
	cueArrayClose
)

// valueWords are the words that begin a value an array element can be.
var valueWords = [...]string{"TRUE", "FALSE", "NULL", "DEFAULT", "NOW", "PIN", "VECTOR", "SUBTYPE"}

// Scanner reads statement text into its tokens and comments by the lexer's rules for where each ends, and decides at
// each [ outside a string, a comment and a name what it opens, by the first of the rules of square brackets
// (syntax.md) that holds, from the token before it, the one before that, and the innermost open construct, a ( or an
// array:
//
//  1. inside an array, right after its [ or one of its commas: an array;
//  2. after DEFAULT or VECTOR: an array;
//  3. after APPEND, INSERT or REPLACE that follows ( or a comma: an array, an array edit's values;
//  4. after a colon: an array where the text after the [ begins as a value does (BeginsLikeValue), else a name;
//  5. anywhere else, [] that no other ] follows is an element marker, and every other [ opens a name.
//
// An array's elements are ordinary tokens: a ] closes the innermost construct where that is an array, and a ) closes
// it only where that is a (. The scanner never refuses: a string, name or comment the text ends inside runs to the end
// of the text unclosed, so a caller decides what text it takes.
type Scanner struct {
	text   string
	pos    int
	open   []bool
	p1, p2 cue
}

// NewScanner is a scanner at the start of statement text.
func NewScanner(text string) *Scanner {
	return &Scanner{text: text}
}

func (s *Scanner) arrayInnermost() bool {
	return len(s.open) > 0 && s.open[len(s.open)-1]
}

// Next reads the next token or comment past the white space MQL skips (IsSpace), false at the end of the text. Any
// other character, every other white space included, begins a token: a symbol of its own unless it begins another.
func (s *Scanner) Next() (Token, bool) {
	text, i := s.text, s.pos
	for i < len(text) && isSpace(text[i]) {
		i++
	}
	if i >= len(text) {
		s.pos = i
		return Token{}, false
	}
	start, c, next := i, text[i], byte(0)
	if i+1 < len(text) {
		next = text[i+1]
	}
	t := Token{Start: start, Closed: true}
	cue := cueOther
	switch {
	case c == '-' && next == '-':
		t.Kind = LineComment
		if end := strings.IndexAny(text[i:], "\r\n"); end >= 0 {
			i += end
		} else {
			i, t.Closed = len(text), false
		}
	case c == '/' && next == '*':
		t.Kind = BlockComment
		i, t.Closed = skipBlockComment(text, i)
	case c == '\'':
		t.Kind = String
		i, t.Closed = skipString(text, i)
	case c == '[':
		switch t.Kind = s.classify(i); t.Kind {
		case ArrayOpen:
			i++
			cue = cueArrayOpen
		case ElementMarker:
			i += 2
		default:
			closing, ok := ScanName(text, i+1)
			if ok {
				i = closing + 1
			} else {
				i, t.Closed = len(text), false
			}
		}
	case c == ']':
		i++
		t.Kind, t.Closed = Symbol, s.arrayInnermost()
		if t.Closed {
			t.Kind, cue = ArrayClose, cueArrayClose
		}
	case c == '@' && isWordByte(next):
		t.Kind = Parameter
		i = skip(text, i+1, isWordByte)
	case isLetter(c) || c == '_':
		t.Kind = Word
		i = skip(text, i+1, isWordByte)
		cue = cueOfWord(text[start:i])
	case isDigit(c):
		t.Kind = Number
		i = skip(text, i+1, isDigit)
		if i+1 < len(text) && text[i] == '.' && isDigit(text[i+1]) {
			i = skip(text, i+1, isDigit)
		}
	default:
		t.Kind = Symbol
		switch {
		case (c == '<' || c == '>' || c == '!') && next == '=', c == '<' && next == '>', c == '|' && next == '|':
			i += 2
		case c < utf8.RuneSelf:
			i++
			cue = cueOfSymbol(c)
			if c == ')' {
				t.Closed = len(s.open) > 0 && !s.arrayInnermost()
			}
		default:
			_, size := utf8.DecodeRuneInString(text[i:])
			i += size
		}
	}
	if t.Kind != LineComment && t.Kind != BlockComment {
		s.observe(cue)
	}
	s.pos, t.End = i, i
	return t, true
}

// observe records a significant token: a ( or an array's [ opens a construct, a ) closes the innermost one where that
// is a (, and an array's ] the innermost one where that is an array; a closer that matches nothing changes nothing.
func (s *Scanner) observe(c cue) {
	switch {
	case c == cueLeftParen:
		s.open = append(s.open, false)
	case c == cueArrayOpen:
		s.open = append(s.open, true)
	case c == cueRightParen && len(s.open) > 0 && !s.arrayInnermost(), c == cueArrayClose && s.arrayInnermost():
		s.open = s.open[:len(s.open)-1]
	}
	s.p2, s.p1 = s.p1, c
}

// classify is what the [ at at opens, by the rules Scanner states.
func (s *Scanner) classify(at int) Kind {
	switch {
	case s.arrayInnermost() && (s.p1 == cueArrayOpen || s.p1 == cueComma):
		return ArrayOpen
	case s.p1 == cueDefault || s.p1 == cueVector:
		return ArrayOpen
	case s.p1 == cueEditVerb && (s.p2 == cueLeftParen || s.p2 == cueComma):
		return ArrayOpen
	case s.p1 == cueColon:
		if BeginsLikeValue(s.text, at+1) {
			return ArrayOpen
		}
		return Name
	case at+1 < len(s.text) && s.text[at+1] == ']' && (at+2 >= len(s.text) || s.text[at+2] != ']'):
		return ElementMarker
	}
	return Name
}

// BeginsLikeValue reports whether the text from start, just after a [, begins as a value does, which makes a [ after a
// colon open an array rather than a name: past the white space MQL skips between tokens, U+0020 and U+0009 to U+000D
// and no other, a ], [, (, ' or @, an ASCII digit, a - before a digit or another -, a / before a *, or one of the
// words TRUE, FALSE, NULL, DEFAULT, NOW, PIN, VECTOR and SUBTYPE in any case with no ASCII letter, digit or _ after it.
// A comment opener counts, so an array that begins with a comment is an array.
func BeginsLikeValue(text string, start int) bool {
	i := start
	for i < len(text) && isSpace(text[i]) {
		i++
	}
	if i >= len(text) {
		return false
	}
	first, second := text[i], byte(0)
	if i+1 < len(text) {
		second = text[i+1]
	}
	switch {
	case first == ']' || first == '[' || first == '(' || first == '\'' || first == '@' || isDigit(first):
		return true
	case first == '-':
		return isDigit(second) || second == '-'
	case first == '/':
		return second == '*'
	case !isLetter(first):
		return false
	}
	end := skip(text, i+1, isWordByte)
	for _, word := range valueWords {
		if protocol.SameName(text[i:end], word) {
			return true
		}
	}
	return false
}

// cueOfWord is the cue of a word: DEFAULT, VECTOR, and the array edit verbs APPEND, INSERT and REPLACE, in any case as
// names compare; any other word is no cue.
func cueOfWord(word string) cue {
	switch {
	case protocol.SameName(word, "DEFAULT"):
		return cueDefault
	case protocol.SameName(word, "VECTOR"):
		return cueVector
	case protocol.SameName(word, "APPEND"), protocol.SameName(word, "INSERT"), protocol.SameName(word, "REPLACE"):
		return cueEditVerb
	}
	return cueOther
}

func cueOfSymbol(c byte) cue {
	switch c {
	case '(':
		return cueLeftParen
	case ')':
		return cueRightParen
	case ',':
		return cueComma
	case ':':
		return cueColon
	}
	return cueOther
}

// skipString reads a string literal from its opening ' to the one that closes it, a doubled ' standing for one.
func skipString(text string, i int) (int, bool) {
	for i++; i < len(text); {
		if text[i] != '\'' {
			i++
			continue
		}
		i++
		if i < len(text) && text[i] == '\'' {
			i++
			continue
		}
		return i, true
	}
	return len(text), false
}

// skipBlockComment reads a block comment from its /* to the */ that closes it, nested comments included.
func skipBlockComment(text string, i int) (int, bool) {
	depth := 1
	for i += 2; i < len(text); {
		switch {
		case text[i] == '/' && i+1 < len(text) && text[i+1] == '*':
			depth++
			i += 2
		case text[i] == '*' && i+1 < len(text) && text[i+1] == '/':
			i += 2
			depth--
			if depth == 0 {
				return i, true
			}
		default:
			i++
		}
	}
	return len(text), false
}

// skip is the offset of the first byte from i on that in does not hold for.
func skip(text string, i int, in func(byte) bool) int {
	for i < len(text) && in(text[i]) {
		i++
	}
	return i
}

// IsSpace reports whether r is white space MQL skips before and between a statement's tokens: U+0020 and U+0009 to
// U+000D, and nothing else (syntax.md#white-space). Every other character Unicode calls white space is a token of its
// own there, which the lexer refuses; a text a page calls blank is judged by protocol.IsBlank instead.
func IsSpace(r rune) bool {
	return r == ' ' || r >= '\t' && r <= '\r'
}

// isSpace is IsSpace of one byte of UTF-8 text, which no byte of a multi-byte character can be.
func isSpace(c byte) bool {
	return c == ' ' || c >= '\t' && c <= '\r'
}

// TrimSpace is text without the white space MQL skips at its start and its end (IsSpace), as a statement is trimmed
// before it is sent; any other white space stays, so the lexer still refuses it.
func TrimSpace(text string) string {
	start, end := 0, len(text)
	for start < end && isSpace(text[start]) {
		start++
	}
	for end > start && isSpace(text[end-1]) {
		end--
	}
	return text[start:end]
}

func isDigit(c byte) bool  { return c >= '0' && c <= '9' }
func isLetter(c byte) bool { return c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' }

func isWordByte(c byte) bool { return isLetter(c) || isDigit(c) || c == '_' }
