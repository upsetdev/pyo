//! How a step runs: a tool with its line in the checklist and its output
//! kept aside, and a wait with its line once it takes a moment.

use std::time::Duration;

use crate::sys::{Ctx, Out};

/// At most this many lines of a tool's own words show with a failure.
const TAIL: usize = 20;

/// A tool's last lines, on standard error: shown when its step failed.
pub fn show_tail(ctx: &Ctx, out: &Out) {
    let all = out.all();
    let lines: Vec<&str> = all.lines().filter(|l| !l.trim().is_empty()).collect();
    for line in &lines[lines.len().saturating_sub(TAIL)..] {
        ctx.ui.err_line(line);
    }
}

/// The last line a tool said, without its "Error: ".
pub fn last_line(out: &Out) -> Option<String> {
    let all = out.all();
    all.lines()
        .rfind(|l| !l.trim().is_empty())
        .map(|l| l.trim().strip_prefix("Error: ").unwrap_or(l.trim()).to_owned())
}

/// A tool as a step: its line while it runs, its output only when it
/// fails.
pub fn quietly(ctx: &Ctx, msg: &str, argv: &[&str]) -> Out {
    ctx.ui.start(msg);
    let out = ctx.run(argv);
    if out.ok {
        ctx.ui.ok();
    } else {
        ctx.ui.fail();
        show_tail(ctx, &out);
    }
    out
}

/// `check` every 2 seconds until it holds, or false once `limit` seconds
/// have passed: the step goes on by itself ("●"), or with `fail` it
/// failed ("✗"). Nothing to show when it holds at once.
pub fn wait_until(
    ctx: &Ctx,
    msg: &str,
    limit: i64,
    fail: bool,
    check: &mut dyn FnMut() -> bool,
) -> bool {
    if check() {
        return true;
    }
    ctx.ui.start(msg);
    let t0 = ctx.clock.now();
    loop {
        if ctx.clock.now() - t0 >= limit {
            if fail {
                ctx.ui.fail();
            } else {
                ctx.ui.wait(None);
            }
            return false;
        }
        ctx.clock.sleep(Duration::from_secs(2));
        if check() {
            ctx.ui.ok();
            return true;
        }
    }
}
