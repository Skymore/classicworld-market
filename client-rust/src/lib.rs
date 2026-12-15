//! Standalone transport and protocol code. Python is an optional adapter.
#[cfg(feature = "python")]
#[allow(clippy::useless_conversion)]
mod bindings;
pub mod facts;
pub mod ip;
#[cfg(windows)]
pub mod native;
pub mod protocol;
pub mod stream;

#[cfg(windows)]
pub mod monitor;
