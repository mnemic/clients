// SPDX-License-Identifier: Apache-2.0

//! Statements: MQL text and the parameters it names, where every value is a parameter and never text.

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use mnemic_protocol::{
    DeclaredRead, ExecuteMql, Page, Param, Parameter, Position, RequestOptions, Scanner, ServerReport, TokenKind, Uuid,
};

use crate::address::{Reads, staleness_ms};
use crate::bind::ToParameter;
use crate::error::{BatchError, BatchStep, Error, Result};

/// Writes a name as MQL text: `[`, the name with each `]` doubled, and `]` (`syntax.md#characters-in-a-bracketed-name`),
/// so `O'Brien` is `[O'Brien]` and `a]b` is `[a]]b]`. Only a name MQL reads as no name is refused, by the rule
/// `names.json` names: an empty one (`empty`), one of white space alone (`white-space`) and one holding NUL (`nul`).
pub fn quote_name(name: &str) -> Result<String> {
    mnemic_protocol::write_name(name).map_err(|rule| {
        Error::Refused(crate::error::Refusal {
            message: format!("the name {name:?} cannot be written in MQL: {rule}"),
            rule: Some(rule.as_str()),
        })
    })
}

/// What a scanned construct is, as a refusal names it.
fn construct(kind: TokenKind) -> &'static str {
    match kind {
        TokenKind::String => "string literal",
        TokenKind::Name => "bracketed name",
        TokenKind::LineComment => "line comment",
        TokenKind::BlockComment => "block comment",
        _ => "token",
    }
}

/// Whether a character would join a parameter or a name it touches.
fn is_name_char(c: char) -> bool {
    c == '_' || c == '@' || c.is_alphanumeric()
}

/// How a value is written while the text is scanned: as a parameter, before its number is known.
const PROBE: &str = "@p0";

/// A name written as MQL text: each part bracketed by [`quote_name`] and the parts joined by `.`, such as
/// `[Shop].[Orders]` or `[Sales [EU]]].[Orders]`. A statement template writes it as text, never as a parameter.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Name(String);

impl Name {
    /// The name of these parts, refusing a part MQL reads as no name.
    pub fn new<I, S>(parts: I) -> Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let quoted = parts.into_iter().map(|p| quote_name(p.as_ref())).collect::<Result<Vec<_>>>()?;
        if quoted.is_empty() {
            return Err(Error::refused("a name has at least one part"));
        }
        Ok(Self(quoted.join(".")))
    }

    /// The bracketed text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug)]
enum Part {
    Text(String),
    Value(Param),
}

/// Composes a statement from text, names and values: [`text`](Self::text) appends MQL as written,
/// [`name`](Self::name) a bracketed name, and [`value`](Self::value) a parameter that binds the value, never its text,
/// so no value can change what the statement means. A value may stand wherever MQL takes a parameter, an array
/// literal's elements included, never inside a string literal, a bracketed name or a comment, nor touching a name. The
/// `mql!` macro writes these calls, and checks where its values stand when it compiles wherever its format string alone
/// decides it, leaving to [`build`](Self::build) what a `[` after a composed statement or a name opens.
#[derive(Clone, Debug, Default)]
pub struct StatementBuilder {
    parts: Vec<Part>,
    refusal: Option<Error>,
}

impl StatementBuilder {
    /// A builder that holds nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn refuse(&mut self, error: Error) {
        if self.refusal.is_none() {
            self.refusal = Some(error);
        }
    }

    /// Appends MQL text as written.
    pub fn text(&mut self, mql: &str) -> &mut Self {
        self.parts.push(Part::Text(mql.to_owned()));
        self
    }

    /// Appends a name, its parts bracketed and joined by `.`.
    pub fn name<I, S>(&mut self, parts: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        match Name::new(parts) {
            Ok(name) => self.parts.push(Part::Text(name.0)),
            Err(e) => self.refuse(e),
        }
        self
    }

    /// Appends a parameter bound to `value`, written `@p1`, `@p2` and on.
    pub fn value<T: ToParameter + ?Sized>(&mut self, value: &T) -> &mut Self {
        match value.to_parameter() {
            Ok(param) => self.parts.push(Part::Value(param)),
            Err(e) => self.refuse(e),
        }
        self
    }

    /// Appends whatever an interpolation in `mql!` stands for: a [`Name`] as text, a [`Statement`] composed by the
    /// macro or a builder with its values still parameters, and any other value as a parameter.
    pub fn interpolate<T: Interpolate + ?Sized>(&mut self, value: &T) -> &mut Self {
        value.interpolate_into(self);
        self
    }

    /// The statement, or the first refusal: a value that cannot be bound, a name MQL reads as no name, a value where
    /// no parameter can stand, or text that ends inside a string literal, a bracketed name or a block comment. The
    /// text is read whole by MQL's lexical rules (`syntax.md`), so a value may stand inside an array literal, and a name
    /// holding `'` or a doubled `]` hides nothing after it.
    pub fn build(&self) -> Result<Statement> {
        if let Some(e) = &self.refusal {
            return Err(e.clone());
        }
        let mut probe = String::new();
        let mut values = Vec::new();
        for part in &self.parts {
            match part {
                Part::Text(t) => probe.push_str(t),
                Part::Value(_) => {
                    values.push(probe.len());
                    probe.push_str(PROBE);
                }
            }
        }
        let tokens: Vec<_> = Scanner::new(&probe).collect();
        let touching =
            || Error::refused("a statement places a value touching a name; separate it with a space or punctuation");
        for (i, &at) in values.iter().enumerate() {
            // A value begins with `@`, so the first token that ends past it holds it: the value's own, or what it
            // stands inside.
            let token = tokens.iter().find(|t| t.end > at);
            if let Some(token) = token.filter(|t| t.start != at || t.kind != TokenKind::Parameter) {
                return Err(Error::refused(format!(
                    "a statement places a value inside a {}, where no parameter can stand",
                    construct(token.kind)
                )));
            }
            if values.get(i + 1) == Some(&(at + PROBE.len())) {
                return Err(Error::refused("a statement places two values side by side"));
            }
            if probe[..at].chars().next_back().is_some_and(is_name_char)
                || probe[at + PROBE.len()..].chars().next().is_some_and(is_name_char)
            {
                return Err(touching());
            }
        }
        if let Some(last) = tokens.last().filter(|t| !t.closed) {
            return Err(Error::refused(format!("a statement ends inside a {}", construct(last.kind))));
        }
        let used: HashSet<&str> = tokens
            .iter()
            .filter(|t| t.kind == TokenKind::Parameter && !values.contains(&t.start))
            .map(|t| &probe[t.start + 1..t.end])
            .collect();
        let mut text = String::new();
        let mut parameters = Vec::new();
        let mut next = 1;
        for part in &self.parts {
            match part {
                Part::Text(t) => text.push_str(t),
                Part::Value(param) => {
                    let mut name = format!("p{next}");
                    while used.contains(name.as_str()) {
                        next += 1;
                        name = format!("p{next}");
                    }
                    next += 1;
                    text.push('@');
                    text.push_str(&name);
                    parameters.push(Parameter::new(name, param.clone()));
                }
            }
        }
        Ok(Statement {
            text,
            parameters,
            options: RequestOptions::default(),
            timeout: None,
            refusal: None,
            parts: Some(self.parts.clone()),
            route: Route::default(),
        })
    }

    /// The statement, carrying the first refusal to the call that sends it, as `mql!` expands to.
    #[doc(hidden)]
    #[must_use]
    pub fn finish(&self) -> Statement {
        self.build().unwrap_or_else(Statement::refused)
    }
}

/// What a `mql!` interpolation or [`StatementBuilder::interpolate`] appends: a [`Name`] as text, a [`Statement`]
/// composed by the macro or a builder with its values still parameters, and any value [`ToParameter`] binds as a
/// parameter.
pub trait Interpolate {
    /// Appends this interpolation.
    fn interpolate_into(&self, builder: &mut StatementBuilder);
}

impl<T: ToParameter + ?Sized> Interpolate for T {
    fn interpolate_into(&self, builder: &mut StatementBuilder) {
        builder.value(self);
    }
}

impl Interpolate for Name {
    fn interpolate_into(&self, builder: &mut StatementBuilder) {
        builder.parts.push(Part::Text(self.0.clone()));
    }
}

impl Interpolate for Statement {
    fn interpolate_into(&self, builder: &mut StatementBuilder) {
        if let Some(e) = &self.refusal {
            builder.refuse(e.clone());
            return;
        }
        match &self.parts {
            Some(parts) => builder.parts.extend(parts.iter().cloned()),
            None => builder.refuse(Error::refused(
                "a statement written with its own named parameters cannot be interpolated into another; compose it with mql! or a StatementBuilder",
            )),
        }
    }
}

/// One statement: its MQL text, the parameters it names, how its result is delivered and how long it may take. Its
/// values reach the server only as parameters.
///
/// A statement is written as text with `@name` parameters, `Statement::new(text).bind(name, value)`, or by the
/// [`mql!`](crate::mql) macro or a [`StatementBuilder`], which place each value as a parameter of its own. A value
/// that cannot be bound is carried to the call that sends the statement, which refuses it before writing anything.
#[derive(Clone, Debug)]
pub struct Statement {
    text: String,
    parameters: Vec<Parameter>,
    options: RequestOptions,
    timeout: Option<Duration>,
    refusal: Option<Error>,
    parts: Option<Vec<Part>>,
    route: Route,
}

/// What a statement says itself of the server it runs on.
#[derive(Clone, Debug, Default)]
struct Route {
    reads: Option<Reads>,
    staleness: Option<Duration>,
    after: Option<String>,
}

impl Statement {
    /// MQL text, sent as written, with no parameters yet.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            parameters: Vec::new(),
            options: RequestOptions::default(),
            timeout: None,
            refusal: None,
            parts: None,
            route: Route::default(),
        }
    }

    fn refused(error: Error) -> Self {
        Self { refusal: Some(error), ..Self::new(String::new()) }
    }

    /// A builder that composes a statement from text, names and values.
    #[must_use]
    pub fn builder() -> StatementBuilder {
        StatementBuilder::new()
    }

    /// Binds `@name` to `value`, by the binding rules of its Rust type; names compare exactly, with case.
    #[must_use]
    pub fn bind<T: ToParameter + ?Sized>(mut self, name: &str, value: &T) -> Self {
        if self.refusal.is_some() {
            return self;
        }
        let name = name.strip_prefix('@').unwrap_or(name);
        if self.parameters.iter().any(|p| p.name == name) {
            self.refusal = Some(Error::refused(format!("the parameter @{name} is bound twice")));
            return self;
        }
        match value.to_parameter() {
            Ok(param) => self.parameters.push(Parameter::new(name, param)),
            Err(e) => self.refusal = Some(prefix(e, name)),
        }
        self.parts = None;
        self
    }

    /// Asks the answer to carry the number of rows the statement returns.
    #[must_use]
    pub fn with_total_count(mut self) -> Self {
        self.options.include_total_count = true;
        self
    }

    /// Asks the result schema to carry the read sources of its columns.
    #[must_use]
    pub fn with_read_sources(mut self) -> Self {
        self.options.read_sources = true;
        self
    }

    /// Asks for rows `offset .. offset + limit` of the statement's result.
    #[must_use]
    pub fn with_page(mut self, offset: u32, limit: u32) -> Self {
        match (i32::try_from(offset), i32::try_from(limit)) {
            (Ok(offset), Ok(limit)) if limit >= 1 => self.options.page = Some(Page { offset, limit }),
            _ => {
                self.refusal = Some(Error::refused(format!(
                    "a page's offset lies from 0 to 2147483647 and its limit from 1 to 2147483647, not {offset} and {limit}"
                )));
            }
        }
        self
    }

    /// Asks an error answering the statement to say whether its failure left a commit in doubt, which is then an
    /// [`Error::TransactionOutcomeUnknown`] naming the transaction. A server of the 1.0 releases refuses the statement
    /// with `MALFORMED_REQUEST`.
    #[must_use]
    pub fn with_commit_outcome(mut self) -> Self {
        self.options.report_commit_outcome = true;
        self
    }

    /// Names the transaction the statement commits in on its own, so the program knows it before the commit. The server
    /// refuses it, and ends what the session holds, inside a transaction or a migration, and a server of the 1.0 releases
    /// refuses it with `MALFORMED_REQUEST`. It identifies the commit and deduplicates nothing.
    #[must_use]
    pub fn with_transaction_id(mut self, transaction: Uuid) -> Self {
        self.options.transaction_id = Some(transaction);
        self
    }

    /// Cancels the statement when it has not answered within `timeout`. A cancelled statement's own answer decides
    /// what the call reports: a write that completed is reported, never cancelled.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// The MQL text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The parameters.
    #[must_use]
    pub fn parameters(&self) -> &[Parameter] {
        &self.parameters
    }

    /// The request options.
    #[must_use]
    pub fn options(&self) -> RequestOptions {
        self.options
    }

    /// The timeout.
    #[must_use]
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// Where this statement may run, in place of the pool's [`Config::with_reads`](crate::Config::with_reads). Any but
    /// [`Reads::Writable`] makes it a declared read, one given to `execute` too, which the server refuses before it runs
    /// when it would write (`server-groups.md#choose-where-reads-go`). On a single connection or a lease it declares the read
    /// and changes no server. A statement of a transaction or a batch takes none.
    #[must_use]
    pub fn with_reads(mut self, reads: Reads) -> Self {
        self.route.reads = Some(reads);
        self
    }

    /// How old the data of this declared read may be, from 1 ms to 1 h, in place of the pool's
    /// [`Config::with_staleness`](crate::Config::with_staleness).
    #[must_use]
    pub fn with_staleness(mut self, age: Duration) -> Self {
        self.route.staleness = Some(age);
        self
    }

    /// Reads what another process wrote: the text of the position its answer told, an
    /// [`Outcome::position`](crate::Outcome::position) or a [`Pool::position`](crate::Pool::position). One of another server
    /// group or database is refused before anything is sent, and so is every one where the server told of no group.
    #[must_use]
    #[allow(clippy::needless_pass_by_value)]
    pub fn with_after(mut self, position: impl ToString) -> Self {
        self.route.after = Some(position.to_string());
        self
    }

    pub(crate) fn reads(&self) -> Option<Reads> {
        self.route.reads
    }

    pub(crate) fn staleness(&self) -> Option<Duration> {
        self.route.staleness
    }

    pub(crate) fn after(&self) -> Result<Option<Position>> {
        self.route.after.as_deref().map(|text| text.parse::<Position>().map_err(Error::from)).transpose()
    }

    /// The statement sent as this declared read, and within this time.
    pub(crate) fn prepared(mut self, read: Option<DeclaredRead>, timeout: Option<Duration>) -> Self {
        (self.options.read, self.timeout) = (read, timeout);
        self
    }

    /// The statement for a session that stays on its server: declared as a read by its own `reads`, or as a `query` by the
    /// session's, where the server told of a group.
    pub(crate) fn on_session(
        &self,
        query: bool,
        opening: (Reads, Option<Duration>),
        report: Option<&ServerReport>,
        database: &str,
    ) -> Result<ExecuteMql> {
        let mut request = self.request()?;
        let after = self.after()?;
        if let Some(after) = &after
            && !report.is_some_and(|r| r.group == after.group && after.database.eq_ignore_ascii_case(database))
        {
            return Err(Error::refused("the position to read after is one of another server group or database"));
        }
        let reads = self.route.reads.or(query.then_some(opening.0)).unwrap_or(Reads::Writable);
        if request.options.read.is_none() && reads != Reads::Writable && report.is_some() {
            let max_staleness_ms = self.route.staleness.or(opening.1).and_then(staleness_ms).unwrap_or(0);
            // Current data has every write, so a current read names no position.
            let min_position = after.map(|after| after.value).filter(|_| max_staleness_ms > 0);
            request.options.read = Some(DeclaredRead { max_staleness_ms, min_position });
        }
        Ok(request)
    }

    /// The refusal the statement carries, when a value could not be bound or placed, and of a position or an age that is
    /// none.
    pub fn check(&self) -> Result<()> {
        if self.route.staleness.is_some_and(|age| staleness_ms(age).is_none()) {
            return Err(Error::refused("the staleness of a read lies from 1 ms to 1 h"));
        }
        self.after()?;
        self.refusal.clone().map_or(Ok(()), Err)
    }

    /// [`check`](Self::check) for a statement of a transaction, which runs where the transaction does.
    pub(crate) fn check_inside(&self) -> Result<()> {
        if self.route.reads.is_some() || self.route.staleness.is_some() || self.route.after.is_some() {
            return Err(Error::refused("a statement of a transaction runs on the server of the transaction"));
        }
        self.check()
    }

    pub(crate) fn request(&self) -> Result<ExecuteMql> {
        self.check()?;
        Ok(ExecuteMql { mql: self.text.clone(), parameters: self.parameters.clone(), options: self.options })
    }

    /// Whether a subscription may be made of the statement: the refusal it carries, and otherwise a refusal of a
    /// statement whose first word, past the white space MQL skips and comments, is not `SUBSCRIBE` in some case,
    /// `SUBSCRIBED`, `SUBSCRIBE1` and `UNSUBSCRIBE` among them, or that begins with no word, as one that begins with
    /// U+00A0 or any other white space does (`conventions.md#a-statements-first-word`). A connection asks before it
    /// sends the statement, a pool before it leases a connection for it.
    pub(crate) fn check_subscribe(&self) -> Result<()> {
        self.check()?;
        if mnemic_protocol::leading_word(&self.text).is_some_and(|word| word.eq_ignore_ascii_case("SUBSCRIBE")) {
            Ok(())
        } else {
            Err(Error::refused("a subscription is made by a SUBSCRIBE statement"))
        }
    }
}

/// A batch refused at its statement `at`, before anything was sent.
fn refused_at(at: usize, error: Error) -> Error {
    Error::Batch(Box::new(BatchError {
        step: BatchStep::Statement(at),
        outcomes: Vec::new(),
        error,
        rollback: None,
        stops: true,
    }))
}

/// The requests of a batch's statements, the batch refused at the first that carries a refusal or that no frame can hold. Found
/// only as it is sent, that one would leave the batch waiting for the statements sent before it.
pub(crate) fn batch_requests(statements: &[Statement]) -> Result<Vec<ExecuteMql>> {
    statements
        .iter()
        .enumerate()
        .map(|(at, statement)| {
            let request = statement.check_inside().and_then(|()| statement.request());
            let fits = |request| match mnemic_protocol::Connection::check_execute(&request) {
                Ok(()) => Ok(request),
                Err(too_long) => Err(Error::refused(too_long.to_string())),
            };
            request.and_then(fits).map_err(|e| refused_at(at, e))
        })
        .collect()
}

/// Whether a batch may be sent: refused at the first statement that carries a refusal, as [`batch_requests`] refuses
/// it, which a pool asks before it leases a connection for the batch.
pub(crate) fn check_batch(statements: &[Statement]) -> Result<()> {
    statements
        .iter()
        .enumerate()
        .try_for_each(|(at, statement)| statement.check_inside().map_err(|e| refused_at(at, e)))
}

fn prefix(error: Error, name: &str) -> Error {
    match error {
        Error::Refused(r) => Error::refused(format!("parameter @{name}: {}", r.message)),
        other => other,
    }
}

impl From<&str> for Statement {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl From<String> for Statement {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&String> for Statement {
    fn from(text: &String) -> Self {
        Self::new(text.as_str())
    }
}

impl From<&Statement> for Statement {
    fn from(statement: &Statement) -> Self {
        statement.clone()
    }
}

impl From<StatementBuilder> for Statement {
    fn from(builder: StatementBuilder) -> Self {
        builder.finish()
    }
}

impl From<&mut StatementBuilder> for Statement {
    fn from(builder: &mut StatementBuilder) -> Self {
        builder.finish()
    }
}
