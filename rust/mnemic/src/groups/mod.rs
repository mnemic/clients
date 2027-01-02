// SPDX-License-Identifier: Apache-2.0

//! What a client knows of several servers that hold the same data, and every choice it makes from that
//! (`server-groups.md#the-rules`), without I/O: [`Rules`] takes one event at a time, each with its time and with the
//! numbers drawn for it, and gives out what to do as a list of [`Decision`]s. It reads no clock, opens no socket, starts
//! no task and draws nothing, so the pools of both transports share it, and the conformance kit's `group-rules.json`
//! plays the same events to every client.
//!
//! - `rules.rs` holds the events, the timers and what follows from each event.
//! - `servers.rs` holds what is known of each server: its state, addresses, checks and reports, and the server list.
//! - `choosing.rs` holds which server a call is given, and what a declared read is sent with.
//! - `sent_again.rs` holds the table of what is sent again.
//!
//! Two files use them: `hub.rs` holds the pools of the servers, the watches and a call's way to a connection, and `work.rs`
//! sends work again and settles a lost `COMMIT`. Both APIs share the two, each with a [`hub::Transport`] of its own.

mod choosing;
pub(crate) mod hub;
mod rules;
pub(crate) mod sent_again;
mod servers;
pub(crate) mod work;

#[cfg(all(test, feature = "tokio", feature = "blocking"))]
mod drops;
#[cfg(all(test, feature = "tokio", feature = "blocking"))]
mod faults;
#[cfg(all(test, feature = "tokio", feature = "blocking"))]
mod scenarios;
#[cfg(test)]
mod traces;
#[cfg(test)]
mod world;

pub(crate) use choosing::{Answer, Ask, Attempts, CallKey, Left, Refusal};
pub(crate) use rules::{Decision, Options, Rules, Timers};
#[cfg(test)]
pub(crate) use servers::State;
pub(crate) use servers::{Failure, Link, ServerKey, ServerState, ServerView, Way};
