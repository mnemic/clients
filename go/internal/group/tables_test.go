// SPDX-License-Identifier: Apache-2.0

package group

import (
	"fmt"
	"slices"
	"testing"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// classes are the classes the wire knows and one it does not.
var classes = []protocol.ErrorClass{0, 1, 2, 3, 4, 5, 6, 7, 8, 200}

func className(class protocol.ErrorClass) string {
	if class == 200 {
		return "unknown"
	}
	return class.String()
}

var nexts = map[string]Next{"fail": Fail, "unknown": Unknown, "again": Again, "changed": ServerChanged, "uncounted": Uncounted, "onWritable": OnWritable, "settle": Settle, "return": Return, "ask": Ask}

// TestKitSentAgain holds what follows an attempt to the kit's table, every combination of work and end: each must be in
// exactly one row.
func TestKitSentAgain(t *testing.T) {
	var kitFile file
	kit.Read(t, "group-rules.json", &kitFile)
	matches := func(row map[string]any, member string, value any) bool {
		wanted, given := row[member]
		if !given {
			return true
		}
		if list, ok := wanted.([]any); ok {
			return slices.ContainsFunc(list, func(one any) bool { return fmt.Sprint(one) == fmt.Sprint(value) })
		}
		return fmt.Sprint(wanted) == fmt.Sprint(value)
	}
	works := map[Work]string{Pinned: "pinned", Statement: "statement", DeclaredRead: "declaredRead", Transaction: "transaction"}
	ends := []string{NotWritten: "notWritten", NotRun: "notRun", Answered: "answered", Lost: "lost"}
	outcomes := map[Outcome]any{Unsaid: nil, NothingWritten: 0, InDoubt: 1}
	bools := []bool{false, true}
	used := map[int]bool{}
	check := func(work Work, e Attempt) {
		var rows []int
		for i, row := range kitFile.SentAgain {
			fits := matches(row, "work", works[work]) && matches(row, "end", ends[e.End]) && matches(row, "rows", e.Rows) &&
				matches(row, "commitWritten", e.CommitWritten) && matches(row, "refusedUser", e.RefusedUser)
			if e.End == Answered {
				fits = fits && matches(row, "class", className(e.Class)) && matches(row, "outcome", outcomes[e.Outcome])
			}
			if fits {
				rows, used[i] = append(rows, i), true
			}
		}
		if len(rows) != 1 {
			t.Errorf("%s %+v is in the rows %v, not in one", works[work], e, rows)
			return
		}
		if got, want := work.After(e), nexts[kitFile.SentAgain[rows[0]]["next"].(string)]; got != want {
			t.Errorf("after %s %+v comes %d, the kit says %v", works[work], e, got, kitFile.SentAgain[rows[0]]["next"])
		}
	}
	for work := range works {
		for end := range ends {
			for _, rows := range bools {
				for _, commitWritten := range bools {
					e := Attempt{End: End(end), Rows: rows, CommitWritten: commitWritten}
					if e.End != Answered {
						check(work, e)
						continue
					}
					for _, e.Class = range classes {
						for e.Outcome = range outcomes {
							for _, e.RefusedUser = range bools {
								check(work, e)
							}
						}
					}
				}
			}
		}
	}
	if len(used) != len(kitFile.SentAgain) {
		t.Errorf("only %d of the kit's %d rows were met", len(used), len(kitFile.SentAgain))
	}
	for _, class := range classes {
		if got, want := KeepsServer(class), slices.Contains(kitFile.KeepsServer, className(class)); got != want {
			t.Errorf("after %s the server is kept: %t, the kit says %t", className(class), got, want)
		}
	}
}

func TestKitSettled(t *testing.T) {
	var kitFile file
	kit.Read(t, "group-rules.json", &kitFile)
	refused := 0
	for _, row := range kitFile.Settled {
		want, known := nexts[row.Next]
		if !known {
			t.Fatalf("the kit has a next %q this test does not know", row.Next)
		}
		switch {
		case row.Answer != nil:
			if got := SettledBy(*row.Answer); got != want {
				t.Errorf("after %q comes %d, want %s", *row.Answer, got, row.Next)
			}
		case row.Lost:
			if got := SettledWithout(true, 0); got != want {
				t.Errorf("after a lost answer comes %d, want %s", got, row.Next)
			}
		case row.NotAnswered:
			if want != Unknown {
				t.Errorf("a server that does not answer leads to %s, and this client takes the outcome as unknown", row.Next)
			}
		}
		for _, class := range classes {
			if slices.Contains(row.Refused, className(class)) {
				refused++
				if got := SettledWithout(false, class); got != want {
					t.Errorf("after an error of class %s comes %d, want %s", className(class), got, row.Next)
				}
			}
		}
	}
	if refused != len(classes) {
		t.Errorf("the kit's table holds %d classes, and the wire %d", refused, len(classes))
	}
}

func TestKitPositions(t *testing.T) {
	var kitFile file
	kit.Read(t, "group-rules.json", &kitFile)
	if len(kitFile.Positions) == 0 {
		t.Fatal("the kit holds no position")
	}
	for _, one := range kitFile.Positions {
		position, ok := ParsePosition(one.Text)
		if valid := one.Valid == nil || *one.Valid; ok != valid {
			t.Errorf("%q is a position: %t, want %t", one.Text, ok, valid)
			continue
		}
		if !ok {
			continue
		}
		if position.Group != groupID(one.Group) || fmt.Sprint(position.Value) != one.Value || position.Database != one.Database {
			t.Errorf("%q is %+v", one.Text, position)
		}
		if position.String() != one.Text {
			t.Errorf("%q is written %q again", one.Text, position)
		}
	}
	a, _ := ParsePosition("00000000-0000-4000-8000-000000000001:5:ÅREshop")
	for database, want := range map[string]bool{"ÅREshop": true, "Åresh\u006fP": true, "åreshop": false, "shop": false} {
		if got := a.IsOf(groupID(1), database); got != want {
			t.Errorf("a position of ÅREshop is one of %q: %t", database, got)
		}
	}
	if a.IsOf(groupID(2), "ÅREshop") {
		t.Error("a position is one of another group")
	}
}
