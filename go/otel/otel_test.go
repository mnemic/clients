// SPDX-License-Identifier: Apache-2.0

package otel_test

import (
	"context"
	"encoding/binary"
	"fmt"
	"maps"
	"net"
	"strings"
	"testing"
	"time"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/codes"
	sdkmetric "go.opentelemetry.io/otel/sdk/metric"
	"go.opentelemetry.io/otel/sdk/metric/metricdata"
	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	"go.opentelemetry.io/otel/sdk/trace/tracetest"
	"go.opentelemetry.io/otel/trace"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	mnemicotel "mnemic.io/go/otel"
	"mnemic.io/go/protocol"
)

// server answers a Connect, a statement starting FAIL with User/COLLECTION_NOT_FOUND, and any other with an affected
// count, for every connection it accepts.
func server(t *testing.T) string {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = ln.Close() })
	go func() {
		for {
			nc, err := ln.Accept()
			if err != nil {
				return
			}
			go func() {
				defer nc.Close()
				var reader protocol.FrameReader
				buf := make([]byte, 64<<10)
				for {
					n, err := nc.Read(buf)
					if err != nil {
						return
					}
					reader.Feed(buf[:n])
					for {
						frame, ok, err := reader.Next()
						if err != nil || !ok {
							break
						}
						id := binary.LittleEndian.Uint32(frame.Body)
						switch frame.Opcode {
						case protocol.OpConnect:
							_, _ = nc.Write(kit.ConnectOk(id, 1, "1.0.0+otel"))
						case protocol.OpExecuteMql:
							if strings.Contains(string(frame.Body), "FAIL") {
								_, _ = nc.Write(kit.Error(id, 0, protocol.ClassUser, "COLLECTION_NOT_FOUND", "No such collection."))
							} else {
								_, _ = nc.Write(kit.MqlOk(id, 0, 1, ""))
							}
						case protocol.OpPing:
							_, _ = nc.Write(kit.Pong(append([]byte{}, frame.Body...)))
						}
					}
				}
			}()
		}
	}()
	return ln.Addr().String()
}

func attrs(kvs []attribute.KeyValue) map[string]string {
	out := map[string]string{}
	for _, kv := range kvs {
		out[string(kv.Key)] = kv.Value.String()
	}
	return out
}

// TestSpansAndDuration holds the conventions' span name, kind and attributes, error.type and the status code of a
// server error, db.query.text only when asked for, and the duration histogram's attributes.
func TestSpansAndDuration(t *testing.T) {
	spans := tracetest.NewSpanRecorder()
	tracer := sdktrace.NewTracerProvider(sdktrace.WithSpanProcessor(spans))
	reader := sdkmetric.NewManualReader()
	meter := sdkmetric.NewMeterProvider(sdkmetric.WithReader(reader))
	address := server(t)
	for _, withText := range []bool{false, true} {
		opts := []mnemicotel.Option{mnemicotel.WithTracerProvider(tracer), mnemicotel.WithMeterProvider(meter)}
		if withText {
			opts = append(opts, mnemicotel.WithQueryText())
		}
		cfg, _ := mnemic.ParseConfig("tcp://app:secret@" + address + "/shop")
		cfg.Telemetry = mnemicotel.New(opts...)
		conn, err := mnemic.ConnectConfig(t.Context(), cfg)
		if err != nil {
			t.Fatal(err)
		}
		parent, root := tracer.Tracer("test").Start(context.Background(), "parent")
		if _, err := conn.Exec(parent, "INSERT INTO [A].[B] ([Id]: @id)", mnemic.Named("id", 1)); err != nil {
			t.Fatal(err)
		}
		root.End()
		if _, err := conn.Exec(t.Context(), "FAIL"); err == nil {
			t.Fatal("FAIL succeeded")
		}
		if _, err := conn.Batch(t.Context(), []mnemic.BatchStatement{{MQL: "INSERT INTO [A].[B] ([Id]: 1)"}, {MQL: "INSERT INTO [A].[B] ([Id]: 2)"}}, mnemic.BatchOptions{}); err != nil {
			t.Fatal(err)
		}
		_ = conn.Close()
	}
	ended := spans.Ended()
	var ours []sdktrace.ReadOnlySpan
	for _, s := range ended {
		if s.Name() != "parent" {
			ours = append(ours, s)
		}
	}
	if len(ours) != 6 {
		t.Fatalf("%d spans, want an INSERT, a FAIL and a BATCH twice", len(ours))
	}
	insert, fail, batch := ours[0], ours[1], ours[2]
	a := attrs(insert.Attributes())
	_, port, _ := net.SplitHostPort(address)
	if insert.Name() != "INSERT shop" || insert.SpanKind() != trace.SpanKindClient || a["db.system.name"] != "mnemic" || a["db.namespace"] != "shop" ||
		a["db.operation.name"] != "INSERT" || a["server.address"] != "127.0.0.1" || a["server.port"] != port {
		t.Fatalf("the INSERT span %q %v %v", insert.Name(), insert.SpanKind(), a)
	}
	if _, has := a["db.query.text"]; has {
		t.Fatal("db.query.text was recorded without the option")
	}
	if !insert.Parent().IsValid() {
		t.Fatal("the span is no child of the context's span")
	}
	f := attrs(fail.Attributes())
	if f["error.type"] != "User/COLLECTION_NOT_FOUND" || f["db.response.status_code"] != "COLLECTION_NOT_FOUND" || fail.Status().Code != codes.Error {
		t.Fatalf("the FAIL span %v %v", f, fail.Status())
	}
	b := attrs(batch.Attributes())
	if batch.Name() != "BATCH INSERT shop" || b["db.operation.batch.size"] != "2" || b["db.operation.name"] != "BATCH INSERT" {
		t.Fatalf("the BATCH span %q %v", batch.Name(), b)
	}
	if scope := insert.InstrumentationScope(); scope.Name != "mnemic.io/go" || scope.Version != mnemic.Version() ||
		scope.SchemaURL != "https://opentelemetry.io/schemas/1.45.0" {
		t.Fatalf("the instrumentation scope %+v", scope)
	}
	if text := attrs(ours[3].Attributes())["db.query.text"]; text != "INSERT INTO [A].[B] ([Id]: @id)" {
		t.Fatalf("db.query.text %q", text)
	}

	var rm metricdata.ResourceMetrics
	if err := reader.Collect(t.Context(), &rm); err != nil {
		t.Fatal(err)
	}
	var points []metricdata.HistogramDataPoint[float64]
	for _, scope := range rm.ScopeMetrics {
		for _, m := range scope.Metrics {
			if m.Name == "db.client.operation.duration" {
				if m.Unit != "s" {
					t.Fatalf("the duration's unit %q", m.Unit)
				}
				points = m.Data.(metricdata.Histogram[float64]).DataPoints
			}
		}
	}
	failed := false
	for _, p := range points {
		if v, ok := p.Attributes.Value("error.type"); ok && v.AsString() == "User/COLLECTION_NOT_FOUND" {
			failed = true
		}
		if _, ok := p.Attributes.Value("db.query.text"); ok {
			t.Fatal("db.query.text is a metric attribute")
		}
		if _, ok := p.Attributes.Value("db.operation.batch.size"); ok {
			t.Fatal("db.operation.batch.size is a metric attribute")
		}
	}
	if len(points) != 3 || !failed {
		t.Fatalf("the duration's points: %d, an error.type among them: %v", len(points), failed)
	}
}

// TestPoolMetrics holds the pool's db.client.connection.* metrics under its pool name.
func TestPoolMetrics(t *testing.T) {
	reader := sdkmetric.NewManualReader()
	meter := sdkmetric.NewMeterProvider(sdkmetric.WithReader(reader))
	cfg, _ := mnemic.ParsePoolConfig("tcp://app:secret@" + server(t) + "/shop")
	cfg.Telemetry = mnemicotel.New(mnemicotel.WithMeterProvider(meter))
	cfg.Name = "orders"
	cfg.MaxConnections = 1
	cfg.AcquireTimeout = -1
	pool, err := mnemic.NewPoolConfig(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	lease, err := pool.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	if _, err := pool.Acquire(t.Context()); err == nil {
		t.Fatal("a second acquire found a connection")
	}
	var rm metricdata.ResourceMetrics
	if err := reader.Collect(t.Context(), &rm); err != nil {
		t.Fatal(err)
	}
	lease.Release()
	seen := map[string]bool{}
	_, port, _ := net.SplitHostPort(cfg.Address())
	each := func(metric string, set attribute.Set) {
		for key, want := range map[attribute.Key]string{"db.client.connection.pool.name": "orders", "db.system.name": "mnemic", "db.namespace": "shop",
			"server.address": "127.0.0.1", "server.port": port} {
			if v, ok := set.Value(key); !ok || v.String() != want {
				t.Errorf("%s: %s is %q, not %q", metric, key, v.String(), want)
			}
		}
	}
	for _, scope := range rm.ScopeMetrics {
		for _, m := range scope.Metrics {
			seen[m.Name] = true
			if strings.HasPrefix(m.Name, "mnemic.client.") {
				continue
			}
			switch data := m.Data.(type) {
			case metricdata.Sum[int64]:
				for _, p := range data.DataPoints {
					each(m.Name, p.Attributes)
					if m.Name == "db.client.connection.count" {
						state, _ := p.Attributes.Value("db.client.connection.state")
						if (state.AsString() == "used" && p.Value != 1) || (state.AsString() == "idle" && p.Value != 0) {
							t.Fatalf("a count point %v = %d", p.Attributes.ToSlice(), p.Value)
						}
					}
				}
			case metricdata.Histogram[float64]:
				for _, p := range data.DataPoints {
					each(m.Name, p.Attributes)
				}
			}
		}
	}
	for _, name := range []string{"db.client.connection.count", "db.client.connection.limit", "db.client.connection.pending_requests",
		"db.client.connection.timeouts", "db.client.connection.create_time", "db.client.connection.wait_time"} {
		if !seen[name] {
			t.Errorf("no %s", name)
		}
	}
}

// TestServerMetrics holds what a pool measures of its servers: the names, the units and the values, and attributes that
// name no server, database or pool, so that every pool counts in the same series.
func TestServerMetrics(t *testing.T) {
	reader := sdkmetric.NewManualReader()
	telemetry := mnemicotel.New(mnemicotel.WithMeterProvider(sdkmetric.NewMeterProvider(sdkmetric.WithReader(reader))))
	none := func() mnemic.PoolStats { return mnemic.PoolStats{} }
	for i, name := range []string{"orders", "stock"} {
		p := telemetry.Pool(mnemic.PoolInfo{Name: name, Namespace: "shop", Address: "127.0.0.1", Port: 5150 + i}, none)
		p.ServerWaited(time.Second, false, true)
		p.ServerWaited(2*time.Second, true, true)
		p.ServerWaited(3*time.Second, false, false)
		p.ServerMoved()
		p.WritableServerChanged()
		p.OutcomeUnknown()
		p.Close()
	}
	var rm metricdata.ResourceMetrics
	if err := reader.Collect(t.Context(), &rm); err != nil {
		t.Fatal(err)
	}
	got := map[string]string{}
	for _, scope := range rm.ScopeMetrics {
		for _, m := range scope.Metrics {
			if !strings.HasPrefix(m.Name, "mnemic.client.") {
				continue
			}
			switch data := m.Data.(type) {
			case metricdata.Sum[int64]:
				for _, p := range data.DataPoints {
					got[m.Name+" "+p.Attributes.Encoded(attribute.DefaultEncoder())] = fmt.Sprint(p.Value, m.Unit, data.IsMonotonic)
				}
			case metricdata.Histogram[float64]:
				for _, p := range data.DataPoints {
					got[m.Name+" "+p.Attributes.Encoded(attribute.DefaultEncoder())] = fmt.Sprint(p.Count, p.Sum, m.Unit, p.Bounds)
				}
			}
		}
	}
	const bounds = "[0.001 0.005 0.01 0.05 0.1 0.5 1 5 10]"
	want := map[string]string{
		"mnemic.client.server.wait_time db.system.name=mnemic,mnemic.client.access=write":                     "2 2s" + bounds,
		"mnemic.client.server.wait_time db.system.name=mnemic,mnemic.client.access=read":                      "2 4s" + bounds,
		"mnemic.client.server.wait_time db.system.name=mnemic,error.type=NoServer,mnemic.client.access=write": "2 6s" + bounds,
		"mnemic.client.server.moves db.system.name=mnemic":                                                    "2{move}true",
		"mnemic.client.server.writable_changes db.system.name=mnemic":                                         "2{change}true",
		"mnemic.client.unknown_outcomes db.system.name=mnemic":                                                "2{call}true",
	}
	if !maps.Equal(got, want) {
		t.Errorf("the metrics of the servers are\n%v, want\n%v", got, want)
	}
}
