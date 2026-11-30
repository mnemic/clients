<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Telemetry;

use Mnemic\Version;
use OpenTelemetry\API\Globals;
use OpenTelemetry\API\Metrics\HistogramInterface;
use OpenTelemetry\API\Metrics\MeterInterface;
use OpenTelemetry\API\Metrics\MeterProviderInterface;
use OpenTelemetry\API\Trace\SpanKind;
use OpenTelemetry\API\Trace\StatusCode;
use OpenTelemetry\API\Trace\TracerInterface;
use OpenTelemetry\API\Trace\TracerProviderInterface;

/**
 * The client's telemetry over the OpenTelemetry API, the `open-telemetry/api` package, by the semantic conventions
 * for database clients 1.45.0 with the conventions page's values: a CLIENT span named `{db.operation.name} {target}`
 * per statement or batch, a child of the span current where it started, and its `db.client.operation.duration`
 * measurement, with the span's attributes but `db.query.text` and `db.operation.batch.size`; and each pool's
 * `db.client.connection.*` metrics. Its instrumentation scope is `mnemic/client`, the package as Packagist names it,
 * at the client's release. `db.query.text` is recorded only when `$queryText` asks for it; the text holds parameter
 * names, never values.
 */
final class OpenTelemetry implements Telemetry
{
    public const string SCOPE = 'mnemic/client';
    public const string SCHEMA_URL = 'https://opentelemetry.io/schemas/1.45.0';
    /** The bucket boundaries the conventions advise for database durations, in seconds. */
    public const array DURATION_BUCKETS = [0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1, 5, 10];

    private readonly TracerInterface $tracer;
    private readonly MeterInterface $meter;
    private readonly HistogramInterface $duration;

    /**
     * Report to the providers given, or to the global ones `Globals` holds.
     */
    public function __construct(
        ?TracerProviderInterface $tracerProvider = null,
        ?MeterProviderInterface $meterProvider = null,
        private readonly bool $queryText = false,
    ) {
        $this->tracer = ($tracerProvider ?? Globals::tracerProvider())->getTracer(self::SCOPE, Version::VERSION, self::SCHEMA_URL);
        $this->meter = ($meterProvider ?? Globals::meterProvider())->getMeter(self::SCOPE, Version::VERSION, self::SCHEMA_URL);
        $this->duration = $this->meter->createHistogram(
            'db.client.operation.duration',
            's',
            'Duration of database client operations.',
            ['ExplicitBucketBoundaries' => self::DURATION_BUCKETS],
        );
    }

    public function startOperation(Operation $operation): \Closure
    {
        $attributes = [
            'db.system.name' => 'mnemic',
            'server.address' => $operation->address,
            'server.port' => $operation->port,
        ];
        if ($operation->namespace !== null) {
            $attributes['db.namespace'] = $operation->namespace;
        }
        if ($operation->name !== null) {
            $attributes['db.operation.name'] = $operation->name;
        }
        $spanAttributes = $attributes;
        if ($operation->batchSize !== null) {
            $spanAttributes['db.operation.batch.size'] = $operation->batchSize;
        }
        if ($this->queryText && $operation->text !== null && $operation->text !== '') {
            $spanAttributes['db.query.text'] = $operation->text;
        }
        $name = $operation->spanName();
        $span = $this->tracer->spanBuilder($name === '' ? 'mnemic' : $name)
            ->setSpanKind(SpanKind::KIND_CLIENT)
            ->setAttributes($spanAttributes)
            ->startSpan();
        $started = hrtime(true);
        $duration = $this->duration;
        $ended = false;
        return static function (?\Throwable $error) use ($span, $started, $attributes, $duration, &$ended): void {
            if ($ended) {
                return;
            }
            $ended = true;
            $measured = $attributes;
            if ($error !== null) {
                [$type, $code] = ErrorType::of($error);
                $extra = ['error.type' => $type];
                if ($code !== null) {
                    $extra['db.response.status_code'] = $code;
                }
                $measured += $extra;
                $span->setAttributes($extra);
                $span->setStatus(StatusCode::STATUS_ERROR, $error->getMessage());
            }
            $span->end();
            $duration->record((hrtime(true) - $started) / 1e9, $measured);
        };
    }

    public function pool(PoolInfo $pool, \Closure $stats): PoolTelemetry
    {
        return new OpenTelemetryPool($this->meter, $pool, $stats);
    }
}
