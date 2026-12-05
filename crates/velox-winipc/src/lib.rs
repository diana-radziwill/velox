//! Узкая безопасная обёртка Windows Named Pipes для heartbeat сессии.
#![cfg(any(windows, test))]

#[cfg(windows)]
#[allow(unsafe_code)]
mod pipe;

#[cfg(windows)]
#[allow(unsafe_code)]
mod clipboard;

#[cfg(windows)]
pub use clipboard::Clipboard;
#[cfg(windows)]
pub use pipe::{Monitor, clipboard_heartbeat, heartbeat};

#[cfg(windows)]
#[allow(unsafe_code)]
mod display;
#[cfg(windows)]
pub use display::apply_display;

mod virtio_payload;

#[cfg(windows)]
#[allow(unsafe_code)]
mod virtio_display;

#[cfg(windows)]
#[allow(unsafe_code)]
mod layout;
