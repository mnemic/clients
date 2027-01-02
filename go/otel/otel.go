// SPDX-License-Identifier: Apache-2.0

// Package otel reports the Mnemic Go client's operations and pools to OpenTelemetry, following the database-client
// semantic conventions with the values the conventions page names (conventions.md#telemetry): a CLIENT span and a
// db.client.operation.duration measurement per statement or batch, the db.client.connection.* metrics of a pool, and the
// mnemic.client.* metrics of what a pool met with its servers.
// It is its own module, so a program that does not import it pulls no OpenTelemetry code.
//
//	cfg, _ := mnemic.ParsePoolConfig(url)
//	cfg.Telemetry = otel.New()
//	pool, _ := mnemic.NewPoolConfig(cfg)
//
// Import it under another name, such as mnemicotel, beside go.opentelemetry.io/otel.
package otel

import (
	"context"
	"time"

	otelapi "go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/codes"
	"go.opentelemetry.io/otel/metric"
	"go.opentelemetry.io/otel/trace"

	mnemic "mnemic.io/go"
)

// ScopeName is the instrumentation scope of the tracer and the meter: the client's module as Go's module registry
// lists it, whose version is the client's release, mnemic.Version.
const ScopeName = "mnemic.io/go"

// SchemaURL names the semantic conventions the telemetry follows, version 1.45.0 (conventions.md#telemetry).
const SchemaURL = "https://opentelemetry.io/schemas/1.45.0"

// durationBuckets are the bucket boundaries the conventions advise for database durations, in seconds.
var durationBuckets = []float64{0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1, 5, 10}

type options struct {
	tracerProvider trace.TracerProvider
	meterProvider  metric.MeterProvider
	queryText      bool
}

// Option configures New.
type Option func(*options)

// WithTracerProvider reports spans to tp instead of the global tracer provider.
func WithTracerProvider(tp trace.TracerProvider) Option {
	return func(o *options) { o.tracerProvider = tp }
}

// WithMeterProvider reports metrics to mp instead of the global meter provider.
func WithMeterProvider(mp metric.MeterProvider) Option {
	return func(o *options) { o.meterProvider = mp }
}

// WithQueryText records each statement's text as db.query.text, which it never does by default. The text holds
// parameter names, never values, since every value is a parameter.
func WithQueryText() Option {
	return func(o *options) { o.queryText = true }
}

type telemetry struct {
	tracer    trace.Tracer
	meter     metric.Meter
	duration  metric.Float64Histogram
	queryText bool

	// The mnemic.client.* metrics name no server, database or pool, so every pool shares them.
	serverWait metric.Float64Histogram
	moves      metric.Int64Counter
	changes    metric.Int64Counter
	unknown    metric.Int64Counter
}

// system is what each mnemic.client.* measurement carries.
var system = attribute.String("db.system.name", "mnemic")

// waits are the attributes of mnemic.client.server.wait_time, by whether the call was a declared read and found a server.
var waits = func() (sets [2][2]metric.MeasurementOption) {
	for read, access := range []string{"write", "read"} {
		by := attribute.String("mnemic.client.access", access)
		sets[read][1] = metric.WithAttributeSet(attribute.NewSet(system, by))
		sets[read][0] = metric.WithAttributeSet(attribute.NewSet(system, by, attribute.String("error.type", "NoServer")))
	}
	return sets
}()

// New is a mnemic.Telemetry over OpenTelemetry, for Config.Telemetry or PoolConfig.Telemetry.
func New(opts ...Option) mnemic.Telemetry {
	o := options{}
	for _, opt := range opts {
		opt(&o)
	}
	if o.tracerProvider == nil {
		o.tracerProvider = otelapi.GetTracerProvider()
	}
	if o.meterProvider == nil {
		o.meterProvider = otelapi.GetMeterProvider()
	}
	version := mnemic.Version()
	t := &telemetry{
		tracer:    o.tracerProvider.Tracer(ScopeName, trace.WithInstrumentationVersion(version), trace.WithSchemaURL(SchemaURL)),
		meter:     o.meterProvider.Meter(ScopeName, metric.WithInstrumentationVersion(version), metric.WithSchemaURL(SchemaURL)),
		queryText: o.queryText,
	}
	t.duration, _ = t.meter.Float64Histogram("db.client.operation.duration",
		metric.WithDescription("Duration of database client operations."), metric.WithUnit("s"),
		metric.WithExplicitBucketBoundaries(durationBuckets...))
	t.serverWait, _ = t.meter.Float64Histogram("mnemic.client.server.wait_time",
		metric.WithDescription("The time a call waited until a server fitted it."), metric.WithUnit("s"),
		metric.WithExplicitBucketBoundaries(durationBuckets...))
	counter := func(name, unit, description string) metric.Int64Counter {
		c, _ := t.meter.Int64Counter(name, metric.WithUnit(unit), metric.WithDescription(description))
		return c
	}
	t.moves = counter("mnemic.client.server.moves", "{move}",
		"The number of times a call went on at another server than its attempt before.")
	t.changes = counter("mnemic.client.server.writable_changes", "{change}",
		"The number of times a pool saw another server take over the writes.")
	t.unknown = counter("mnemic.client.unknown_outcomes", "{call}",
		"The number of calls that failed without anybody knowing whether their work took effect.")
	return t
}

// StartOperation starts the operation's CLIENT span, named as Operation.SpanName names it, as a child of ctx's span,
// and returns the call that ends it and records its duration, with the span's attributes but db.query.text and
// db.operation.batch.size.
func (t *telemetry) StartOperation(ctx context.Context, op mnemic.Operation) func(error) {
	attrs := []attribute.KeyValue{
		attribute.String("db.system.name", "mnemic"),
		attribute.String("server.address", op.Address),
		attribute.Int("server.port", op.Port),
	}
	if op.Namespace != "" {
		attrs = append(attrs, attribute.String("db.namespace", op.Namespace))
	}
	if op.Name != "" {
		attrs = append(attrs, attribute.String("db.operation.name", op.Name))
	}
	spanAttrs := append([]attribute.KeyValue(nil), attrs...)
	if op.Batch {
		spanAttrs = append(spanAttrs, attribute.Int("db.operation.batch.size", op.BatchSize))
	}
	if t.queryText && op.Text != "" {
		spanAttrs = append(spanAttrs, attribute.String("db.query.text", op.Text))
	}
	ctx, span := t.tracer.Start(ctx, op.SpanName(), trace.WithSpanKind(trace.SpanKindClient), trace.WithAttributes(spanAttrs...))
	started := time.Now()
	return func(err error) {
		measured := attrs
		if err != nil {
			errorType, code := mnemic.ErrorType(err)
			extra := []attribute.KeyValue{attribute.String("error.type", errorType)}
			if code != "" {
				extra = append(extra, attribute.String("db.response.status_code", code))
			}
			measured = append(append([]attribute.KeyValue(nil), attrs...), extra...)
			span.SetAttributes(extra...)
			span.SetStatus(codes.Error, err.Error())
		}
		span.End()
		if t.duration != nil {
			t.duration.Record(ctx, time.Since(started).Seconds(), metric.WithAttributes(measured...))
		}
	}
}

type pool struct {
	t            *telemetry
	attrs        attribute.Set
	registration metric.Registration
	createTime   metric.Float64Histogram
	waitTime     metric.Float64Histogram
	useTime      metric.Float64Histogram
	timeouts     metric.Int64Counter
}

// Pool reports one pool's db.client.connection.* metrics, each with db.client.connection.pool.name, db.system.name and
// the db.namespace, server.address and server.port of its connections: the connections by state, the limit and the
// pending acquires, observed from stats, and the timeouts, create, wait and use times. A connection being opened
// counts in neither state; one leased, probed for a lease or being reset on its return counts as used. The pool's
// mnemic.client.* metrics carry db.system.name alone, and the wait for a server mnemic.client.access and error.type.
func (t *telemetry) Pool(info mnemic.PoolInfo, stats func() mnemic.PoolStats) mnemic.PoolTelemetry {
	m := t.meter
	common := []attribute.KeyValue{
		attribute.String("db.client.connection.pool.name", info.Name),
		attribute.String("db.system.name", "mnemic"),
		attribute.String("server.address", info.Address),
		attribute.Int("server.port", info.Port),
	}
	if info.Namespace != "" {
		common = append(common, attribute.String("db.namespace", info.Namespace))
	}
	p := &pool{t: t, attrs: attribute.NewSet(common...)}
	withState := func(state string) metric.MeasurementOption {
		return metric.WithAttributes(append(append([]attribute.KeyValue(nil), common...), attribute.String("db.client.connection.state", state))...)
	}
	count, _ := m.Int64ObservableUpDownCounter("db.client.connection.count", metric.WithUnit("{connection}"),
		metric.WithDescription("The number of connections that are currently in the state described by the state attribute."))
	limit, _ := m.Int64ObservableUpDownCounter("db.client.connection.limit", metric.WithUnit("{connection}"),
		metric.WithDescription("The maximum number of open connections allowed."))
	pending, _ := m.Int64ObservableUpDownCounter("db.client.connection.pending_requests", metric.WithUnit("{request}"),
		metric.WithDescription("The number of current pending requests for an open connection."))
	idle, used := withState("idle"), withState("used")
	each := metric.WithAttributeSet(p.attrs)
	p.registration, _ = m.RegisterCallback(func(_ context.Context, o metric.Observer) error {
		s := stats()
		o.ObserveInt64(count, int64(s.Idle), idle)
		o.ObserveInt64(count, int64(s.Leased+s.Returning), used)
		o.ObserveInt64(limit, int64(s.MaxConnections), each)
		o.ObserveInt64(pending, int64(s.Pending), each)
		return nil
	}, count, limit, pending)
	seconds := func(name, description string) metric.Float64Histogram {
		h, _ := m.Float64Histogram(name, metric.WithUnit("s"), metric.WithDescription(description), metric.WithExplicitBucketBoundaries(durationBuckets...))
		return h
	}
	p.createTime = seconds("db.client.connection.create_time", "The time it took to create a new connection.")
	p.waitTime = seconds("db.client.connection.wait_time", "The time it took to obtain an open connection from the pool.")
	p.useTime = seconds("db.client.connection.use_time", "The time between borrowing a connection and returning it to the pool.")
	p.timeouts, _ = m.Int64Counter("db.client.connection.timeouts", metric.WithUnit("{timeout}"),
		metric.WithDescription("The number of connection timeouts that have occurred trying to obtain a connection from the pool."))
	return p
}

func (p *pool) record(h metric.Float64Histogram, d time.Duration) {
	if h != nil {
		h.Record(context.Background(), d.Seconds(), metric.WithAttributeSet(p.attrs))
	}
}

func (p *pool) Created(d time.Duration) { p.record(p.createTime, d) }
func (p *pool) Waited(d time.Duration)  { p.record(p.waitTime, d) }
func (p *pool) Used(d time.Duration)    { p.record(p.useTime, d) }

func (p *pool) TimedOut() {
	if p.timeouts != nil {
		p.timeouts.Add(context.Background(), 1, metric.WithAttributeSet(p.attrs))
	}
}

func (p *pool) ServerWaited(d time.Duration, read, found bool) {
	if p.t.serverWait != nil {
		p.t.serverWait.Record(context.Background(), d.Seconds(), waits[number(read)][number(found)])
	}
}

func number(is bool) int {
	if is {
		return 1
	}
	return 0
}

func (p *pool) ServerMoved()           { count(p.t.moves) }
func (p *pool) WritableServerChanged() { count(p.t.changes) }
func (p *pool) OutcomeUnknown()        { count(p.t.unknown) }

func count(c metric.Int64Counter) {
	if c != nil {
		c.Add(context.Background(), 1, metric.WithAttributes(system))
	}
}

func (p *pool) Close() {
	if p.registration != nil {
		_ = p.registration.Unregister()
	}
}
