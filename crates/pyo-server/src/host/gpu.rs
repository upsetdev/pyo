//! An NVIDIA GPU: containers use it through the NVIDIA Container Toolkit,
//! which k3s looks for when it starts (and then has an "nvidia" runtime).
//! The driver is never installed here: that's the owner's to install and
//! reboot for. The toolkit comes from NVIDIA's repository on apt and
//! dnf/yum systems. A GPU that can't be used yet is labelled
//! `pyo/gpu=no-driver` or `no-toolkit`, so Pyo can say what's missing.

use crate::{host::tailscale::signing_key, sys::Ctx};

/// The fingerprint of NVIDIA's container toolkit signing key.
pub const NVIDIA_KEY: &str = "C95B321B61E88C1809C4F759DDCAE044F796ECB0";
const KEY_URL: &str = "https://nvidia.github.io/libnvidia-container/gpgkey";

/// The node labels for the GPU, and whether the toolkit was just
/// installed (a k3s that runs already restarts to see it).
#[derive(Debug, Default, PartialEq)]
pub struct Gpu {
    pub labels: Vec<String>,
    pub toolkit_new: bool,
}

/// Whether the machine has an NVIDIA display or 3D controller.
fn has_nvidia(ctx: &Ctx) -> bool {
    let Ok(devices) = std::fs::read_dir(ctx.path("/sys/bus/pci/devices")) else {
        return false;
    };
    devices.flatten().any(|d| {
        let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap_or_default();
        let class = read("class");
        read("vendor").trim() == "0x10de"
            && (class.starts_with("0x0300") || class.starts_with("0x0302"))
    })
}

/// "NVIDIA GeForce RTX 4090" as a label value: NVIDIA-GeForce-RTX-4090.
pub fn model_label(name: &str) -> String {
    let mapped: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .take(63)
        .collect();
    let mut out = String::new();
    for c in mapped.chars() {
        if !(c == '-' && out.ends_with('-')) {
            out.push(c);
        }
    }
    out.trim_matches(|c| matches!(c, '-' | '.' | '_')).to_owned()
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

fn toolkit(ctx: &Ctx) -> bool {
    ctx.has("nvidia-container-runtime")
}

pub fn setup(ctx: &Ctx) -> Gpu {
    if !has_nvidia(ctx) {
        return Gpu::default();
    }
    if !ctx.run(&["nvidia-smi", "-L"]).ok {
        for l in [
            "This machine has an NVIDIA GPU, but no working driver (nvidia-smi fails), so Pyo won't use it.",
            "  Install the driver, reboot, and run this again. On Ubuntu: sudo ubuntu-drivers install",
            "  Elsewhere: https://docs.nvidia.com/datacenter/tesla/driver-installation-guide/",
            "  Carrying on without the GPU.",
        ] {
            ctx.ui.err_line(l);
        }
        return Gpu { labels: vec!["pyo/gpu=no-driver".into()], toolkit_new: false };
    }
    let mut toolkit_new = false;
    if !toolkit(ctx) {
        ctx.ui.line("Setting up the GPU for containers…");
        if ctx.has("apt-get") {
            let keyring = "/usr/share/keyrings/nvidia-container-toolkit-keyring.gpg";
            if signing_key(ctx, KEY_URL, NVIDIA_KEY, keyring, false).is_ok() {
                let list = format!(
                    "deb [signed-by={keyring}] https://nvidia.github.io/libnvidia-container/stable/deb/$(ARCH) /\n"
                );
                if ctx
                    .write("/etc/apt/sources.list.d/nvidia-container-toolkit.list", list.as_bytes(), 0o644)
                    .is_ok()
                    && ctx.run(&["apt-get", "update", "-qq"]).ok
                {
                    ctx.run(&["apt-get", "install", "-y", "-qq", "nvidia-container-toolkit"]);
                }
            }
        } else if let Some(pm) = ["dnf", "yum"].into_iter().find(|pm| ctx.has(pm)) {
            let key = "/etc/pki/rpm-gpg/RPM-GPG-KEY-nvidia-container-toolkit";
            if signing_key(ctx, KEY_URL, NVIDIA_KEY, key, true).is_ok() {
                let repo = "[nvidia-container-toolkit]\nname=nvidia-container-toolkit\nbaseurl=https://nvidia.github.io/libnvidia-container/stable/rpm/$basearch\nrepo_gpgcheck=1\ngpgcheck=0\nenabled=1\ngpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-nvidia-container-toolkit\n";
                if ctx
                    .write("/etc/yum.repos.d/nvidia-container-toolkit.repo", repo.as_bytes(), 0o644)
                    .is_ok()
                {
                    ctx.run(&[pm, "install", "-y", "-q", "nvidia-container-toolkit"]);
                }
            }
        } else {
            for l in [
                "Pyo can't install the NVIDIA Container Toolkit on this system. Install it",
                "  (https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html)",
                "  and run this again. Carrying on without the GPU.",
            ] {
                ctx.ui.err_line(l);
            }
            return Gpu { labels: vec!["pyo/gpu=no-toolkit".into()], toolkit_new: false };
        }
        if !toolkit(ctx) {
            ctx.ui.err_line(
                "The NVIDIA Container Toolkit didn't install. Carrying on without the GPU.",
            );
            return Gpu { labels: vec!["pyo/gpu=no-toolkit".into()], toolkit_new: false };
        }
        toolkit_new = true;
    }
    let name = ctx.run(&["nvidia-smi", "--query-gpu=name", "--format=csv,noheader"]).text();
    let model = model_label(first_line(&name));
    let mem: String = first_line(
        &ctx.run(&["nvidia-smi", "--query-gpu=memory.total", "--format=csv,noheader,nounits"])
            .text(),
    )
    .chars()
    .filter(char::is_ascii_digit)
    .collect();
    let mut labels = vec!["pyo/gpu=nvidia".to_owned()];
    if !model.is_empty() {
        labels.push(format!("pyo/gpu-model={model}"));
    }
    if !mem.is_empty() {
        labels.push(format!("pyo/gpu-memory-mib={mem}"));
    }
    ctx.ui.line("The GPU is ready for containers.");
    Gpu { labels, toolkit_new }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{Kit, out};

    fn card(k: &Kit, class: &str) {
        k.write("/sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n");
        k.write("/sys/bus/pci/devices/0000:01:00.0/class", class);
    }

    #[test]
    fn model_names_as_labels() {
        assert_eq!(model_label("NVIDIA GeForce RTX 4090"), "NVIDIA-GeForce-RTX-4090");
        assert_eq!(model_label("NVIDIA A100-SXM4-80GB"), "NVIDIA-A100-SXM4-80GB");
        assert_eq!(model_label("  (weird) name!! "), "weird-name");
        assert_eq!(model_label(&"x".repeat(80)).len(), 63);
    }

    #[test]
    fn no_gpu_no_labels() {
        let k = Kit::new();
        assert_eq!(setup(&k.ctx()), Gpu::default());
        card(&k, "0x020000\n");
        assert_eq!(setup(&k.ctx()), Gpu::default(), "an NVIDIA network card isn't a GPU");
    }

    #[test]
    fn a_gpu_without_its_driver_or_toolkit() {
        let k = Kit::new();
        card(&k, "0x030000\n");
        k.tools.says("nvidia-smi -L", false, "");
        assert_eq!(setup(&k.ctx()).labels, ["pyo/gpu=no-driver"]);
        assert!(k.said().contains("no working driver"));
        k.tools.says("nvidia-smi -L", true, "GPU 0: x\n");
        assert_eq!(setup(&k.ctx()).labels, ["pyo/gpu=no-toolkit"], "no apt, dnf or yum");
    }

    #[test]
    fn a_ready_gpu() {
        let k = Kit::new();
        card(&k, "0x030200\n");
        k.tools.give(&["nvidia-container-runtime"]);
        k.tools.says("nvidia-smi --query-gpu=name", true, "NVIDIA L4\n");
        k.tools.on("nvidia-smi --query-gpu=memory.total", |_| out(true, "23034\n"));
        let g = setup(&k.ctx());
        assert_eq!(g.labels, ["pyo/gpu=nvidia", "pyo/gpu-model=NVIDIA-L4", "pyo/gpu-memory-mib=23034"]);
        assert!(!g.toolkit_new);
    }
}
