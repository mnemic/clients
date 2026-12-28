// SPDX-License-Identifier: Apache-2.0
// Everything the package exports whatever the runtime; each entry adds `connect` and `createClient` with its own transport.
export {
  MnemicConnectionError,
  MnemicError,
  MnemicProtocolError,
  MnemicSessionEndedError,
  MnemicTransactionOutcomeUnknownError,
} from './errors.ts';
export { MnemicUrlError, parseConnectionUrl } from './client/url.ts';
export type { ConnectionUrl, Reads, UrlRule } from './client/url.ts';
export type { ConnectionErrorReason, ErrorClass, ProtocolFaultCategory, RequestOutcome } from './errors.ts';
export { SessionState } from './protocol/constants.ts';
export { isBlank } from './protocol/fold.ts';
export type { ChangeType, DocumentKey, SubscriptionKind } from './protocol/server-frames.ts';
export type {
  FieldType,
  PolymorphicMapping,
  PolymorphicSubtype,
  ReadSource,
  ReadSourceEntry,
  ReadSources,
  ReferenceBinding,
  ResultCheck,
  ResultComputed,
  ResultField,
  ResultReference,
  ResultSchema,
  ResultSubtype,
} from './protocol/schema.ts';
export type { RoundingMode } from './values/calendar.ts';
export { DateOnly } from './values/date-only.ts';
export { DateTime } from './values/date-time.ts';
export type { RoundingOptions } from './values/date-time.ts';
export { Decimal } from './values/decimal.ts';
export type {
  InstantLike,
  PlainDateLike,
  PlainTimeLike,
  TemporalInstant,
  TemporalPlainDate,
  TemporalPlainTime,
  TemporalZonedDateTime,
  ZonedDateTimeLike,
} from './values/temporal.ts';
export { TimeOnly } from './values/time-only.ts';
export { float32, float64, guid, int16, int32, int64, int8, TypedParameter } from './values/typed.ts';
export type { TypedParameterType } from './values/typed.ts';
export { PinnedReference } from './values/value.ts';
export type { MqlObject, MqlValue, ParameterValue, Parameters, PinnedKey, Row, RowMeta } from './values/value.ts';
export { Connection } from './client/connection.ts';
export type { ConnectOptions, StatementAnswer } from './client/connection.ts';
export type { SessionParameter } from './protocol/connect.ts';
export { Client, Lease, MnemicPoolExhaustedError } from './client/pool.ts';
export type { AcquireOptions, ClientOptions, PoolOptions, PoolStats, TransactionOutcome } from './client/pool.ts';
export type { RequestOptions, ServerOptions } from './client/server-options.ts';
export { MnemicNoServerError } from './client/servers.ts';
export type { NoServerCode, ServerView } from './client/servers.ts';
export type { ServerState } from './groups/group-server.ts';
export { isRetryableError, MnemicBatchError, MnemicRollbackFailedError, Transaction } from './client/transaction.ts';
export type { BatchOptions, BatchStatement, Isolation, RetryOptions, TransactionOptions } from './client/transaction.ts';
export type { OpenTelemetryApi, TelemetryOptions } from './client/telemetry.ts';
export type { ExecuteResult, QueryOptions, QueryResult, ResultSummary } from './client/results.ts';
export { identifier, mql, Statement } from './client/statement.ts';
export { parseIdentifier, sameName } from './client/brackets.ts';
export { metaShape, MnemicRowShapeError, rowDecoder } from './client/decode.ts';
export type { FieldShape, RowShape } from './client/decode.ts';
export { Subscription } from './client/subscription.ts';
export type { ChangeNotification, Notification, PluginNotification, SubscribeOptions } from './client/subscription.ts';
export type { ExecuteOptions, ResultPage } from './protocol/client-frames.ts';
export { normalizeFingerprint } from './transport/fingerprint.ts';
export type { ClientCertificate, TlsOptions, Transport, TransportFactory, TransportTarget } from './transport/transport.ts';
