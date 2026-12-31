# End-to-end tests (pyo-e2e)

`scripts/e2e` installs a Pyo release on throwaway machines and checks what
people use: the install, deploys, the gateway, TLS, databases, joining a
server and updates. One command runs a suite and prints a table of
results. It exits with 1 when a test failed.

```bash
bun scripts/e2e/run.ts smoke install/join --version 0.52.0
```

The table at the end looks like this (an example, not a real run):

```
✅ install/single      6m12s
✅ deploy/image        2m40s
❌ network/tls         1m05s  No TLS 1.2 handshake: ssl/tls alert handshake failure
✅ database/postgres   4m31s
⏭️ install/join           0s  set PYO_E2E_TAILSCALE_TOKEN

3 passed, 1 failed, 1 skipped
```

## Run it

```bash
bun scripts/e2e/run.ts <suite|folder|test...> --version X.Y.Z [options]
bun scripts/e2e/run.ts list
bun scripts/e2e/run.ts sweep [--machines multipass|hetzner] [--run ID] [--dry-run]
```

What to run:

| Argument | Runs |
|---|---|
| `smoke` | install/single, deploy/image, network/tls, database/postgres |
| `full` | every test, in the order of `scripts/e2e/suites.ts` |
| `deploy` | every test in `scripts/e2e/tests/deploy/` |
| `network/tls` or `scripts/e2e/tests/network/tls.ts` | one test |

Several can be given. Each test runs once, in the order given.

Options:

| Option | What it does |
|---|---|
| `--version X.Y.Z` | The Pyo release to install and test. Needed. |
| `--machines multipass` | KVM VMs on this host (the default). |
| `--machines hetzner` | Hetzner Cloud servers with public addresses. |
| `--keep` | Keep the machines and the run's temporary folder after the run. Remove them later with `sweep`. |
| `--report DIR` | Write `report.json`, `report.md` and one log per test in DIR. |
| `--with FEATURE` | Treat a feature as present (see [Features](#features)). |

`list` prints the suites and each test with what it needs.

`--version` takes a published release like `0.52.0`, or a release
candidate like `0.53.0-rc.1`. A candidate's `install.sh` comes from its
GitHub pre-release, since pyo.dev never has candidates, and runs with
`--allow-rc`. That flag is in `install.sh` from the release after 0.53.0,
so older candidates can't be installed this way. A candidate counts as
its release for [features](#features).

## What the tests check

| Test | Checks |
|---|---|
| install/single | install.sh of `--version` on a fresh machine, the first sign-in, an API key. The API reports the version, the dashboard answers, the cluster is connected, its server is ready, `pyo whoami` works with the key. |
| install/join | Sets up Tailscale for the team with a throwaway tailnet's token, gets a join command (`joinServer`), runs it on a second machine, waits until the server is ready. Removes the server and the team's Tailscale at the end. |
| deploy/image | Deploys `traefik/whoami` with a nip.io domain. HTTPS answers, plain HTTP redirects to HTTPS, and a redeploy loses no request (5 requests a second, a new connection each, no retries). |
| network/tls | TLS 1.3, TLS 1.2 and HTTP/2 on a service's domain. A client that offers only `X25519MLKEM768` connects (feature `gateway-hardening`). |
| network/outbound | Two more servers join the cluster as plain k3s agents, and an outside machine records whose address a service's requests come from: its own server, the chosen one, the backup while that one is down, nobody while both are, and its own again when it's off. Public machines only (feature `outbound-server`). |
| database/postgres | Creates a Postgres database, connects a service to it, runs `psql "$DATABASE_URL"` in the service with `pyo exec`, restarts it when the Pyo has `restartDatabase`, deletes it. |
| upgrade/previous | Installs the release before `--version` on its own machine, deploys a service, sends it requests, updates with install.sh of `--version`. No request may fail. `PYO_E2E_FROM` picks another starting release. |
| install/registry-fallback | Runs `scripts/registry-fallback-e2e.sh` as root on a fresh machine. |
| gateway/routes | Runs `scripts/gateway-routes-e2e.sh` against the shared Pyo. Public machines only. |
| gateway/cdn-gate, gateway/tunnel-gate, gateway/geoip-spoof | Run the scripts of those names on this host, with docker. They check this checkout's Envoy config, not `--version`. |
| upgrade/traffic | Runs `scripts/update-traffic-e2e.sh fast --from <version>`. It makes its own multipass VMs, named with the run's prefix. |

The last five run existing scripts of `scripts/` and turn their exit code
into a result. `scripts/tailscale-real-e2e.sh` isn't wrapped: it waits for
someone to check the dashboard and the Tailscale console.

## The shared Pyo

Tests with `needs: { pyo: true }` share one Pyo. The runner makes a medium
machine (`pyoe2e-<run>-pyo`) and installs `--version` on it the first time
a test asks. Every later test gets the same one. Once the last test that
needs it is done, its machine is removed, before tests with machines of
their own start. If it doesn't install, each test that needs it fails with
the reason.

A test on the shared Pyo removes what it made: its projects, databases and
servers. install/join adds Tailscale and a server to its cluster, so it
runs after the others that use it.

## Machines

### multipass

The default. Run it on the test server, which has multipass and KVM. Each
VM gets 2 to 4 CPUs and 2 to 8 GB of memory (`size` in a test's needs).
The runner checks the host's available memory before each VM.

Multipass VMs are on a private network of the host. So:

- Run the tests on the same host as the VMs. Nothing else reaches them.
- Let's Encrypt can't reach them. Domains get no real certificate, and the
  tests don't check certificates there. Tests that need real certificates
  (`publicMachines`) are skipped.
- Pyo is reached at `http://<VM address>:8000`.

`PYO_E2E_VM_IMAGE` picks another Ubuntu image (default `24.04`).

### Hetzner

`--machines hetzner` makes Hetzner Cloud servers with public addresses.
Pyo is reached at its HTTPS address (`https://pyo.<address>.nip.io`), and
certificates are checked.

| Variable | What it is |
|---|---|
| `PYO_E2E_HETZNER_TOKEN` | An API token of a Hetzner project used only for tests. Needed. |
| `PYO_E2E_HETZNER_LOCATION` | Default `nbg1`. |
| `PYO_E2E_HETZNER_TYPE_SMALL`, `_MEDIUM`, `_LARGE` | Server types. Defaults `cx23`, `cx33`, `cx43`. Check them in the console first. |

Each run makes its own SSH key, uploads it, and deletes it at the end.
Servers and keys get the label `pyo-e2e=true` and a name with the run
prefix.

### Pyo sandboxes

`--machines sandbox` isn't available yet: every test that needs a
machine is skipped with that reason.

## Environment

| Variable | Used by |
|---|---|
| `PYO_E2E_TAILSCALE_TOKEN` | install/join. An API access token of a throwaway tailnet (Tailscale console, Keys). Never a tailnet people use. Pyo deletes the token after the setup, so each run needs a new one. Without it, install/join is skipped. |
| `PYO_BIN` | The pyo CLI to use. Without it, the runner downloads `pyo-linux-<arch>` of `--version` from the GitHub release and checks it against the release's `.sha256`. |
| `PYO_E2E_FROM` | upgrade/previous: the release to update from. Default: the newest stable release before `--version`. |
| `PYO_E2E_REF` | install/registry-fallback: an image of Pyo's by digest, for the script's step 4. |
| `PYO_E2E_CF_TOKEN` | upgrade/traffic: the tunnel leg of `update-traffic-e2e.sh` (a Cloudflare token for one throwaway zone). |
| `ECHO_IMAGE`, `PSQL_IMAGE` | Other images for the echo service and the psql client. |
| `PYO_E2E_TELEGRAM_TOKEN`, `PYO_E2E_TELEGRAM_CHAT` | When both are set, one message with the result goes to that chat at the end. |

The host needs `bun`, `curl`, `jq` and `openssl`. The post-quantum check
needs OpenSSL 3.5 or newer and is skipped with older ones. The docker
wrappers need `docker`.

## Add a test

A test is one file in `scripts/e2e/tests/<folder>/<name>.ts`. Its id is
`<folder>/<name>`. It exports a name, what it needs, tags and `run(ctx)`:

```ts
import { ECHO_IMAGE, deployCompose, waitLive } from "../../lib/deploy";
import { equal, includes } from "../../lib/expect";
import { get } from "../../lib/http";
import type { Test } from "../../lib/types";

export default {
  name: "The service gets the path and query as sent",
  needs: { pyo: true },
  tags: ["gateway"],
  async run(ctx) {
    const pyo = ctx.pyo;
    const name = ctx.name("path");
    const host = pyo.nipHost(name);
    const project = await ctx.step("deploy", () =>
      deployCompose(ctx, name, `services:\n  web:\n    image: ${ECHO_IMAGE}\n    ports: ["80"]\n`, { web: host }),
    );
    await ctx.step("it answers", () => waitLive(ctx, project!, host));
    await ctx.step("the path reaches the service", async () => {
      const a = await get(`https://${host}/a/b?c=1`, { insecure: pyo.insecureTls });
      equal(a.status, 200, "status");
      includes(a.body, "GET /a/b?c=1 ", "what the echo service got");
    });
  },
} satisfies Test;
```

Then add it to a suite in `scripts/e2e/suites.ts`. A unit test fails when
`full` misses a test.

What `ctx` gives:

| | |
|---|---|
| `ctx.pyo` | The shared Pyo: `url`, `version`, `api` (`state()`, `op()`, `hasOp()`), `cli()`, `dashboardOp()`, `nipHost()`, `machine`, `teamId`, `clusterId`. |
| `ctx.machines` | The test's own machines (`needs.machines`). Each has `exec(script)`, `copy(local, remote)` and `address`. |
| `ctx.step(name, fn, opts)` | A named check in the report. `{ feature }` or `{ skipIf: reason }` skips it with a reason. |
| `ctx.cleanup(label, fn)` | An undo. They run last first when the test ends, also when it failed. A failed cleanup fails the test. |
| `ctx.name(part)` | `pyoe2e-<run>-<part>`. Use it for everything the test makes. |
| `ctx.skip(reason)` | Ends the test as skipped. |
| `ctx.env(name, { secret })` | An environment variable. With `secret`, it's hidden in every log and report. |
| `ctx.log(line)` | A line in the test's log. |

Helpers in `scripts/e2e/lib/`:

- `wait.ts`: `waitFor(what, check, { timeoutMs })`. On timeout it says
  what it waited for, how long, and the last check's result. Throw
  `Fatal` in a check to stop at once.
- `expect.ts`: `check`, `equal`, `atMost`, `includes`.
- `http.ts`: `get`, `answers`, `sampler` (requests at a steady rate that
  count failures), `handshake` (openssl s_client), `httpVersion`.
- `deploy.ts`: `deployCompose`, `waitLive`, `redeploy`.
- `install.ts`: `runInstallSh`, `signIn`, `connectPyo`, for a test that
  installs its own Pyo (see upgrade/previous).
- `wrap.ts`: `runScript`, to run one of the repo's scripts as a test.

`needs` decides when a test is skipped instead of run, with the reason in
the table: `env` (variables that must be set), `commands` (on this host),
`publicMachines`, `source` (one machine source only) and `features`.

Write a `TODO(unverified)` comment where a test relies on something not
checked against a running Pyo yet.

## Features

`scripts/e2e/lib/features.ts` lists features some checks need, with the
first release that has each. On an older Pyo those checks are skipped with
the reason. A feature on a branch that no release has yet has `since:
null`. `--with <feature>` turns it on for a build of that branch. When a
release ships it, set `since` to that version.

| Feature | Checks |
|---|---|
| `gateway-hardening` | network/tls: a client offering only `X25519MLKEM768` connects. From `feat/gateway-hardening`. |
| `outbound-server` | network/outbound, as a whole. From `feat/outbound-server`. |

Ops are checked on the Pyo itself instead: `ctx.pyo.api.hasOp("restartDatabase")`.

## Safety

- Every machine, project, database and key a run makes is named
  `pyoe2e-<run>-<part>`. Hetzner servers and keys also get the label
  `pyo-e2e=true`.
- Each test removes what it made when it ends, also when it fails. With
  `--keep`, machines stay.
- `sweep` removes leftovers of crashed runs: machines whose name has the
  prefix, and on Hetzner also the label. It never touches anything else.
  `--run ID` limits it to one run, `--dry-run` only lists.
- Ctrl-C stops the run and cleans up first.
- Secrets come from environment variables only. API keys, tokens and join
  commands are hidden in every log line, report and message.
- The admin's dashboard session stays on the Pyo server. Ops the API
  refuses for API keys (Tailscale setup) are sent from there.
- Run it only with throwaway accounts: a Hetzner project, a tailnet and a
  Cloudflare zone used for nothing else.

## Unit tests

The runner's own logic has unit tests with fake machines. They need no
network and run in CI with the other script tests:

```bash
bun test scripts/e2e
```
