//! Узкая безопасная обёртка Windows Named Pipes для heartbeat сессии.
#![cfg(windows)]

#[allow(unsafe_code)]
mod pipe;

#[allow(unsafe_code)]
mod clipboard;

pub use clipboard::Clipboard;
pub use pipe::{Monitor, clipboard_heartbeat, heartbeat};

#[allow(unsafe_code)]
mod display;
pub use display::apply_display;
