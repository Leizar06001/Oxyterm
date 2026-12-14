//! Oxyterm : client SSH/SFTP graphique.

#[cfg(unix)]
pub mod agent_fwd;
pub mod compare;
pub mod config;
pub mod edit;
pub mod fsentry;
pub mod keys;
pub mod knownhosts;
pub mod monitor;
pub mod portable;
pub mod prompt;
pub mod remote;
pub mod rpath;
pub mod secrets;
pub mod serial;
pub mod session;
pub mod shell;
pub mod ssh;
pub mod sys;
pub mod textlog;
pub mod transfer;
pub mod tunnel;
pub mod update;
pub mod ui;
