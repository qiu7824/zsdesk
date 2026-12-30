//! Filename matching and compact catalog columns, independent of the UI.
#[cfg(windows)]
pub mod metadata;
pub mod probes;
pub mod query;

/// Includes generated scope paths and file-type restrictions around the input.
pub const MAX_EXPRESSION_CHARS: usize = 8192;
