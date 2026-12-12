//! Core domain models, protocol contracts, SQLite persistence, and pack I/O for KlipDeck.

use serde as _;
use serde_json as _;
use thiserror as _;
use tracing as _;

/// Default HTTP/WebSocket port used by the local KlipDeck server and USB ADB bridge.
pub const DEFAULT_SERVER_PORT: u16 = 47821;
