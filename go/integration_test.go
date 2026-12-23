// SPDX-License-Identifier: Apache-2.0

//go:build integration

package mnemic_test

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// The integration tests run against the servers the environment names (AGENTS.md, testing against a server) and
// fail, never skip, when a variable is missing.
var (
	serverURL      string
	tlsURL         string
	tlsFingerprint string
)

func TestMain(m *testing.M) {
	var missing []string
	read := func(name string) string {
		value := strings.TrimSpace(os.Getenv(name))
		if value == "" {
			missing = append(missing, name)
		}
		return value
	}
	serverURL, tlsURL, tlsFingerprint = read("MNEMIC_TEST_URL"), read("MNEMIC_TEST_TLS_URL"), read("MNEMIC_TEST_TLS_FINGERPRINT")
	if len(missing) > 0 {
		fmt.Fprintf(os.Stderr, "FAIL: %s not set: the integration tests need a running Mnemic server (see go/AGENTS.md).\n", strings.Join(missing, ", "))
		os.Exit(1)
	}
	os.Exit(m.Run())
}

func ctxFor(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
	t.Cleanup(cancel)
	return ctx
}

func uniqueName(prefix string) string {
	var b [6]byte
	_, _ = rand.Read(b[:])
	return prefix + "_" + hex.EncodeToString(b[:])
}

// configFor is a URL's configuration bound to database, empty for a server-level connection.
func configFor(t *testing.T, url, database string) *mnemic.Config {
	t.Helper()
	cfg, err := mnemic.ParseConfig(url)
	if err != nil {
		t.Fatal(err)
	}
	cfg.Database = database
	return cfg
}

func connect(t *testing.T, cfg *mnemic.Config) *mnemic.Conn {
	t.Helper()
	conn, err := mnemic.ConnectConfig(ctxFor(t), cfg)
	if err != nil {
		t.Fatalf("connecting to %s/%s: %v", cfg.Address(), cfg.Database, err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	return conn
}

func exec(t *testing.T, conn *mnemic.Conn, mql string, args ...any) mnemic.Result {
	t.Helper()
	result, err := conn.Exec(ctxFor(t), mql, args...)
	if err != nil {
		t.Fatalf("%s: %v", mql, err)
	}
	return result
}

// database creates a fresh database on the plaintext server for one test and drops it when the test ends.
func database(t *testing.T, prefix string) string {
	t.Helper()
	name := uniqueName(prefix)
	server := connect(t, configFor(t, serverURL, ""))
	exec(t, server, "CREATE DATABASE ["+name+"]")
	t.Cleanup(func() {
		drop, err := mnemic.ConnectConfig(context.Background(), configFor(t, serverURL, ""))
		if err == nil {
			_, _ = drop.Exec(context.Background(), "DROP DATABASE ["+name+"]")
			_ = drop.Close()
		}
	})
	return name
}

// bindings holds the values a server chose, bound at their first place in varies.
type bindings struct {
	varies map[string]bool
	bound  map[string]any
}

func newBindings(varies []string) *bindings {
	b := &bindings{varies: map[string]bool{}, bound: map[string]any{}}
	for _, v := range varies {
		b.varies[v] = true
	}
	return b
}

// check compares a live value with the kit's, binding it instead at a place varies lists.
func (b *bindings) check(t *testing.T, pointer string, kitValue, live any) {
	t.Helper()
	if !b.varies[pointer] {
		if _, _, same := kit.SameJSON(t, live, kitValue); !same {
			t.Fatalf("%s: %v, the kit %v", pointer, live, kitValue)
		}
		return
	}
	key, _, _ := kit.SameJSON(t, kitValue, kitValue)
	if bound, ok := b.bound[key]; ok {
		if _, _, same := kit.SameJSON(t, live, bound); !same {
			t.Fatalf("%s: %v, bound earlier to %v", pointer, live, bound)
		}
		return
	}
	b.bound[key] = live
}

// TestResultsOnline runs results.json's setup on a fresh database and each case's statement with its parameters and
// options, and compares the schema, rows and end the server answers with the case's, binding what varies lists.
func TestResultsOnline(t *testing.T) {
	var results kit.ResultsKit
	kit.Read(t, "results.json", &results)
	name := database(t, "go_kit")
	conn := connect(t, configFor(t, serverURL, name))
	for _, statement := range results.Setup {
		exec(t, conn, statement)
	}
	clockColumns := map[string]bool{"a polymorphic collection's rows": true, "subtype fields added after the rows were written": true}
	for _, c := range results.Cases {
		t.Run(c.Name, func(t *testing.T) {
			var args []any
			for _, p := range c.Parameters {
				args = append(args, mnemic.Named(p["name"].(string), kit.ValueOf(t, p["type"].(string), p["value"])))
			}
			options := mnemic.RequestOptions{IncludeTotalCount: c.Options["includeTotalCount"] == true, ReadSources: c.Options["readSources"] == true}
			if offset, ok := c.Options["pageOffset"]; ok {
				options.Page = &mnemic.Page{Offset: int32(kit.Number(t, offset)), Limit: int32(kit.Number(t, c.Options["pageLimit"]))}
			}
			args = append(args, options)
			rows, err := conn.Query(ctxFor(t), c.MQL, args...)
			if err != nil {
				t.Fatal(err)
			}
			defer rows.Close()
			schema := rows.Schema()
			if schema == nil {
				t.Fatal("the statement answered without rows")
			}
			got := kit.SchemaJSON(schema)
			b := newBindings(c.Varies)
			for _, pointer := range c.Varies {
				// Each varying value is one the server chose, a collection, enum or named type identity: bind the
				// server's into the expected schema.
				path, ok := strings.CutPrefix(pointer, "/expected/schema/")
				if !ok {
					t.Fatalf("an unexpected varying place %s", pointer)
				}
				parts := strings.Split(path, "/")
				wantOwner, liveOwner := pointerOwner(t, c.Expected.Schema, parts), pointerOwner(t, got, parts)
				last := parts[len(parts)-1]
				b.check(t, pointer, wantOwner[last], liveOwner[last])
				wantOwner[last] = liveOwner[last]
			}
			if g, w, same := kit.SameJSON(t, got, c.Expected.Schema); !same {
				t.Fatalf("the schema\n%s\nwant\n%s", g, w)
			}
			i := 0
			for row, err := range rows.All() {
				if err != nil {
					t.Fatal(err)
				}
				if i >= len(c.Expected.Rows) {
					t.Fatalf("more than the %d rows expected", len(c.Expected.Rows))
				}
				want := c.Expected.Rows[i]
				if clockColumns[c.Name] {
					// The server's clock writes Meta.CreatedAt, which an online run leaves uncompared.
					if meta, ok := row.Get("Meta"); ok {
						if created, ok := meta.(mnemic.Object).Get("CreatedAt"); ok {
							want["Meta"].(map[string]any)["CreatedAt"] = protocol.FormatDateTime(created.(time.Time))
						}
					}
				}
				var extension any
				if c.Expected.Extensions != nil {
					extension = c.Expected.Extensions[i]
				}
				if msg := kit.CompareRow(t, schema, row, want, extension, c.Expected.Extensions != nil); msg != "" {
					t.Fatalf("row %d: %s", i, msg)
				}
				i++
			}
			if i != len(c.Expected.Rows) {
				t.Fatalf("%d rows, want %d", i, len(c.Expected.Rows))
			}
			result := rows.Result()
			if result.StatementOutcome != (c.End["statementOutcome"] == true) || strconv.FormatInt(result.TotalCount, 10) != c.End["totalCount"] {
				t.Fatalf("the end %+v, want %v", result, c.End)
			}
		})
	}
}

// pointerOwner is the object that holds the member a JSON Pointer's parts name, walked from doc.
func pointerOwner(t *testing.T, doc map[string]any, parts []string) map[string]any {
	t.Helper()
	var at any = doc
	for _, part := range parts[:len(parts)-1] {
		switch node := at.(type) {
		case map[string]any:
			at = node[part]
		case []any:
			index, err := strconv.Atoi(part)
			if err != nil || index < 0 || index >= len(node) {
				t.Fatalf("the pointer part %q names no element", part)
			}
			at = node[index]
		default:
			t.Fatalf("the pointer part %q names into a %T", part, at)
		}
	}
	owner, ok := at.(map[string]any)
	if !ok {
		t.Fatalf("the pointer %v ends in a %T, not an object", parts, at)
	}
	return owner
}

// TestSessionsOnline replays the kit's server scenarios without a gate against the live server over raw sockets:
// each send step's bytes written as they are, each frame read compared with the scenario's next receive step of its
// connection, and the end of the stream expected where a close step names the server.
func TestSessionsOnline(t *testing.T) {
	var sessions kit.SessionsKit
	kit.Read(t, "sessions.json", &sessions)
	setup := sessions.Setup
	base := configFor(t, serverURL, "")
	server := connect(t, base)
	for _, statement := range setup.Server {
		if _, err := server.Exec(ctxFor(t), statement); err != nil {
			// A user an earlier run created stays; anything else fails.
			if !strings.Contains(statement, "USER") || !errors.Is(err, mnemic.ClassUser) {
				t.Fatal(err)
			}
		}
	}
	kitRoot := ""
	for _, user := range setup.Users {
		if user.Administrator {
			kitRoot = user.Password
		}
	}
	ran := 0
	for i := range sessions.Scenarios {
		scenario := &sessions.Scenarios[i]
		if scenario.Kind != "server" || scenario.Gate != "" {
			continue
		}
		ran++
		t.Run(scenario.Name, func(t *testing.T) {
			// The run names the database itself, so runs side by side never meet (conformance.md#the-databases-name).
			name := uniqueName("go_kit_" + setup.Database)
			freshKitDatabase(t, name, setup.Statements)
			replayOnline(t, scenario, base, kitRoot, setup.Database, name)
		})
	}
	if ran == 0 {
		t.Fatal("sessions.json holds no ungated server scenario")
	}
}

func freshKitDatabase(t *testing.T, name string, statements []string) {
	t.Helper()
	server := connect(t, configFor(t, serverURL, ""))
	dropIfPresent := func(conn *mnemic.Conn) {
		rows, err := conn.Query(ctxFor(t), "LIST DATABASE")
		if err != nil {
			t.Fatal(err)
		}
		present := false
		for row, err := range rows.All() {
			if err != nil {
				t.Fatal(err)
			}
			if v, _ := row.Get("Name"); v == name {
				present = true
			}
		}
		if present {
			exec(t, conn, "DROP DATABASE ["+name+"]")
		}
	}
	dropIfPresent(server)
	exec(t, server, "CREATE DATABASE ["+name+"]")
	conn := connect(t, configFor(t, serverURL, name))
	for _, statement := range statements {
		exec(t, conn, statement)
	}
	_ = conn.Close()
	t.Cleanup(func() {
		cleanup, err := mnemic.ConnectConfig(context.Background(), configFor(t, serverURL, ""))
		if err == nil {
			_, _ = cleanup.Exec(context.Background(), "DROP DATABASE ["+name+"]")
			_ = cleanup.Close()
		}
	})
}

// outgoing is the bytes a send step writes. A Connect is rebuilt from its fields with the kit's root password
// replaced by the server's and the kit's database by the run's, and so is an ExecuteMql whose statement names the
// kit's database; every other frame, and every raw step, is written as it is.
func outgoing(t *testing.T, step *kit.Step, kitRoot, password, kitDatabase, database string) []byte {
	t.Helper()
	send := step.Send
	if send.Frame == "" {
		return kit.FromHex(t, send.Bytes)
	}
	if step.Raw || send.Opcode == nil {
		return kit.FromHex(t, send.Frame)
	}
	f := send.Fields
	switch protocol.Opcode(*send.Opcode) {
	case protocol.OpConnect, protocol.OpConnectWithSessionParameters:
		req := kit.ConnectOf(t, f)
		if req.Database == kitDatabase {
			req.Database = database
		}
		if req.Password == kitRoot {
			req.Password = password
		}
		frame, err := protocol.AppendConnectRequest(nil, uint32(kit.Number(t, f["requestId"])), req)
		if err != nil {
			t.Fatal(err)
		}
		return frame
	case protocol.OpExecuteMql:
		if named := "[" + kitDatabase + "]"; strings.Contains(f["mql"].(string), named) {
			req := kit.ExecuteOf(t, f)
			req.MQL = strings.ReplaceAll(req.MQL, named, "["+database+"]")
			frame, err := protocol.AppendExecuteMql(nil, uint32(kit.Number(t, f["requestId"])), req)
			if err != nil {
				t.Fatal(err)
			}
			return frame
		}
	}
	return kit.FromHex(t, send.Frame)
}

func readFrame(t *testing.T, conn net.Conn) []byte {
	t.Helper()
	header := make([]byte, 4)
	if _, err := io.ReadFull(conn, header); err != nil {
		if errors.Is(err, io.EOF) {
			return nil
		}
		t.Fatalf("reading a frame: %v", err)
	}
	body := make([]byte, binary.LittleEndian.Uint32(header))
	if _, err := io.ReadFull(conn, body); err != nil {
		t.Fatalf("the stream ended inside a frame: %v", err)
	}
	return append(header, body...)
}

func replayOnline(t *testing.T, scenario *kit.Scenario, base *mnemic.Config, kitRoot, kitDatabase, database string) {
	b := newBindings(scenario.Varies)
	sockets := map[int]net.Conn{}
	defer func() {
		for _, s := range sockets {
			_ = s.Close()
		}
	}()
	for index := range scenario.Steps {
		step := &scenario.Steps[index]
		if step.Expect != nil {
			continue
		}
		number := step.Conn()
		s := sockets[number]
		if s == nil {
			var err error
			if s, err = net.DialTimeout("tcp", base.Address(), 15*time.Second); err != nil {
				t.Fatal(err)
			}
			sockets[number] = s
		}
		_ = s.SetDeadline(time.Now().Add(15 * time.Second))
		pointer := fmt.Sprintf("/steps/%d/receive", index)
		switch {
		case step.Send != nil:
			if _, err := s.Write(outgoing(t, step, kitRoot, base.Password, kitDatabase, database)); err != nil {
				t.Fatalf("step %d: %v", index, err)
			}
		case step.Receive != nil:
			live := readFrame(t, s)
			if live == nil {
				t.Fatalf("%s: the stream ended, where the kit has a frame", pointer)
			}
			compareFrame(t, pointer, step.Receive, live, b)
		case step.Close == "client":
			_ = s.Close()
		case step.Close == "server":
			if frame := readFrame(t, s); frame != nil {
				t.Fatalf("step %d: the frame %x, where the server ends its stream", index, frame)
			}
		}
	}
}

func compareFrame(t *testing.T, pointer string, receive *kit.StepFrame, live []byte, b *bindings) {
	t.Helper()
	varying := false
	for place := range b.varies {
		if strings.HasPrefix(place, pointer+"/") {
			varying = true
		}
	}
	if !varying {
		if hex.EncodeToString(live) != receive.Frame {
			t.Fatalf("%s: the frame %x, the kit %s", pointer, live, receive.Frame)
		}
		return
	}
	if receive.Opcode == nil || int(live[4]) != *receive.Opcode {
		t.Fatalf("%s: the opcode 0x%02x, the kit %v", pointer, live[4], receive.Opcode)
	}
	answers := ""
	if _, connectOk := receive.Fields["protocolVersion"]; connectOk {
		answers = "Connect"
	}
	fields, err := kit.ServerFields(int(live[4]), live[5:], answers)
	if err != nil {
		t.Fatalf("%s: %v", pointer, err)
	}
	names := make([]string, 0, len(receive.Fields))
	for name := range receive.Fields {
		names = append(names, name)
	}
	slices.Sort(names)
	for _, name := range names {
		b.check(t, pointer+"/fields/"+name, receive.Fields[name], fields[name])
	}
}

// TestWrongPassword is a Connect the server refuses, as User/AUTHENTICATION_FAILED.
func TestWrongPassword(t *testing.T) {
	cfg := configFor(t, serverURL, "")
	cfg.Password += "-wrong"
	_, err := mnemic.ConnectConfig(ctxFor(t), cfg)
	var e *mnemic.Error
	if !errors.As(err, &e) || e.Class != mnemic.ClassUser || e.Code != "AUTHENTICATION_FAILED" {
		t.Fatalf("got %v, want User/AUTHENTICATION_FAILED", err)
	}
}

// TestMissingDatabase is a Connect of a user who is not the administrator to a database that does not exist, which
// only the administrator's Connect creates.
func TestMissingDatabase(t *testing.T) {
	server := connect(t, configFor(t, serverURL, ""))
	user := uniqueName("go_user")
	password := "Go-user-password-" + uniqueName("p")
	exec(t, server, "CREATE USER ["+user+"] WITH PASSWORD @password", mnemic.Named("password", password))
	t.Cleanup(func() { _, _ = server.Exec(context.Background(), "DROP USER ["+user+"]") })
	cfg := configFor(t, serverURL, uniqueName("go_missing"))
	cfg.User, cfg.Password = user, password
	_, err := mnemic.ConnectConfig(ctxFor(t), cfg)
	var e *mnemic.Error
	if !errors.As(err, &e) || e.Code != "INSUFFICIENT_PRIVILEGE" {
		t.Fatalf("got %v, want User/INSUFFICIENT_PRIVILEGE", err)
	}
}

// TestTLSFingerprint connects over TLS by the server's fingerprint, as its startup log prints it, given in the Config
// or in the URL alone, which is the SHA-256 of the subjectPublicKeyInfo of the certificate the server presents; it
// refuses the server by the SHA-256 of its whole certificate and by a wrong fingerprint with a *FingerprintError, and
// without a fingerprint.
func TestTLSFingerprint(t *testing.T) {
	cfg := configFor(t, tlsURL, "")
	cfg.CertificateFingerprint = tlsFingerprint
	conn := connect(t, cfg)
	if err := conn.Ping(ctxFor(t)); err != nil {
		t.Fatal(err)
	}
	if result := exec(t, conn, "LIST DATABASE"); !result.HasRows {
		t.Fatalf("LIST DATABASE answered %+v", result)
	}
	byURL, err := mnemic.Connect(ctxFor(t), tlsURL+"?fingerprint="+tlsFingerprint)
	if err != nil {
		t.Fatalf("the URL's fingerprint: %v", err)
	}
	if err := byURL.Ping(ctxFor(t)); err != nil {
		t.Fatal(err)
	}
	_ = byURL.Close()

	// The server logs the fingerprint of the key it presents, and the whole certificate's SHA-256 is another value.
	probe, err := tls.Dial("tcp", cfg.Address(), &tls.Config{InsecureSkipVerify: true})
	if err != nil {
		t.Fatal(err)
	}
	leaf := probe.ConnectionState().PeerCertificates[0]
	_ = probe.Close()
	logged, err := mnemic.ParseFingerprint(tlsFingerprint)
	if err != nil {
		t.Fatal(err)
	}
	if presented := sha256.Sum256(leaf.RawSubjectPublicKeyInfo); presented != logged {
		t.Fatalf("the server presents a key whose fingerprint is %X, and logged %X", presented, logged)
	}
	whole := sha256.Sum256(leaf.Raw)
	byCertificate := configFor(t, tlsURL, "")
	byCertificate.CertificateFingerprint = hex.EncodeToString(whole[:])
	var fingerprintErr *mnemic.FingerprintError
	if _, err := mnemic.ConnectConfig(ctxFor(t), byCertificate); !errors.As(err, &fingerprintErr) {
		t.Fatalf("the whole certificate's SHA-256: got %v, want a *FingerprintError", err)
	}

	wrong := configFor(t, tlsURL, "")
	digits := []byte(strings.ToLower(hex.EncodeToString(logged[:])))
	if digits[0] == '0' {
		digits[0] = '1'
	} else {
		digits[0] = '0'
	}
	wrong.CertificateFingerprint = string(digits)
	if _, err := mnemic.ConnectConfig(ctxFor(t), wrong); !errors.As(err, &fingerprintErr) {
		t.Fatalf("a wrong fingerprint: got %v, want a *FingerprintError", err)
	}

	without := configFor(t, tlsURL, "")
	if _, err := mnemic.ConnectConfig(ctxFor(t), without); err == nil {
		t.Fatal("a self-signed certificate was trusted without a fingerprint")
	}
}

// TestLargeStreamedQuery streams a result many times the row buffer's size and holds the client's heap well below
// the result's size, since a full buffer stops the connection reading and the server waits.
func TestLargeStreamedQuery(t *testing.T) {
	name := database(t, "go_stream")
	cfg := configFor(t, serverURL, name)
	cfg.RowBufferBytes = 256 << 10
	conn := connect(t, cfg)
	exec(t, conn, "BEGIN MIGRATION 0")
	exec(t, conn, "CREATE COLLECTION [Big].[Rows] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Text] STRING NOT NULL)")
	exec(t, conn, "COMMIT MIGRATION")
	const count, size = 4000, 8 << 10
	text := strings.Repeat("x", size)
	var wg sync.WaitGroup
	errs := make(chan error, 8)
	for worker := range 8 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for id := worker; id < count; id += 8 {
				if _, err := conn.Exec(context.Background(), "INSERT INTO [Big].[Rows] ([Id]: @id, [Text]: @text)", mnemic.Named("id", int32(id)), mnemic.Named("text", text)); err != nil {
					errs <- err
					return
				}
			}
		}()
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}
	runtime.GC()
	var before runtime.MemStats
	runtime.ReadMemStats(&before)
	rows, err := conn.Query(ctxFor(t), "FROM [Big].[Rows] ORDER BY [Id]")
	if err != nil {
		t.Fatal(err)
	}
	read := 0
	var peak uint64
	for row, err := range rows.All() {
		if err != nil {
			t.Fatal(err)
		}
		if v, _ := row.Get("Text"); len(v.(string)) != size {
			t.Fatalf("row %d holds %d bytes", read, len(v.(string)))
		}
		read++
		if read%500 == 0 {
			// Let the reader fill the buffer, then measure what the client holds.
			time.Sleep(20 * time.Millisecond)
			runtime.GC()
			var now runtime.MemStats
			runtime.ReadMemStats(&now)
			peak = max(peak, now.HeapAlloc)
		}
	}
	if read != count {
		t.Fatalf("read %d rows, want %d", read, count)
	}
	grown := int64(peak) - int64(before.HeapAlloc)
	if total := int64(count * size); grown > total/4 {
		t.Fatalf("the heap grew by %d bytes while streaming %d bytes of rows", grown, total)
	}
	t.Logf("streamed %d bytes of rows, the heap grew by at most %d bytes", count*size, max(grown, 0))
}

// TestStatementsOnline runs a write, its rows, a value of every scalar type through a parameter, and a statement
// cancelled before it was sent.
func TestStatementsOnline(t *testing.T) {
	name := database(t, "go_stmt")
	conn := connect(t, configFor(t, serverURL, name))
	exec(t, conn, "BEGIN MIGRATION 0")
	exec(t, conn, "CREATE COLLECTION [App].[Items] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Price] DECIMAL, [At] DATETIME, [Day] DATEONLY, [Time] TIMEONLY, [Uid] GUID, [Vec] VECTOR(2), [Data] BYTES, [F32] FLOAT32)")
	exec(t, conn, "COMMIT MIGRATION")
	at := time.Date(2024, time.June, 15, 10, 30, 45, 123456700, time.FixedZone("", -(8*3600+30*60)))
	day, _ := mnemic.NewDateOnly(2024, time.February, 29)
	tod, _ := mnemic.NewTimeOnly(12, 34, 56, 7890123)
	uid := mnemic.MustParseUUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")
	price := mnemic.MustParseDecimal("-0.00")
	result := exec(t, conn, "INSERT INTO [App].[Items] ([Id]: @id, [Price]: @price, [At]: @at, [Day]: @day, [Time]: @time, [Uid]: @uid, [Vec]: @vec, [Data]: @data, [F32]: @f32)",
		mnemic.NamedArgs{"id": int64(9007199254740993), "price": price, "at": at, "day": day, "time": tod, "uid": uid, "vec": []float32{0.25, -1}, "data": []byte{0, 0xff}, "f32": float32(0.1)})
	if result.RowsAffected != 1 {
		t.Fatalf("the insert affected %d", result.RowsAffected)
	}
	rows, err := conn.Query(ctxFor(t), "FROM [App].[Items] WHERE [Id] = @id SELECT [Id], [Price], [At], [Day], [Time], [Uid], [Vec], [Data], [F32]", mnemic.Named("id", int64(9007199254740993)))
	if err != nil {
		t.Fatal(err)
	}
	if !rows.Next() {
		t.Fatalf("no row: %v", rows.Err())
	}
	var (
		id      int64
		gotP    mnemic.Decimal
		gotAt   time.Time
		gotDay  mnemic.DateOnly
		gotTime mnemic.TimeOnly
		gotUID  mnemic.UUID
		vec     []float32
		data    []byte
		f32     float32
	)
	if err := rows.Scan(&id, &gotP, &gotAt, &gotDay, &gotTime, &gotUID, &vec, &data, &f32); err != nil {
		t.Fatal(err)
	}
	ticks, offset, _ := protocol.DateTimeTicks(gotAt)
	wantTicks, wantOffset, _ := protocol.DateTimeTicks(at)
	if id != 9007199254740993 || gotP.String() != "-0.00" || ticks != wantTicks || offset != wantOffset || gotDay != day || gotTime != tod || gotUID != uid ||
		!slices.Equal(vec, []float32{0.25, -1}) || !slices.Equal(data, []byte{0, 0xff}) || f32 != float32(0.1) {
		t.Fatalf("read back %v %v %v %v %v %v %v %v %v", id, gotP, gotAt, gotDay, gotTime, gotUID, vec, data, f32)
	}
	if rows.Next() {
		t.Fatal("a second row")
	}
	if err := rows.Err(); err != nil {
		t.Fatal(err)
	}

	// A uint64 binds as a DECIMAL of scale 0, which MQL takes wherever an integer goes.
	limited, err := conn.Query(ctxFor(t), "FROM [App].[Items] WHERE [Id] = @id LIMIT @n", mnemic.Named("id", uint64(9007199254740993)), mnemic.Named("n", uint(1)))
	if err != nil {
		t.Fatalf("a uint64 key and a uint LIMIT: %v", err)
	}
	count := 0
	for _, err := range limited.All() {
		if err != nil {
			t.Fatal(err)
		}
		count++
	}
	if count != 1 {
		t.Fatalf("a uint64 key and a uint LIMIT found %d rows", count)
	}

	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	_, err = conn.Exec(cancelled, "INSERT INTO [App].[Items] ([Id]: 2)")
	var canceled *mnemic.CanceledError
	if !errors.As(err, &canceled) || canceled.Outcome != mnemic.OutcomeNotSent || !errors.Is(err, context.Canceled) {
		t.Fatalf("a statement cancelled before it was sent: %v", err)
	}
	var missing *mnemic.Error
	if _, err := conn.Exec(ctxFor(t), "FROM [App].[Missing]"); !errors.As(err, &missing) || missing.Code != "COLLECTION_NOT_FOUND" {
		t.Fatalf("a missing collection: %v", err)
	}
	if err := conn.Ping(ctxFor(t)); err != nil {
		t.Fatal(err)
	}
}
