// SPDX-License-Identifier: Apache-2.0

package group

import (
	"strconv"
	"strings"
	"time"

	"mnemic.io/go/protocol"
)

// Position is a place in the writes of one database of a group (server-groups.md#own-writes).
type Position struct {
	Group    protocol.UUID
	Value    int64
	Database string
}

// String is the position as text.
func (p Position) String() string {
	return p.Group.String() + ":" + strconv.FormatInt(p.Value, 10) + ":" + p.Database
}

// ParsePosition reads a position from its text, and reports whether it is one.
func ParsePosition(text string) (Position, bool) {
	id, rest, _ := strings.Cut(text, ":")
	digits, database, _ := strings.Cut(rest, ":")
	group, err := protocol.ParseUUID(id)
	if err != nil || group == (protocol.UUID{}) || group.String() != id || database == "" {
		return Position{}, false
	}
	value, err := strconv.ParseInt(digits, 10, 64)
	if err != nil || value < 0 || strconv.FormatInt(value, 10) != digits {
		return Position{}, false
	}
	return Position{Group: group, Value: value, Database: database}, true
}

// IsOf reports whether the position is one of a group's database.
func (p Position) IsOf(group protocol.UUID, database string) bool {
	return p.Group == group && lower(p.Database) == lower(database)
}

// lower is a database's name as positions compare it: ASCII letters in lower case, and nothing else changed.
func lower(name string) string {
	return strings.Map(func(c rune) rune {
		if 'A' <= c && c <= 'Z' {
			return c + ('a' - 'A')
		}
		return c
	}, name)
}

// position is what a pool knows of its writes to one database: the highest position any answer told, -1 while none
// did, and when it learned last that a write's position is unknown, or never.
type position struct {
	highest int64
	lostAt  time.Duration
}

func (r *Rules) position(database string) *position {
	name := lower(database)
	p := r.positions[name]
	if p == nil {
		p = &position{highest: protocol.NoPosition, lostAt: never}
		r.positions[name] = p
	}
	return p
}

// Positioned takes what an answer, an error too, told of a database: a position, or protocol.NoPosition, and whether
// it was current. The statement was sent at sentAt.
func (r *Rules) Positioned(now time.Duration, database string, value int64, current bool, sentAt time.Duration) {
	r.Advance(now)
	if sentAt < r.forgotten {
		return
	}
	p := r.position(database)
	p.highest = max(p.highest, value)
	if current && sentAt > p.lostAt {
		p.lostAt = never
	}
}

// WriteLost says that a write's position in a database is not known.
func (r *Rules) WriteLost(now time.Duration, database string) {
	r.Advance(now)
	r.position(database).lostAt = r.now
}

// Highest is the highest position known of a database, or false.
func (r *Rules) Highest(database string) (int64, bool) {
	p := r.positions[lower(database)]
	if p == nil || p.highest < 0 {
		return 0, false
	}
	return p.highest, true
}

// Bounds is what a declared read is sent with, worked out right before it is sent, and false when it is sent as any
// query: it is no declared read, or no server told of a group.
func (r *Rules) Bounds(call *Call) (protocol.DeclaredRead, bool) {
	current := protocol.DeclaredRead{MinPosition: protocol.NoPosition}
	if call.Reads == Writable || !r.told {
		return current, false
	}
	if !call.Stale {
		return current, true
	}
	least := int64(protocol.NoPosition)
	if call.After != nil {
		least = call.After.Value
	}
	if p := r.positions[lower(call.Database)]; p != nil && r.options.OwnWrites {
		if p.lostAt != never {
			return current, true
		}
		least = max(least, p.highest)
	}
	return protocol.DeclaredRead{MaxStalenessMs: call.StalenessMs, MinPosition: least}, true
}
