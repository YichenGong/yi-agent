//! Superpowers 看板的推进循环。

pub mod cli;
pub mod client;
pub mod drain;
pub mod inbox;
pub mod lease;
pub mod managed;
pub mod merge;
pub mod merge_attempt;
pub mod merge_journal;
pub mod merge_lock;
pub mod observation;
pub mod operations;
pub mod tick;

#[cfg(test)]
pub(crate) mod test_support;

pub mod dispatch;
pub mod driver_observation;
pub mod persist;
pub mod quota;
pub mod readiness;
pub mod service;
pub mod single_instance;
pub mod worktree;
