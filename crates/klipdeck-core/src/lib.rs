//! Core domain models, protocol contracts, SQLite persistence, and pack I/O for KlipDeck.

pub mod db;
pub mod pack;
pub mod protocol;

use tracing as _;

/// Default HTTP/WebSocket port used by the local KlipDeck server and USB ADB bridge.
pub const DEFAULT_SERVER_PORT: u16 = 47821;
