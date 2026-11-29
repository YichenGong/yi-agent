//! Socket-path scope and deadline accounting shared by the yi-agent runtime.
//!
//! This crate used to carry the whole managed-runtime control protocol (wire
//! DTOs, the guardian client, descriptor passing, the frontend lease state
//! machine). That corridor is gone: the runtime is embedded-only, this process
//! owns its own daemon and there is no guardian to talk to. What is left is the
//! two pieces that other crates still need and that must stay dependency-light
//! because the desktop shell links this crate directly:
//!
//! - [`scope`] — canonical runtime scope resolution and the socket names derived
//!   from it. Here rather than in the supervisors because the shell must resolve
//!   the same paths without linking them (they carry the store, and SQLite).
//! - [`deadline`] — one total budget per operation on an injectable monotonic
//!   clock.
//!
//! Check with `cargo tree -p yi-agent-lifecycle`: no Tokio, no SQLite, no model
//! stack. The guard exists because pulling `rusqlite` in through this crate would
//! give the desktop shell a second database stack it must never have.

pub mod deadline;
pub mod scope;
