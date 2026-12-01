//! AppArmor on Ubuntu with kernel 6.17 and later and
//! `kernel.apparmor_restrict_unprivileged_unconfined=1`: containerd's
//! default profile, stacked, stops processes in a container signalling
//! each other (Postgres, Go programs and CoreDNS hang). A corrected copy
//! goes in before k3s starts, unless someone else's profile is there.
//! <https://github.com/containerd/containerd/issues/14485>

use crate::sys::{Ctx, Problem};

pub const PROFILE: &str = include_str!("../../../pyo-api/assets/cri-containerd.apparmor.d");
pub const FILE: &str = "/etc/apparmor.d/cri-containerd.apparmor.d";

/// `6.17.0-8-generic` and the like: 6.17 or later.
pub fn kernel_needs_it(release: &str) -> bool {
    let mut parts = release.split(['.', '-']);
    let num = |p: Option<&str>| {
        p.map(|s| s.chars().take_while(char::is_ascii_digit).collect::<String>())
            .and_then(|s| s.parse::<u32>().ok())
    };
    match (num(parts.next()), num(parts.next())) {
        (Some(major), Some(minor)) => major > 6 || (major == 6 && minor >= 17),
        _ => false,
    }
}

pub fn workaround(ctx: &Ctx) -> Result<(), Problem> {
    if !ctx.has("apparmor_parser") {
        return Ok(());
    }
    let restricted = ctx
        .read("/proc/sys/kernel/apparmor_restrict_unprivileged_unconfined")
        .is_some_and(|v| v.trim() == "1");
    if !restricted || !kernel_needs_it(&ctx.run(&["uname", "-r"]).text()) {
        return Ok(());
    }
    if let Some(theirs) = ctx.read(FILE)
        && !theirs.starts_with("# Managed by Pyo")
    {
        return Ok(());
    }
    ctx.write(FILE, PROFILE.as_bytes(), 0o644)?;
    let path = ctx.at(FILE);
    if !ctx.run(&["apparmor_parser", "-r", path.as_str()]).ok {
        return Err(Problem::new(
            "AppArmor didn't take the container profile. Run the same command again.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Kit;

    #[test]
    fn which_kernels() {
        for r in ["6.17.0-8-generic", "7.0.1", "6.18"] {
            assert!(kernel_needs_it(r), "{r}");
        }
        for r in ["6.8.0-49-generic", "6.16.9", "5.15.0", "", "x"] {
            assert!(!kernel_needs_it(r), "{r}");
        }
    }

    #[test]
    fn the_profile_goes_in_only_where_it_s_needed_and_not_over_another() {
        let k = Kit::new();
        let ctx = k.ctx();
        k.tools.give(&["apparmor_parser"]);
        k.tools.says("uname -r", true, "6.17.0-8-generic\n");
        workaround(&ctx).unwrap();
        assert!(!k.at(FILE).exists(), "without the restriction: nothing");
        k.write("/proc/sys/kernel/apparmor_restrict_unprivileged_unconfined", "1\n");
        workaround(&ctx).unwrap();
        assert_eq!(k.read(FILE), PROFILE);
        assert!(k.tools.ran(&format!("apparmor_parser -r {}", ctx.at(FILE))));
        k.write(FILE, "# someone's own\n");
        k.tools.clear();
        workaround(&ctx).unwrap();
        assert_eq!(k.read(FILE), "# someone's own\n");
        assert!(!k.tools.ran("apparmor_parser"));
        // An older kernel needs nothing.
        std::fs::remove_file(k.at(FILE)).unwrap();
        k.tools.says("uname -r", true, "6.8.0-49-generic\n");
        workaround(&ctx).unwrap();
        assert!(!k.at(FILE).exists());
    }
}
