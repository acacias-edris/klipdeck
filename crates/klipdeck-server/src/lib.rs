//! Embedded local Axum HTTP/WebSocket server, QR session auth, and mDNS discovery for KlipDeck.

use axum as _;
use klipdeck_core as _;
use mdns_sd as _;
use serde as _;
use serde_json as _;
use tokio as _;
use tracing as _;

/// mDNS service type advertised on the local network.
pub const MDNS_SERVICE_TYPE: &str = "_klipdeck._tcp.local.";
