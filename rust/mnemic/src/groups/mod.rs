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

mod choosing;
mod rules;
pub(crate) mod sent_again;
mod servers;

#[cfg(test)]
mod traces;
#[cfg(test)]
mod world;

pub(crate) use choosing::{Answer, Ask, CallKey, Left, Refusal, Time};
pub(crate) use rules::{Decision, Options, Rules, Timers};
pub(crate) use servers::{Failure, Link, ServerKey, ServerState, State, View, Way};
