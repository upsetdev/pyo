//! `pyo-server`: sets a machine up as one of Pyo's servers, in place of
//! the setup scripts (docs/pyo-server.md). Stage 1 has the sandbox server:
//! `sandbox`, `update`, `status`, `uninstall` and `token show`.
//!
//! It runs as root on machines Pyo doesn't own, so it follows the
//! verifier's rules (crates/pyo-verify): no async runtime, no HTTP or
//! Kubernetes client of its own (it runs curl and the machine's tools),
//! and everything outside the process behind the traits in sys.rs, so
//! tests need no root, network or systemd.

pub mod cli;
pub mod cmd;
pub mod host;
pub mod release;
pub mod state;
pub mod steps;
pub mod sys;
pub mod ui;

#[cfg(test)]
pub mod testkit;
