//! The machine's ufw rules, the ones Pyo adds, found by their comment.
//! Only ufw is managed. Another firewall is the admin's.

use crate::sys::{Ctx, Problem};

/// Whether ufw is there and on.
pub fn active(ctx: &Ctx) -> bool {
    ctx.has("ufw") && status(ctx).contains("Status: active")
}

pub fn status(ctx: &Ctx) -> String {
    ctx.run(&["ufw", "status"]).text()
}

/// `ufw allow <rule> comment <comment>`.
pub fn allow(ctx: &Ctx, rule: &[&str], comment: &str) -> Result<(), Problem> {
    let mut argv = vec!["ufw", "allow"];
    argv.extend_from_slice(rule);
    argv.extend(["comment", comment]);
    if ctx.run(&argv).ok {
        return Ok(());
    }
    Err(Problem::new(format!(
        "ufw didn't take the rule for {}. Check ufw on this server, then run the same command again.",
        rule.join(" ")
    )))
}

/// `ufw delete allow <rule>`, when it's there.
pub fn delete(ctx: &Ctx, rule: &[&str]) {
    let mut argv = vec!["ufw", "delete", "allow"];
    argv.extend_from_slice(rule);
    let _ = ctx.run(&argv);
}
