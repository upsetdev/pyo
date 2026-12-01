//! `/var/lib/pyo-server/state.json`: what this machine is, its release,
//! Pyo's address, and the last run with the step it ended on. No secret is
//! in it: a join code is kept as its mark only (the first 8 hex digits of
//! its SHA-256), to tell the same command run again from a new one.

use serde_json::{Value, json};

use crate::sys::Ctx;

pub const DIR: &str = "/var/lib/pyo-server";
pub const PATH: &str = "/var/lib/pyo-server/state.json";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct State(pub Value);

impl State {
    pub fn load(ctx: &Ctx) -> State {
        State(
            ctx.read(PATH)
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({})),
        )
    }

    /// Written whole. A state that can't be written stops nothing.
    pub fn save(&self, ctx: &Ctx) {
        let mut text = serde_json::to_string_pretty(&self.0).unwrap_or_default();
        text.push('\n');
        let _ = ctx.write(PATH, text.as_bytes(), 0o644);
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        self.0[key].as_str().filter(|s| !s.is_empty())
    }

    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        if !self.0.is_object() {
            self.0 = json!({});
        }
        self.0[key] = value.into();
    }

    /// The last run: its command, when it started, the step it ended on
    /// and whether it went well.
    pub fn last_run(&mut self, command: &str, at: i64, step: &str, ok: bool) {
        self.set(
            "lastRun",
            json!({"command": command, "at": at, "step": step, "ok": ok}),
        );
    }

    /// The step a run that failed ended on.
    pub fn failed_at(&self) -> Option<&str> {
        let last = &self.0["lastRun"];
        if last["ok"] == false {
            last["step"].as_str().filter(|s| !s.is_empty())
        } else {
            None
        }
    }
}
