// Named lists of tests, folders or other suites, run in this order.
// Tests on the shared Pyo come first, so its machine goes as soon as the
// last of them is done.

export const SUITES: Record<string, string[]> = {
  smoke: ["install/single", "deploy/image", "network/tls", "database/postgres"],
  full: ["smoke"],
};
