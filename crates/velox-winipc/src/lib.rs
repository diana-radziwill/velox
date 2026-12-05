//! Узкая безопасная обёртка Windows Named Pipes для heartbeat сессии.
#![cfg(windows)]

#[allow(unsafe_code)]
mod pipe;

pub use pipe::{Monitor, heartbeat};
