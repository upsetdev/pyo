# Development images

CI builds Pyo's images and sandbox server files for each commit on `dev` and publishes them on ghcr.io. Development installs use them instead of building locally (`scripts/pyo-up.sh --ci`). A development build's sandbox servers install their files from them (`sandbox.sh --dev-commit`), and its servers take `pyo-server` from them (`server.sh --dev-commit`). They aren't releases, and an installed Pyo never takes them as one.

## Where they are

| What | Where |
| --- | --- |
| Each image release.yml builds, by its old nested name | `ghcr.io/upsetdev/pyo-dev/<image>:<commit>`, such as `pyo-dev/agent:<commit>` and `pyo-dev/postgres:16-<commit>` |
| The newest commit's images | the same, at `:dev` (`postgres:16-dev`) |
| The commit's files: `release.json`, its Sigstore bundle, `sandbox.sh`, the four sandbox server tarballs, and `pyo-server-linux-x86_64` and `pyo-server-linux-aarch64` | the OCI artifact `ghcr.io/upsetdev/pyo-dev/release:<commit>`, and `:dev` |

`<commit>` is the full commit hash. The artifact's `release.json` lists the commit, the crate version, each image pinned by digest, the SHA-256 of each sandbox tarball (`sandbox`, `sandboxGvisor`), of each `pyo-server` (`server`, by `linux-<arch>`) and of `sandbox.sh`. It isn't a release's `release.json`: it has no manifests, and its version is the crate's version on `dev`.

Pull them without logging in once the packages are public. GitHub makes each new package private. The workflow's last job warns about each package that isn't public yet.

## When they're built

On a push to `dev`, CI (`ci.yml`) builds while the tests run and publishes after they pass:

- **Dev build** (`.github/workflows/dev-build.yml`) starts with the tests. It builds the Rust images, `pyo-server` and the sandbox server files. It can only read the repository, and keeps what it built in the run's artifacts.
- **Dev images** (`.github/workflows/dev-images.yml`) starts once every other job passed, **Dev build** too. It pushes and signs those images, builds or tags the other ones, and publishes the commit's files.

When a test or a build fails, or a newer push cancels the run before they're done, nothing of that commit is published. The Rust images and `pyo-server` stay in the run's artifacts for one day. After that, running only the failed jobs again can't publish them. Run all the jobs again instead. Commits that change only docs don't run CI, so they get no dev images.

Run by hand on another branch (Actions › Dev images › Run workflow), **Dev images** runs the build itself, without CI's tests. It publishes that commit's images and files under the commit's tag only. The `:dev` tags stay where they are. GitHub runs a workflow by hand only when the workflow is on `main` too.

## Signing

Everything is signed keyless with cosign, as `https://github.com/upsetdev/pyo/.github/workflows/dev-images.yml@refs/heads/dev`. A run on another branch signs as that branch, so `sandbox.sh` and `pyo-up.sh` refuse it.

A release is signed as `release.yml` at a `v*` tag. These things keep a development image from passing as a release's:

- Installs, updates from the dashboard, the verifier and `scripts/copy-image.sh` take only `release.yml`'s signature at a tag.
- `Release::problems` (`crates/pyo-proto/src/lib.rs`) refuses a release with any image under `ghcr.io/upsetdev/pyo-dev/`, as one of its images or in its manifests.
- The dev images aren't mirrored to Docker Hub, and their names don't match the Docker Hub fallback for Pyo's own images.

## Cost

- GitHub's standard runners: `ubuntu-24.04`, and `ubuntu-24.04-arm` for the arm64 sandbox files.
- The seven Rust images are built in one job. They share one build of the binaries, with the `dev-release` profile. `pyo-server` for x86-64 comes from the same build. `pyo-server` for arm64 is built on an `ubuntu-24.04-arm` runner.
- `waf`, `geoip`, the three Postgres images and the two MOCO images also carry a tag of what they're built from. That's `scripts/image-tags.sh` for `waf`, `geoip` and MOCO, as releases tag them, and the Dockerfile's git hash for Postgres. When that tag is already published and signed on `dev`, the commit gets the existing image under its own tag, and the image isn't built again.
- The guest kernel is the one the last release kept on ghcr.io for its tag (`scripts/image-tags.sh sandbox-kernel`), else `sandbox.yml`'s cache, else it's built.
- There is no CVE scan, provenance or SBOM. Releases have them.

## A development build

A build marks itself as a development build when `PYO_DEV_COMMIT` is set at compile time, to a full commit hash. The dev images workflow sets it to its commit. `scripts/pyo-up.sh` sets it for local builds. A release is built without it.

A development build's setup commands (a sandbox server's, and a cluster's connect, join and tailnet commands) differ in two ways:

- It runs `server.sh` from its commit: `https://raw.githubusercontent.com/upsetdev/pyo/<commit>/deploy/server.sh`. When `PYO_SCRIPTS_URL` names a mirror, or the script comes from Pyo itself (`/install/server.sh`), that one is used as it is.
- It passes `--dev-commit <commit>` after the token: `bash -s -- sandbox <token> --dev-commit <commit>`, and the same for `join`, `connect` and `tailnet`.

With `PYO_SETUP_SCRIPTS=1` the sandbox server's command runs `sandbox.sh` the same way, from `deploy/sandbox.sh` at the commit. The cluster's commands then run `connect.sh` and `join.sh` as before.

The script then takes the commit's artifact, checks its `release.json` against the dev workflow's signature and the commit, and checks each tarball, and `pyo-server` against its `server` sum. A `pyo-server` you built yourself runs with `--bin FILE --dev`, unchecked. A released build's command runs `pyo.dev/v/<version>/server.sh`, which carries its release. From a mirror it adds `--version`.

For a local build, `pyo-up.sh` picks the commit like this. It starts at the newest commit on `origin/dev` at or before the point where your branch leaves it. Then it goes back up to 20 commits to the first one CI published. `PYO_UP_DEV_COMMIT` picks the commit yourself. Your local changes to `server.sh`, `pyo-server`, `sandbox.sh` or the sandbox daemon aren't in that commit's files.

## Deploy CI's images

```bash
scripts/pyo-up.sh --ci            # this checkout's HEAD
scripts/pyo-up.sh --ci 1a2b3c4    # another commit
```

It runs the commit's own copy of `pyo-up.sh` and manifests, from `git archive`, so uncommitted changes aren't deployed. It checks the signatures of `release.json` and of every image with cosign. Add `--insecure-skip-verify` to skip those checks, for instance for a run on another branch.
