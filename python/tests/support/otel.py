# SPDX-License-Identifier: Apache-2.0
"""What the tests read back of the telemetry, whose providers a process sets once."""

from __future__ import annotations

from typing import Any, Final

from opentelemetry import metrics, trace
from opentelemetry.sdk.metrics import Counter, Histogram, MeterProvider, UpDownCounter
from opentelemetry.sdk.metrics.export import InMemoryMetricReader
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

SPANS: Final = InMemorySpanExporter()
METRICS: Final = InMemoryMetricReader(
    # Every pool of every test in the process is a series of its own, more than the 2,000 the SDK keeps by default.
    cardinality_limits=dict.fromkeys((Counter, Histogram, UpDownCounter), 1_000_000)
)


def _install() -> None:
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(SPANS))
    trace.set_tracer_provider(provider)
    metrics.set_meter_provider(MeterProvider(metric_readers=[METRICS]))


_install()


def points(name: str) -> list[Any]:
    """The data points of a metric, each of all that was measured until now."""
    data = METRICS.get_metrics_data()
    found: list[Any] = []
    for resource in data.resource_metrics if data else []:
        for scope in resource.scope_metrics:
            for metric in scope.metrics:
                if metric.name == name:
                    found.extend(metric.data.data_points)
    return found
