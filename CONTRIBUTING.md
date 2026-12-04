# Contributing to Pyo

Thanks for helping with Pyo. This guide covers running it from source, the
checks a pull request has to pass, and a few conventions.

What's in the repository:

| Path | What it is |
|---|---|
| `crates/` | The Rust workspace: `pyo-api` (the API, which also serves the dashboard), `pyo-agent`, `pyo-builder`, `pyo-cli` (the `pyo` binary), `pyo-server` (the `pyo-server` binary that sets a machine up as one of Pyo's servers, docs/pyo-server.md), `pyo-verify` (the verifier), `pyo-flows`, `pyo-proto`, and the database crates `pyo-db-controller`, `pyo-kv` and `pyo-resp` |
| `dash/` | The dashboard: React, Vite and TanStack Router |
| `waf/` | The WAF's processor, in Go (see [`waf/README.md`](waf/README.md)) |
| `deploy/images/` | Dockerfiles for every image Pyo ships |
| `deploy/k8s/` | The manifests Pyo is deployed with |
| `scripts/` | Development and release scripts |

## Requirements

- **Linux on x86-64** with `sudo`. Pyo runs in [k3s](https://k3s.io), which
  `scripts/setup-host.sh` installs. The setup script uses `apt-get`, so a
  Debian or Ubuntu machine is easiest.
- **Rust 1.99.1**, the version CI and the images build with.
- **Bun 1.4.2** for the dashboard and the scripts in `scripts/` and `dash/scripts/`.
- **Docker** for the WAF. `waf/build.sh` runs Go 1.26 in a container, so you
  don't need Go installed.
- **Tailscale** (optional) to reach your development Pyo from other devices
  over HTTPS.

## Run Pyo from source

Everything Pyo needs (Postgres, ClickHouse, the API, the dashboard, BuildKit
and an image registry) runs inside k3s. Images are built by BuildKit in the
cluster, pushed to the cluster's registry on `127.0.0.1:5005`, and deployed
from there.

**1. One-time host setup (as root):**

```bash
sudo bash scripts/setup-host.sh
```

Read the script before you run it. It changes the machine:

- It installs `build-essential` and `pkg-config` with `apt-get`.
- It writes `/etc/rancher/k3s/config.yaml` and `/etc/rancher/k3s/registries.yaml`,
  then installs k3s with Traefik turned off. If k3s is already installed, it
  replaces those two files and restarts k3s.
- Ports **80, 443, 8000 and 5005** must be free. The script stops if they
  aren't. k3s also uses **6443**.

To undo it, run `/usr/local/bin/k3s-uninstall.sh`.

If you skip this step, `scripts/pyo-up.sh` asks to run it for you.

**2. Build and deploy (as your normal user):**

```bash
scripts/pyo-up.sh                   # build the images that changed, then deploy
scripts/pyo-up.sh --only pyo,agent  # build just these images, then deploy
scripts/pyo-up.sh --all             # build every image, then deploy
scripts/pyo-up.sh --no-build TAG    # redeploy images already built with TAG
scripts/pyo-up.sh --dry-run         # print what would be built, and stop
scripts/pyo-up.sh --verbose         # stream the builds' output as they run
scripts/pyo-up.sh --release 0.1.0   # install a published release instead
scripts/pyo-up.sh --ci [COMMIT]     # deploy CI's images of a commit on dev, no build
```

`--ci` deploys the images CI published for a commit on `dev` (HEAD by
default) from `ghcr.io/upsetdev/pyo-dev/`. It runs that commit's own
`pyo-up.sh` and manifests, so uncommitted changes aren't deployed. It needs
`cosign` to check their signatures, or `--insecure-skip-verify`. CI
publishes a commit once every CI job passed on `dev`. See
[docs/dev-images.md](docs/dev-images.md).

A build from `pyo-up.sh` is a development build. Its sandbox server
command installs `sandbox.sh` and the sandbox files CI published for a
commit on `dev`, not the last release's. `pyo-up.sh` picks the newest
commit on `origin/dev` at or before the point where your branch leaves it.
It goes back up to 20 commits to the first one CI published. It prints the
commit it picked. `PYO_UP_DEV_COMMIT=<commit>` picks one yourself. Your
local changes to `sandbox.sh` or the daemon aren't in those files.

When it's done, the dashboard is on <http://localhost:8000>. On a fresh
install, the script prints a one-time login for `admin@pyo.local`.

Run `scripts/pyo-up.sh` again after each change you want to try in the cluster.
It builds with `scripts/build-images.sh`, which you can also run on its own:

- **Images:** `pyo`, `agent`, `builder`, `flows`, `db-controller` and `kv`
  (all from `deploy/images/pyo.Dockerfile`, one target each), `waf`,
  `geoip`, `postgres-16`, `postgres-17`, `postgres-18`, `mysql-operator`
  and `mysql-backup`. These are the names `--only` takes.
- **Only what changed:** each build gets a new timestamp tag, but an image
  whose inputs (its Dockerfile and the files it copies, tracked or not) are
  the same as at its last build keeps that build's tag, and isn't built,
  pushed or rolled out again. The Rust binaries are compiled once for all
  six Rust images and then hashed, so a change in `pyo-api` rebuilds only
  the `pyo` image. The last tags are in `~/.cache/pyo-up/images.tsv`.
  Delete it, or use `--all`, to build everything.
- **In parallel:** up to four builds run at once (`PYO_BUILD_JOBS`). Each
  one's output goes to a log. If one fails, the script stops and shows the
  end of that log.
- **Progress:** in a terminal, a board shows each image's state, time and
  current build step, redrawn every second (for the Rust binaries, also the
  crates compiled so far). Piped or in CI, it prints a line when a build
  starts or ends and every 15 seconds while one runs. `--verbose` streams
  every build's output instead, each line prefixed with its image. While
  `pyo-up.sh` waits for a rollout it shows the ready replicas and the time,
  and a pod that can't start (image pull, crash) right away, with its last
  log lines. `NO_COLOR` turns colors off.
- **Cargo profile:** the images are compiled with the `dev-release` profile
  (`Cargo.toml`), which compiles faster than `release`. Releases use
  `release`. Set `PYO_CARGO_PROFILE=release` to build like a release.

What `pyo-up.sh` does besides building and deploying:

- It downloads `buildctl` to `~/.local/bin` if you don't have it.
- It uses `sudo` to install the systemd timers `pyo-connect` and
  `pyo-tailnet`, the helper scripts in `/usr/local/lib/pyo`, and a key in
  `/etc/pyo`. These connect this machine as a server once you've signed up,
  and put it on your tailnet once Tailscale is set up in Pyo.
- On Ubuntu with kernel 6.17 or later, it applies the AppArmor workaround in
  `deploy/host/apparmor-workaround.sh`. Without it, Postgres never becomes
  ready.
- Set `MAXMIND_LICENSE_KEY` when you run it to get visitor locations. Without
  a key, locations show as unknown.

**Where Pyo is:** without Tailscale, Pyo is on `https://pyo.<public-ip>.nip.io`
and on plain HTTP at `:8000` from this machine and its private network. Once
Tailscale is set up in Pyo (Integrations), it's also on
`https://pyo.<tailnet>.ts.net`, with its registry on
`https://registry.<tailnet>.ts.net`. Tailscale's certificates are public, so
your tailnet's name ends up in Certificate Transparency logs. If you don't
want that, use a randomized tailnet name.

## Work on the dashboard

The dashboard lives in `dash/`, a Bun workspace: run `bun install` and the
`bun run` scripts (`dev`, `build`, `typecheck`, `test`) from the repository
root. The Vite dev server (<http://localhost:5173>) proxies `/api`,
`/install` and the OAuth discovery paths to a running Pyo API.
`PYO_API_URL` sets which API it uses, read from the repository's `.env`.

```bash
cp .env.example .env
bun install
```

**Against the Pyo in k3s:** set `PYO_API_URL=http://localhost:8000` in
`.env`, then run `bun run dev`.

**Against an API you run with Cargo:** keep the default
`PYO_API_URL=http://127.0.0.1:8071`. The API needs a Postgres database. It
doesn't read `.env`, so export its settings in the shell (the others are
listed in `.env.example`):

```bash
DATABASE_URL=postgres://pyo:PASSWORD@127.0.0.1:5432/pyo \
LISTEN_ADDR=127.0.0.1:8071 \
cargo run -p pyo-api
```

Then run `bun run dev`.

The template catalog in `dash/src/lib/pyo/catalog.json` comes from
[pyo-templates](https://github.com/upsetdev/pyo-templates). Don't edit it by
hand. Run `bun scripts/sync-templates.ts` in `dash/` with pyo-templates built
next to this repository. CI and the release check that it matches
pyo-templates' `main`.

## Run the checks

CI (`.github/workflows/ci.yml`) runs these on every pull request. Run them
before you open one:

```bash
# Rust
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked --workspace

# Dashboard and scripts, and their tests
bun install --frozen-lockfile
bun run typecheck
bun run test
bun run build

# The migration check against main
bun run scripts/check-migrations.ts --base origin/main

# WAF (go vet, go test and a build, in docker)
waf/build.sh
```

The tests that need a real Postgres are ignored by default. CI runs them in
groups against a throwaway database, each group in a process of its own.
Run them the same way:

```bash
export DATABASE_URL=postgres://postgres:pyo@localhost:5432/pyo
PYO_SECRET_KEY=$(openssl rand -hex 32) cargo test -p pyo-api --lib -- --ignored \
  rls::tests teams_rls_tests teamsec_tests teamobs_tests auth::key_tests auth::invite_tests \
  cloudflare::http_tests admin_sign_in_tests vault::tests
cargo test -p pyo-api --lib -- --ignored compose_sync::db_tests
cargo test -p pyo-api --lib -- --ignored tailscale::tests
cargo test -p pyo-api --lib -- --ignored sandbox::outbound::tests sandbox::outbound::self_hosted_tests sandbox::relay::tests
cargo test -p pyo-api --lib -- --ignored volumes::tests updates::hosted_tests registry::tests
cargo test -p pyo-api --lib -- --ignored agent:: agent_auth:: builders:: terminal:: jobs::
cargo test -p pyo-api --lib -- --ignored ops:: routes:: source_uploads:: registrydoor::
cargo test -p pyo-api --lib -- --ignored databases::tests database_imports::tests
cargo test -p pyo-api --lib -- --ignored teambackup::tests backup::tests::export_real_db
cargo test -p pyo-api --lib -- --ignored platform_import::tests previews::tests
cargo test -p pyo-api --lib -- --ignored ratelimit::tests twofactor::tests cli::tests \
  github::tests install:: cloud::bootstrap::tests
cargo test -p pyo-api --lib -- --ignored sandbox::tests sandbox::keys::tests \
  sandbox::base::tests
cargo test -p pyo-api --lib -- --ignored migrate::tests
```

The first group needs `PYO_SECRET_KEY` from the start. The others run without
it. Keep the groups apart: some tests set environment variables for their
whole process. The database imports group sets a backup store's address,
and the backups group needs none.

These ignored tests need more than Postgres, and CI doesn't run them: the
Garage ones in `backup` and `backupstore` (a real store), the ClickHouse
ones in `retention` and `totals`, `domainproof` and `sandbox::images` (the
internet), and the WAF harness below. `mail::tests::write_previews` and
`mcp::tests::print_tools` write files for people to look at.

The end-to-end suite installs a Pyo release on throwaway machines and
checks installs, deploys, the gateway, databases and updates. How to run
it and add tests: [`docs/e2e.md`](docs/e2e.md). Its runner's unit tests
run with `bun test scripts/e2e`.

If you change the WAF's custom rules, also run the end-to-end harness. It
runs the WAF behind a real Envoy in docker. See [`waf/README.md`](waf/README.md):

```bash
PYO_WAF_CONFIG=/tmp/waf.json cargo test -p pyo-api waf_harness_config -- --ignored
waf/test/rules.sh /tmp/waf.json <GeoLite2-Country.mmdb>
```

## Build with little memory

`cargo test` builds with the `dev` profile, which writes full debug info.
Building `pyo-api`'s tests that way can take more memory than a small
machine has. The `local` profile in `Cargo.toml` leaves out debug info
and incremental state, and keeps codegen units small. With one build job
it's made to fit in about 4 GB:

```bash
CARGO_BUILD_JOBS=1 cargo test --profile local --locked -p pyo-proto
```

To hold a build to a memory limit, run it in a systemd scope without swap.
A build that goes over the limit is stopped, not the machine: the kernel
kills rustc, and cargo reports `signal: 9, SIGKILL`.

```bash
systemd-run --user --scope -p MemoryMax=5G -p MemorySwapMax=0 \
  env CARGO_BUILD_JOBS=1 cargo test --profile local --locked -p pyo-api
```

The profile builds into `target/local/`, beside `dev`'s `target/debug/`,
so switching between them rebuilds neither. Its backtraces name
functions but have no line numbers. Use `dev` to debug. CI and the images
don't use it.

### Target directories

Each worktree builds into its own `target/`, cargo's default. Don't point
`CARGO_TARGET_DIR` at a directory other worktrees use. Their builds wait
on each other's lock, and the binaries cargo writes to
`target/debug/<name>` are whichever branch built last.
`.cargo/config.toml` can't prevent it: `CARGO_TARGET_DIR` takes precedence
over it.

Each `target/` holds its own copy of the dependencies, several GB. To free
disk, `scripts/clean-targets.sh` removes the `target/` of each worktree
whose branch is merged into `origin/dev`:

```bash
git fetch origin
scripts/clean-targets.sh           # lists them with their size, removes nothing
scripts/clean-targets.sh --delete  # removes them
```

It keeps a `target/` that changed in the last 2 days (`--days`): a branch
just made from `dev` looks merged too. `--base origin/main` compares with
`main` instead.

## Database migrations

Migrations run while the previous release is still serving, so the previous
release has to keep working on the new schema.

- Add a new file with the next number in `crates/pyo-api/migrations/`, for
  example `0002_what_it_does.sql`.
- Additive changes are always fine: new tables, nullable columns, and columns
  with a default.
- Removing or renaming something takes several releases.
- Never edit a migration that has been merged.
- A new table with a `team_id` gets a row security policy like the ones in
  `0022_row_security.sql`, or a place in `NOT_COVERED` in `rls.rs`.

`scripts/check-migrations.ts` enforces these rules in CI. The full rules are
in [RELEASING.md](RELEASING.md#change-the-database).

## Docs and API reference

The docs live in [pyo-docs](https://github.com/upsetdev/pyo-docs). The website
that renders them is [pyo-web](https://github.com/upsetdev/pyo-web). Templates
live in [pyo-templates](https://github.com/upsetdev/pyo-templates). Keep
`pyo-docs` checked out next to this repository when you change the API, the
CLI or the MCP tools.

Some pages are generated from the code, so don't edit them by hand:

- **API reference:** the OpenAPI file comes from the `#[utoipa::path]`
  attributes and the operations in `crates/pyo-api/src/ops.rs`. Regenerate it
  with `cargo run -p pyo-api --bin openapi`, which writes it to
  `../pyo-docs/openapi/pyo.json`. When `pyo-docs` is checked out next to this
  repository, `cargo test` fails if that copy is out of date.
- **MCP tools and CLI commands:** these come from `crates/pyo-api/src/mcp.rs`
  and the CLI's help. Run `cargo build -p pyo-cli` here, then
  `bun run generate` in `pyo-docs`.
- **pyo.jsonc schema:** the JSON Schema editors use for `pyo.jsonc` comes
  from the config types in `crates/pyo-cli/src/config.rs`, and their doc
  comments are its descriptions. Regenerate it with
  `PYO_WRITE_SCHEMA=1 cargo test -p pyo-cli schema`, which writes it to
  `../pyo-docs/schema/pyo.json`. pyo.dev serves it at
  `https://pyo.dev/schema/pyo.json`. Like the API reference, `cargo test`
  fails if that copy is out of date.

See [RELEASING.md](RELEASING.md#api-reference) for details.

### Wording in the dashboard and docs

- Machines are **servers**, never "nodes".
- Keep dashboard copy minimal: short labels, no explanations that the UI
  already makes clear.
- No Kubernetes jargon in the dashboard. People use Pyo without knowing it
  runs on k3s.
- The traffic layer is the **Gateway** in the dashboard and **Pyo Gateway**
  in the docs.

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org):

```
<type>(<optional scope>): <short summary>

<optional body: what and why, wrapped at 72 characters>

<optional footer: BREAKING CHANGE: ..., Refs #123>
```

- Types: `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`,
  `ci`, `chore`, `revert`.
- Write the summary in lowercase and the imperative mood ("add", not
  "added"), with no trailing period, in about 72 characters or fewer.
- Make each commit one logical change. Put unrelated changes in separate
  commits.
- Mark breaking changes with `!` after the type or scope, as in
  `feat(api)!: ...`, and add a `BREAKING CHANGE:` footer.
- Mark a security fix with the scope `security` or a `Security:` footer,
  with the advisory's id when there is one (`Security: GHSA-xxxx-xxxx-xxxx`).
  It's listed under Security Fixes in the release.
- The release notes are made from these messages (see
  [RELEASING.md](RELEASING.md#release-notes)), so write the summary for
  the people who run Pyo.

## Pull requests

- The pull request template asks for what a review needs. Fill it in.
- Keep a pull request to one change, and explain what it changes and why.
- Make sure the [checks](#run-the-checks) pass.
- Add or update tests for what you change.
- Include screenshots for dashboard changes.
- If the API, CLI or MCP tools change, open a matching pull request in
  pyo-docs with the regenerated pages.

## Security issues

Don't report vulnerabilities in public issues. Report them privately through
[GitHub's security advisories](https://github.com/upsetdev/pyo/security/advisories/new).

## Licence

Pyo is licensed under the [Apache License 2.0](LICENSE). By contributing,
you agree that your contributions are licensed under it too.
