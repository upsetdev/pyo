// Pyo sandboxes as test machines: not built yet.
//
// TODO: machine-mode sandboxes are planned in docs/sandbox-machine-mode.md
// (on another branch). Once a sandbox can run k3s and take traffic on
// ports 80 and 443, this source creates machines with `pyo sandbox create`
// on a sandbox server, runs scripts with `pyo sandbox exec`, copies with
// `pyo sandbox cp`, and lists and removes sandboxes named with the run
// prefix. Until then it says it isn't available, and the runner refuses
// --machines sandbox with that reason.

import type { MachineSource } from "../lib/types";

export function sandbox(): MachineSource {
  const no = async (): Promise<never> => {
    throw new Error("Pyo sandboxes as machines aren't built yet.");
  };
  return {
    kind: "sandbox",
    public: false,
    async unavailable() {
      return "Pyo sandboxes as machines aren't built yet (docs/sandbox-machine-mode.md)";
    },
    create: no,
    destroy: no,
    list: async () => [],
    remove: no,
  };
}
