//! The `symbolon` binary end to end: one module per command.

#![expect(clippy::unwrap_used, reason = "test helpers fail loudly by design")]

mod common;
mod devices;
mod diff;
mod dupes;
mod generate;
mod job;
mod location;
mod phones;
mod plan;
mod scan;
mod transfer;
mod workflow;
