// SPDX-License-Identifier: Apache-2.0

//! The sans-I/O protocol core of the Mnemic client.
//!
//! It turns requests into the bytes to write and the bytes read into events, and keeps every rule of the Mnemic
//! manual's protocol pages: framing and its size limits, every frame's layout, the parameter tags, result schemas
//! and row documents with every malformed rule, and one connection's state machine ([`Connection`]): request
//! identifiers, the pending-request window, each request's answer grammar and the order answers arrive in, the
//! session-state byte, the heartbeat's echoes, push routing by subscription identifier and kind, the schema level,
//! session termination and the fault category of every malformed frame. It also reads and writes MQL text as the lexer
//! does: bracketed names, and the [`Scanner`] that tells a template's names, arrays, strings, comments and parameters
//! apart and finds the word a statement begins with ([`leading_word`]). It owns no socket, timer or thread and depends
//! on nothing but the standard library, so the conformance kit drives it directly and any transport can sit above it.

#![forbid(unsafe_code)]

mod conn;
mod connect;
mod error;
mod frames;
mod framing;
mod group;
mod mql;
mod name_case;
mod params;
mod reader;
mod rows;
mod schema;
mod text;
mod values;

pub use crate::conn::{
    Cancel, CommandError, Connection, Event, Failure, MAX_PENDING_BYTES, MAX_PENDING_REQUESTS, Options, Phase,
    RequestKind,
};
pub use crate::connect::{
    Connect, Features, MAX_SESSION_PARAMETER_NAME, MAX_SESSION_PARAMETER_VALUE, MAX_SESSION_PARAMETERS,
    SessionParameter, order_session_parameters,
};
pub use crate::error::{
    COMMIT_OUTCOME_UNKNOWN, ErrorClass, FaultCategory, ProtocolError, ServerError, SessionState, ValueError,
};
pub use crate::frames::{
    AnnotationValue, ChangeNotification, ChangeType, CommitOutcome, ConnectOk, ErrorFrame, ExecuteMql, MAX_PING_ECHO,
    MqlOk, PROTOCOL_VERSION, Page, PluginNotification, Pong, RequestOptions, ResetOk, ResultEnd, ResultKind,
    SchemaChanged, SessionEnded, SessionTerminated, StatementAnnotations, SubscriptionEnded, SubscriptionKind,
    SubscriptionRef, connect_body, encode_cancel, encode_connect, encode_execute, encode_ping, encode_reset,
    execute_body,
};
pub use crate::framing::{
    FrameReader, FrameSpan, MAX_FRAME_LENGTH, MAX_FRAME_LENGTH_BEFORE_CONNECT, Opcode, encode_frame,
};
pub use crate::group::{
    DeclaredRead, ListedServer, MAX_SERVERS, MAX_STALENESS_MS, Position, ServerFlags, ServerReport, is_host, same_host,
};
pub use crate::mql::{
    NameRule, Scanner, Token, TokenKind, is_edit_verb, leading_word, read_name, read_names, value_start_pending,
    write_name,
};
pub use crate::params::{MAX_VECTOR_DIMENSIONS, Param, Parameter, Tag, check_vector};
pub use crate::rows::{Row, RowDecoder};
pub use crate::schema::{
    BindingKind, Computed, Field, FieldFlags, ObjectCheck, PolymorphicMapping, Read, ReadEntry, ReadMode, ReadSources,
    Reference, ReferenceBinding, ResultSchema, Subtype, Type, decode_result_schema,
};
pub use crate::text::{fold_case, is_blank, is_white_space, same_name, simple_uppercase};
pub use crate::values::{
    DateOnly, DateTime, Decimal, Key, MAX_DAY_NUMBER, MAX_OFFSET_MINUTES, MAX_TICKS, Object, PinnedReference,
    TICKS_PER_DAY, TICKS_PER_MINUTE, TICKS_PER_SECOND, TimeOnly, UNIX_EPOCH_DAY, UNIX_EPOCH_TICKS, Uuid, Value,
};
