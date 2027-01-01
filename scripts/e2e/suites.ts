// Named lists of tests, folders or other suites, run in this order.
// Tests on the shared Pyo come first, so its machine goes as soon as the
// last of them is done. install/join adds a server to its cluster, so it
// comes after the others that use it.

export const SUITES: Record<string, string[]> = {
  smoke: ["install/single", "deploy/image", "network/tls", "database/postgres"],
  full: [
    "smoke",
    "gateway/routes",
    "network/outbound",
    "install/join",
    "gateway/cdn-gate",
    "gateway/tunnel-gate",
    "gateway/geoip-spoof",
    "install/registry-fallback",
    "upgrade/previous",
    "upgrade/traffic",
  ],
};
