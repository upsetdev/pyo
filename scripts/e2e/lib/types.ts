// The shapes a test, a machine and the runner share (docs/e2e.md).

/** One command's outcome, on this host or on a machine. */
export type ExecResult = { code: number; stdout: string; stderr: string };

export type ExecOptions = {
  /** Sent to the command's stdin. Keep secrets here, never in argv. */
  stdin?: string;
  /** Default 10 minutes. The command is killed after it. */
  timeoutMs?: number;
  /** Throw when the exit code isn't 0 (the default). */
  check?: boolean;
};

/** A throwaway machine a test can run commands on. */
export interface Machine {
  /** Unique, with the run's prefix (names.ts). */
  name: string;
  /** Where this host reaches it: its private address on multipass, its public one elsewhere. */
  address: string;
  /** Whether the internet reaches `address` (Let's Encrypt, nip.io from anywhere). */
  public: boolean;
  /** Runs a bash script as root on it. The script goes on stdin, so its text stays out of process lists. */
  exec(script: string, opts?: ExecOptions): Promise<ExecResult>;
  /** Copies a file of this host to the machine (root owns it, mode 600). */
  copy(localPath: string, remotePath: string): Promise<void>;
}

/** CPU and memory of a machine. */
export type Size = "small" | "medium" | "large";

/** Where machines come from: multipass VMs, Hetzner servers, Pyo sandboxes. */
export interface MachineSource {
  kind: string;
  /** Whether its machines have public addresses. */
  public: boolean;
  /** Why it can't run here (a missing command or token), or null. */
  unavailable(): Promise<string | null>;
  create(names: string[], size: Size): Promise<Machine[]>;
  destroy(machine: Machine): Promise<void>;
  /** Names of every machine it has now, ours or not. sweep filters them. */
  list(): Promise<string[]>;
  /** Removes one machine (and what belongs to it) by name. Only called for names with the run prefix. */
  remove(name: string): Promise<void>;
  /** Removes what the run made besides machines (a Hetzner SSH key), at its end. */
  close?(): Promise<void>;
}

/** What a test needs before it can run. Missing ones skip it with a reason. */
export type Needs = {
  /** Fresh machines for this test alone. */
  machines?: number;
  size?: Size;
  /** The run's shared Pyo (installed once, reused by every test that asks). */
  pyo?: boolean;
  /** Environment variables that must be set. */
  env?: string[];
  /** Commands that must be on this host's PATH. */
  commands?: string[];
  /** Machines with public addresses (Let's Encrypt has to reach them). */
  publicMachines?: boolean;
  /** Only with this machine source (e.g. a wrapper that makes its own multipass VMs). */
  source?: string;
  /** Features the Pyo under test must have (features.ts). */
  features?: string[];
};

export type StepOptions = {
  /** Skip the step, with a reason, when the Pyo under test doesn't have it. */
  feature?: string;
  /** Skip the step with this reason (when it's set). */
  skipIf?: string | null;
};

export type StepResult = {
  name: string;
  status: "passed" | "failed" | "skipped";
  ms: number;
  note?: string;
};

/** The Pyo a test talks to (install.ts). */
export interface Pyo {
  /** Where this host reaches its API. */
  url: string;
  /** Its version, from /api/v1/meta. */
  version: string;
  /** The server it runs on. */
  machine: Machine;
  /** The first team and its default cluster. */
  teamId: string;
  clusterId: string;
  /** Whether TLS on its nip.io domains is a real certificate (public machines) or not to be checked. */
  insecureTls: boolean;
  api: import("./api").Api;
  /** The pyo CLI of its version, with --url and --token set. */
  cli(): Promise<import("./cli").Cli>;
  /** A dashboard-only op, run on the server with the admin's session kept there. */
  dashboardOp(body: Record<string, unknown>): Promise<any>;
  /** A nip.io hostname on the server's address: `<label>.<a-b-c-d>.nip.io`. */
  nipHost(label: string): string;
  /** The API key, for a wrapped script's env. Never log it. */
  apiKey(): string;
}

export interface Ctx {
  /** This test's id, like "deploy/image". */
  id: string;
  run: RunInfo;
  /** This test's own machines (Needs.machines). */
  machines: Machine[];
  source: MachineSource;
  /** The shared Pyo (Needs.pyo). Throws when the test didn't ask for it. */
  pyo: Pyo;
  /** A unique name with the run's prefix: name("web") is "pyoe2e-<run>-web". */
  name(part: string): string;
  /** Registers an undo. They run last first, after the test, even when it fails. */
  cleanup(label: string, fn: () => unknown | Promise<unknown>): void;
  /** A named check. Its result goes in the report. */
  step<T>(name: string, fn: () => Promise<T> | T, opts?: StepOptions): Promise<T | undefined>;
  /** Stops the test as skipped, with a reason. */
  skip(reason: string): never;
  log(line: string): void;
  /** Whether the Pyo under test has a feature (features.ts). */
  has(feature: string): boolean;
  /** An environment variable. With secret, its value is hidden in every log. */
  env(name: string, opts?: { secret?: boolean }): string | undefined;
}

export type RunInfo = {
  /** 6 characters, in every name the run makes. */
  id: string;
  /** The Pyo version under test. */
  version: string;
  /** The repo's root, for wrapped scripts. */
  repo: string;
  keep: boolean;
  /** Features turned on by hand (--with). */
  with: string[];
  /** A folder of this run's own temporary files. */
  tmp: string;
};

/** A test file's default export. */
export type Test = {
  name: string;
  needs?: Needs;
  tags?: string[];
  /** Default 30 minutes. */
  timeoutMs?: number;
  run(ctx: Ctx): Promise<void>;
};

export type TestResult = {
  id: string;
  name: string;
  status: "passed" | "failed" | "skipped";
  ms: number;
  /** The failure, or why it was skipped. */
  note?: string;
  steps: StepResult[];
};
