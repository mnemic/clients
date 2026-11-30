// SPDX-License-Identifier: Apache-2.0

//! What a subscription delivers: a change to a document it watches, or an event a plugin emitted
//! (`push.md#change-notifications`, `push.md#pluginnotification`).

use mnemic_protocol::{ChangeType, DateTime, Key, Uuid};

/// One notification of a subscription, in the order the server sent it.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Notification {
    /// A committed change to a document a change or dependency subscription watches.
    Change(Change),
    /// An event a plugin emitted on the channel a plugin subscription watches.
    Plugin(PluginEvent),
}

/// A committed change to a document: its identity, the kind of change and when it committed, never the document's
/// contents, which a program that needs them reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub(crate) collection: String,
    pub(crate) key: Key,
    pub(crate) kind: ChangeType,
    pub(crate) time: DateTime,
    pub(crate) source: Option<(String, Key)>,
}

impl Change {
    /// The changed document's collection, `[Namespace].[Collection]` as the catalog names it.
    #[must_use]
    pub fn collection(&self) -> &str {
        &self.collection
    }

    /// The changed document's primary key, whose type is the collection's primary key's.
    #[must_use]
    pub fn key(&self) -> &Key {
        &self.key
    }

    /// The kind of change.
    #[must_use]
    pub fn change_type(&self) -> ChangeType {
        self.kind
    }

    /// When the change committed, or the temporal boundary that caused it took effect, in UTC.
    #[must_use]
    pub fn time(&self) -> DateTime {
        self.time
    }

    /// For a dependency subscription, the referenced document whose change reached the one this names: its
    /// collection and its key.
    #[must_use]
    pub fn source(&self) -> Option<(&str, &Key)> {
        self.source.as_ref().map(|(collection, key)| (collection.as_str(), key))
    }
}

/// An event a plugin emitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginEvent {
    pub(crate) plugin: Uuid,
    pub(crate) channel: String,
    pub(crate) payload: Vec<u8>,
}

impl PluginEvent {
    /// The emitting plugin's identity, as `LIST PLUGINS` lists it.
    #[must_use]
    pub fn plugin(&self) -> Uuid {
        self.plugin
    }

    /// The channel, with case, as the subscription named it.
    #[must_use]
    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// The event's bytes, the plugin's to interpret.
    #[must_use]
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

impl From<mnemic_protocol::ChangeNotification> for Notification {
    fn from(n: mnemic_protocol::ChangeNotification) -> Self {
        Self::Change(Change {
            collection: n.collection,
            key: n.key,
            kind: n.change_type,
            // The core read the instant within the type's range, so it always converts.
            time: DateTime::from_utc_ticks(n.timestamp).unwrap_or_default(),
            source: n.source,
        })
    }
}

impl From<mnemic_protocol::PluginNotification> for Notification {
    fn from(n: mnemic_protocol::PluginNotification) -> Self {
        Self::Plugin(PluginEvent { plugin: n.plugin_id, channel: n.channel, payload: n.payload })
    }
}
