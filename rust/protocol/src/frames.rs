// SPDX-License-Identifier: Apache-2.0

//! Every frame but the result schema and the row: the client frames' builders and the server frames' parsers
//! (`connection.md`, `requests.md`, `push.md`).

use crate::error::{ErrorClass, ProtocolError, ServerError, SessionState, ValueError};
use crate::framing::{Opcode, encode_frame};
use crate::params::{Parameter, decode_key};
use crate::reader::{Reader, Result};
use crate::text::is_blank;
use crate::values::{Key, MAX_TICKS, Uuid};

/// The one version of the protocol (`connection.md#protocol-version`).
pub const PROTOCOL_VERSION: u16 = 1;
/// How many bytes of a Ping's payload its Pong echoes.
pub const MAX_PING_ECHO: usize = 64;

/// Rows `offset .. offset + limit` of a statement's result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    /// The page's first row, 0 to 2,147,483,647.
    pub offset: i32,
    /// The number of rows, 1 to 2,147,483,647.
    pub limit: i32,
}

/// How a statement's result is delivered (`requests.md#flags`); none changes what it computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RequestOptions {
    /// Ask the `ResultEnd` to carry the number of rows the statement returns.
    pub include_total_count: bool,
    /// Ask the result schema to carry the read sources of its columns.
    pub read_sources: bool,
    /// Ask for one page of the result.
    pub page: Option<Page>,
}

impl RequestOptions {
    /// The flags byte of an `ExecuteMql` carrying these options.
    #[must_use]
    pub fn flags(&self) -> u8 {
        u8::from(self.include_total_count) | u8::from(self.read_sources) << 1 | u8::from(self.page.is_some()) << 2
    }
}

/// One statement: its text, its parameters and its request options.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ExecuteMql {
    /// The MQL text, sent as written.
    pub mql: String,
    /// The parameters, by name.
    pub parameters: Vec<Parameter>,
    /// The request options.
    pub options: RequestOptions,
}

fn text_u16(out: &mut Vec<u8>, text: &str, what: &str) -> std::result::Result<(), ValueError> {
    let n = u16::try_from(text.len()).map_err(|_| {
        ValueError::new(format!("{what} is {} bytes of UTF-8, more than the 65,535 its length allows", text.len()))
    })?;
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    Ok(())
}

/// A `Connect`'s body: the identifier, protocol version 1, the database name, the user name and the password.
pub fn connect_body(id: u32, database: &str, user: &str, password: &str) -> std::result::Result<Vec<u8>, ValueError> {
    let mut body = Vec::with_capacity(12 + database.len() + user.len() + password.len());
    body.extend_from_slice(&id.to_le_bytes());
    body.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    text_u16(&mut body, database, "the database name")?;
    text_u16(&mut body, user, "the user name")?;
    text_u16(&mut body, password, "the password")?;
    Ok(body)
}

/// An `ExecuteMql`'s body: the identifier, the flags, the page, the text and the parameters.
pub fn execute_body(id: u32, request: &ExecuteMql) -> std::result::Result<Vec<u8>, ValueError> {
    let mut body = Vec::with_capacity(16 + request.mql.len() + 16 * request.parameters.len());
    body.extend_from_slice(&id.to_le_bytes());
    body.push(request.options.flags());
    if let Some(page) = request.options.page {
        if page.offset < 0 {
            return Err(ValueError::new(format!("a page's offset lies from 0 to 2147483647, not {}", page.offset)));
        }
        if page.limit < 1 {
            return Err(ValueError::new(format!("a page's limit lies from 1 to 2147483647, not {}", page.limit)));
        }
        body.extend_from_slice(&page.offset.to_le_bytes());
        body.extend_from_slice(&page.limit.to_le_bytes());
    }
    let length = i32::try_from(request.mql.len())
        .map_err(|_| ValueError::new("the statement's text is longer than its 32-bit length holds"))?;
    body.extend_from_slice(&length.to_le_bytes());
    body.extend_from_slice(request.mql.as_bytes());
    let count = u16::try_from(request.parameters.len())
        .map_err(|_| ValueError::new("a statement carries at most 65,535 parameters"))?;
    body.extend_from_slice(&count.to_le_bytes());
    for (i, parameter) in request.parameters.iter().enumerate() {
        if request.parameters[..i].iter().any(|p| p.name == parameter.name) {
            return Err(ValueError::new(format!("the parameter @{} is bound twice", parameter.name)));
        }
        let name = u8::try_from(parameter.name.len()).map_err(|_| {
            ValueError::new(format!("the parameter name {:?} is longer than 255 bytes of UTF-8", parameter.name))
        })?;
        body.push(name);
        body.extend_from_slice(parameter.name.as_bytes());
        parameter
            .value
            .encode(&mut body)
            .map_err(|e| ValueError::new(format!("parameter @{}: {e}", parameter.name)))?;
    }
    Ok(body)
}

/// Appends a whole `Connect` frame.
pub fn encode_connect(
    out: &mut Vec<u8>,
    id: u32,
    database: &str,
    user: &str,
    password: &str,
) -> std::result::Result<(), ValueError> {
    encode_frame(out, Opcode::Connect, &connect_body(id, database, user, password)?);
    Ok(())
}

/// Appends a whole `ExecuteMql` frame.
pub fn encode_execute(out: &mut Vec<u8>, id: u32, request: &ExecuteMql) -> std::result::Result<(), ValueError> {
    encode_frame(out, Opcode::ExecuteMql, &execute_body(id, request)?);
    Ok(())
}

/// Appends a whole `ResetSession` frame.
pub fn encode_reset(out: &mut Vec<u8>, id: u32) {
    encode_frame(out, Opcode::ResetSession, &id.to_le_bytes());
}

/// Appends a whole `CancelRequest` frame naming the `ExecuteMql` to cancel.
pub fn encode_cancel(out: &mut Vec<u8>, target: u32) {
    encode_frame(out, Opcode::CancelRequest, &target.to_le_bytes());
}

/// Appends a whole `Ping` frame with an opaque payload.
pub fn encode_ping(out: &mut Vec<u8>, payload: &[u8]) {
    encode_frame(out, Opcode::Ping, payload);
}

/// The `Ok` frame answering a successful `Connect`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectOk {
    /// The `Connect`'s identifier.
    pub request_id: u32,
    /// The bound database's schema level, 0 on a server-level connection.
    pub schema_level: i32,
    /// The protocol version, 1.
    pub protocol_version: u16,
    /// The server's release, for diagnostics only.
    pub server_version: String,
}

/// The `Ok` frame answering a successful `ResetSession`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetOk {
    /// The `ResetSession`'s identifier.
    pub request_id: u32,
    /// The bound database's schema level.
    pub schema_level: i32,
}

/// An `Error` frame: a request failed or was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorFrame {
    /// The request answered.
    pub request_id: u32,
    /// What the session holds once the request settled.
    pub session_state: SessionState,
    /// The message, for people.
    pub message: String,
    /// The class.
    pub class: ErrorClass,
    /// The stable code.
    pub code: String,
}

impl ErrorFrame {
    /// The frame as a [`ServerError`] carrying its session state.
    #[must_use]
    pub fn to_error(&self) -> ServerError {
        ServerError::new(self.class, self.code.clone(), self.message.clone(), Some(self.session_state))
    }
}

/// A `ResultEnd` frame, which ends an answer with rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResultEnd {
    /// The request answered.
    pub request_id: u32,
    /// What the session holds once the request settled.
    pub session_state: SessionState,
    /// False for the rows of a query, true for the rows of a statement that ran to completion, such as a write's
    /// `RETURNING`, which are its outcome even when the request was cancelled.
    pub statement_outcome: bool,
    /// The statement's row count when the request asked for it, and −1 otherwise.
    pub total_count: i64,
}

/// What an `MqlOk` reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultKind {
    /// A count of the documents a statement changed, which may be zero.
    Affected,
    /// Done, with no count.
    Done,
}

/// What a subscription receives, as the `MqlOk` answering its `SUBSCRIBE` names it (`push.md#subscription-kinds`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubscriptionKind {
    /// `SUBSCRIBE TO …`: change notifications without a source.
    Change,
    /// `SUBSCRIBE TO DEPENDENCY …`: change notifications with a source.
    Dependency,
    /// `SUBSCRIBE TO PLUGIN … CHANNEL …`: plugin notifications.
    Plugin,
}

impl SubscriptionKind {
    /// The kind's byte.
    #[must_use]
    pub const fn as_byte(self) -> u8 {
        match self {
            Self::Change => 1,
            Self::Dependency => 2,
            Self::Plugin => 3,
        }
    }

    /// The kind's name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Change => "change",
            Self::Dependency => "dependency",
            Self::Plugin => "plugin",
        }
    }
}

/// A subscription an `MqlOk` names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SubscriptionRef {
    /// The identifier, 1 to 255 bytes, compared byte for byte.
    pub id: String,
    /// The kind, which decides the pushes the identifier carries.
    pub kind: SubscriptionKind,
}

/// An `MqlOk` frame, which answers a statement that returns no rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MqlOk {
    /// The request answered.
    pub request_id: u32,
    /// What the session holds once the request settled.
    pub session_state: SessionState,
    /// What the statement reports.
    pub result_kind: ResultKind,
    /// The documents affected, 0 when the kind is done.
    pub affected_count: i64,
    /// A message for people, never parsed for meaning.
    pub message: String,
    /// The transaction `BEGIN TRANSACTION` began or `JOIN TRANSACTION` joined.
    pub transaction_id: Option<Uuid>,
    /// The subscription `SUBSCRIBE` made.
    pub subscription: Option<SubscriptionRef>,
}

/// A `Pong` frame, echoing a Ping's first 64 bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pong {
    /// The echoed bytes.
    pub echo: Vec<u8>,
}

/// The kind of change a change notification reports (`push.md#change-types`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeType {
    /// The document was inserted.
    Insert,
    /// The document was changed in place.
    Update,
    /// The document was deleted.
    Delete,
    /// A temporal document's validity was ended.
    TemporalEnd,
    /// A temporal document received a new version.
    InsertVersion,
    /// A temporal document's current version changed because a future version took effect.
    VersionActivated,
    /// A temporal document's current version changed because the active version expired.
    VersionExpired,
    /// The document was sealed.
    Seal,
    /// The document was unsealed.
    Unseal,
}

impl ChangeType {
    const ALL: [Self; 9] = [
        Self::Insert,
        Self::Update,
        Self::Delete,
        Self::TemporalEnd,
        Self::InsertVersion,
        Self::VersionActivated,
        Self::VersionExpired,
        Self::Seal,
        Self::Unseal,
    ];

    /// The change type's exact name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Insert => "Insert",
            Self::Update => "Update",
            Self::Delete => "Delete",
            Self::TemporalEnd => "TemporalEnd",
            Self::InsertVersion => "InsertVersion",
            Self::VersionActivated => "VersionActivated",
            Self::VersionExpired => "VersionExpired",
            Self::Seal => "Seal",
            Self::Unseal => "Unseal",
        }
    }

    /// The change type of an exact name, matched with case.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == name)
    }
}

/// A `ChangeNotification`: one committed change to a document a subscription watches, its key and never its contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeNotification {
    /// The subscription the change reached.
    pub subscription_id: String,
    /// The changed document's collection, `[Namespace].[Collection]`.
    pub collection: String,
    /// The changed document's key.
    pub key: Key,
    /// The kind of change.
    pub change_type: ChangeType,
    /// The commit's instant, or the temporal boundary's, in UTC ticks.
    pub timestamp: i64,
    /// For a dependency subscription, the referenced document whose change reached this one.
    pub source: Option<(String, Key)>,
}

/// A `SchemaChanged` push: a committed migration raised the bound database's schema level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchemaChanged {
    /// The new schema level.
    pub schema_level: i32,
}

/// A `PluginNotification`: an event a plugin emitted on a channel a plugin subscription watches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginNotification {
    /// The subscription the event reached.
    pub subscription_id: String,
    /// The emitting plugin's identity.
    pub plugin_id: Uuid,
    /// The channel, with case.
    pub channel: String,
    /// The event's bytes, the plugin's to interpret.
    pub payload: Vec<u8>,
}

/// A `SubscriptionEnded`: the server ended a change subscription while the session continues.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionEnded {
    /// The ended subscription.
    pub subscription_id: String,
    /// Why, as `User / COLLECTION_NOT_FOUND`.
    pub error: ServerError,
}

/// A `SessionTerminated`: the last frame of a connection whose session the server ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTerminated {
    /// Why, as `Cancellation / SESSION_TERMINATED`.
    pub error: ServerError,
}

fn session_state(r: &mut Reader<'_>) -> Result<SessionState> {
    let byte = r.u8("the session state")?;
    SessionState::from_byte(byte).ok_or_else(|| r.fail(format_args!("0x{byte:02x} is no session state")))
}

fn subscription_id(r: &mut Reader<'_>) -> Result<String> {
    let n = r.u16("the subscription identifier's length")?;
    if !(1..=255).contains(&n) {
        return Err(r.fail(format_args!("a subscription identifier is {n} bytes, outside 1 to 255")));
    }
    Ok(r.text(usize::from(n), "the subscription identifier")?.to_owned())
}

fn error_class(r: &mut Reader<'_>) -> Result<ErrorClass> {
    let byte = r.u8("the error class")?;
    ErrorClass::from_byte(byte).ok_or_else(|| r.fail(format_args!("{byte} is no error class")))
}

fn error_code(r: &mut Reader<'_>) -> Result<String> {
    let n = r.u8("the error code's length")?;
    if n == 0 {
        return Err(r.fail("its error code is empty"));
    }
    Ok(r.text(usize::from(n), "the error code")?.to_owned())
}

fn schema_level(r: &mut Reader<'_>) -> Result<i32> {
    let level = r.i32("the schema level")?;
    if level < 0 {
        return Err(r.fail(format_args!("it reports the negative schema level {level}")));
    }
    Ok(level)
}

impl ConnectOk {
    /// Parses the body of an `Ok` frame answering a `Connect`.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "a Connect-Ok");
        let request_id = r.u32("the request identifier")?;
        let schema_level = schema_level(&mut r)?;
        let protocol_version = r.u16("the protocol version")?;
        if protocol_version != PROTOCOL_VERSION {
            return Err(r.fail(format_args!(
                "it reports protocol version {protocol_version}; this client speaks only version 1"
            )));
        }
        let server_version = r.text_u16("the server version")?.to_owned();
        r.finish()?;
        if is_blank(&server_version) {
            return Err(r.fail("its server version is empty or white space"));
        }
        Ok(Self { request_id, schema_level, protocol_version, server_version })
    }
}

impl ResetOk {
    /// Parses the body of an `Ok` frame answering a `ResetSession`.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "a Reset-Ok");
        let request_id = r.u32("the request identifier")?;
        let schema_level = schema_level(&mut r)?;
        r.finish()?;
        Ok(Self { request_id, schema_level })
    }
}

impl ErrorFrame {
    /// Parses the body of an `Error` frame.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "an Error");
        let request_id = r.u32("the request identifier")?;
        let session_state = session_state(&mut r)?;
        let message = r.text_u16("the message")?.to_owned();
        let class = error_class(&mut r)?;
        let code = error_code(&mut r)?;
        r.finish()?;
        Ok(Self { request_id, session_state, message, class, code })
    }
}

impl ResultEnd {
    /// Parses the body of a `ResultEnd` frame.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "a ResultEnd");
        let request_id = r.u32("the request identifier")?;
        let session_state = session_state(&mut r)?;
        let statement_outcome = match r.u8("the statement outcome")? {
            0 => false,
            1 => true,
            v => return Err(r.fail(format_args!("it has the statement outcome {v}"))),
        };
        let total_count = r.i64("the total count")?;
        if total_count < -1 {
            return Err(r.fail(format_args!("it has the total count {total_count}")));
        }
        r.finish()?;
        Ok(Self { request_id, session_state, statement_outcome, total_count })
    }
}

impl MqlOk {
    /// Parses the body of an `MqlOk` frame.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "an MqlOk");
        let request_id = r.u32("the request identifier")?;
        let session_state = session_state(&mut r)?;
        let result_kind = match r.u8("the result kind")? {
            1 => ResultKind::Affected,
            2 => ResultKind::Done,
            v => return Err(r.fail(format_args!("it has the result kind {v}"))),
        };
        let affected_count = r.i64("the affected count")?;
        if affected_count < 0 {
            return Err(r.fail(format_args!("it has the negative affected count {affected_count}")));
        }
        if result_kind == ResultKind::Done && affected_count != 0 {
            return Err(r.fail("it is of kind done with a nonzero count"));
        }
        let message = r.text_u16("the message")?.to_owned();
        let transaction_id =
            if r.marker("the transaction marker")? { Some(r.guid("the transaction identifier")?) } else { None };
        let subscription = if r.marker("the subscription marker")? {
            let id = subscription_id(&mut r)?;
            let kind = match r.u8("the subscription kind")? {
                1 => SubscriptionKind::Change,
                2 => SubscriptionKind::Dependency,
                3 => SubscriptionKind::Plugin,
                v => {
                    return Err(r.fail(format_args!("it names the subscription kind {v}, which is none of 1, 2 and 3")));
                }
            };
            Some(SubscriptionRef { id, kind })
        } else {
            None
        };
        r.finish()?;
        Ok(Self { request_id, session_state, result_kind, affected_count, message, transaction_id, subscription })
    }
}

impl Pong {
    /// Parses the body of a `Pong` frame, whose echo holds at most 64 bytes.
    pub fn parse(body: &[u8]) -> Result<Self> {
        if body.len() > MAX_PING_ECHO {
            return Err(ProtocolError::body(format!(
                "a Pong echoes {} bytes, more than the 64 the server keeps",
                body.len()
            )));
        }
        Ok(Self { echo: body.to_vec() })
    }
}

impl ChangeNotification {
    /// Parses the body of a `ChangeNotification` frame.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "a ChangeNotification");
        let subscription_id = subscription_id(&mut r)?;
        let collection = r.text_u16("the collection")?.to_owned();
        let key = decode_key(&mut r, "the document key")?;
        let change = r.text_u16("the change type")?;
        let change_type =
            ChangeType::from_name(change).ok_or_else(|| r.fail(format_args!("{change:?} is no change type")))?;
        let timestamp = r.i64("the timestamp")?;
        if !(0..=MAX_TICKS).contains(&timestamp) {
            return Err(r.fail(format_args!("its timestamp {timestamp} lies outside 0 to {MAX_TICKS} ticks")));
        }
        let source = if r.marker("the source marker")? {
            let collection = r.text_u16("the source collection")?.to_owned();
            Some((collection, decode_key(&mut r, "the source key")?))
        } else {
            None
        };
        r.finish()?;
        Ok(Self { subscription_id, collection, key, change_type, timestamp, source })
    }
}

impl SchemaChanged {
    /// Parses the body of a `SchemaChanged` frame.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "a SchemaChanged");
        let schema_level = schema_level(&mut r)?;
        r.finish()?;
        Ok(Self { schema_level })
    }
}

impl PluginNotification {
    /// Parses the body of a `PluginNotification` frame.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "a PluginNotification");
        let subscription_id = subscription_id(&mut r)?;
        let plugin_id = r.guid("the plugin identity")?;
        let channel = r.text_u16("the channel")?.to_owned();
        let n = r.length_i32("the payload's length")?;
        let payload = r.take(n, "the payload")?.to_vec();
        r.finish()?;
        Ok(Self { subscription_id, plugin_id, channel, payload })
    }
}

impl SubscriptionEnded {
    /// Parses the body of a `SubscriptionEnded` frame, which only ever carries `User / COLLECTION_NOT_FOUND`.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "a SubscriptionEnded");
        let subscription_id = subscription_id(&mut r)?;
        let message = r.text_u16("the message")?.to_owned();
        let class = error_class(&mut r)?;
        let code = error_code(&mut r)?;
        r.finish()?;
        if class != ErrorClass::User || code != "COLLECTION_NOT_FOUND" {
            return Err(r.fail(format_args!("it carries {class}/{code}, not User/COLLECTION_NOT_FOUND")));
        }
        Ok(Self { subscription_id, error: ServerError::new(class, code, message, None) })
    }
}

impl SessionTerminated {
    /// Parses the body of a `SessionTerminated` frame, which only ever carries `Cancellation / SESSION_TERMINATED`.
    pub fn parse(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body, "a SessionTerminated");
        let message = r.text_u16("the message")?.to_owned();
        let class = error_class(&mut r)?;
        let code = error_code(&mut r)?;
        r.finish()?;
        if class != ErrorClass::Cancellation || code != "SESSION_TERMINATED" {
            return Err(r.fail(format_args!("it carries {class}/{code}, not Cancellation/SESSION_TERMINATED")));
        }
        Ok(Self { error: ServerError::new(class, code, message, None) })
    }
}
