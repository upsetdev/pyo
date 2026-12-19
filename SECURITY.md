# Security

## Report a vulnerability

Please don't report it in a public issue. Tell us privately instead:

- on GitHub: [report a vulnerability](https://github.com/upsetdev/pyo/security/advisories/new)
- or by email to support@pyo.dev, with "Security" in the subject

Say what's affected, how to reproduce it and which version you run (it's
under **Settings › Updates**). We'll confirm we got it, keep you posted on
the fix and credit you in the advisory if you'd like.

This covers Pyo, its CLI, `pyo-server` and its bootstrap `server.sh`, its install scripts and its images, listed in
[IMAGES.md](IMAGES.md). Pyo Sandbox's templates live in
[upsetdev/pyo-sandbox-images](https://github.com/upsetdev/pyo-sandbox-images),
and you can report those here too.

## Where images come from

- **Pyo's own images.** They're on ghcr.io and Docker Hub, under the same
  names (`upsetdev/pyo-agent`). Servers pull them from ghcr.io, and from
  Docker Hub when ghcr.io fails. Pyo pulls them by digest, and the
  release workflow checks that Docker Hub's copy has ghcr.io's digest. So
  a copy changed on Docker Hub doesn't run: its digest wouldn't match.
  What Docker Hub can do is refuse to serve one.
- **Only Pyo's.** The fallback covers `ghcr.io/upsetdev/pyo` and
  `ghcr.io/upsetdev/pyo-*` alone. Any other ghcr.io image, like an app
  you deploy from there, only ever comes from ghcr.io. Otherwise a pull of
  `ghcr.io/alice/app:latest` during an outage could get whoever owns
  `alice/app` on Docker Hub.
- **Third-party images.** They come from Docker Hub, pinned by digest.
- **The list.** [IMAGES.md](IMAGES.md) has every image.
- **Peer to peer.** k3s's embedded registry (Spegel), which would let a
  cluster's servers pull images from each other, is off. Turned on, every
  server would trust every other server's images by digest.
- **Settings on the server.** Pyo writes its entries in
  `/etc/rancher/k3s/registries.yaml` (mode 600, it holds the cluster's
  registry login) and keeps yours.

## Supported versions

| Version | Security fixes |
|---|---|
| The latest release | Yes |
| Older releases | No. Update to the latest |

A fix comes as a patch release, like 0.5.1 after 0.5.0. A self-hosted Pyo
shows it in the update notice and under **Settings › Updates**, and applies
it from there or by itself when automatic updates are on. A hosted Pyo is
updated by whoever runs it.
