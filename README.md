<div align="center">

<img src="./dash/public/favicon.svg" alt="Pyo logo" width="96" />

# Pyo

**Agentic infra on hardware you control.**

Deploy apps, run services, and create isolated sandboxes, from one machine to
a whole cluster.

</div>

```bash
curl -fsSL https://pyo.dev/install.sh | bash
```

Run it on any Linux machine: a laptop, a homelab, a cheap VPS, or dedicated
bare metal. It installs Pyo, then prints your dashboard address and a one-time
login. The [install guide](https://pyo.dev/docs/install) lists what it needs.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/dashboard-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="./docs/assets/dashboard-light.png" />
  <img src="./docs/assets/dashboard-light.png" alt="The Pyo dashboard overview, showing projects, recent deployments and domains" />
</picture>

## What it does

- **Apps:** deploy a Git repository, a container image or a template. Pyo
  builds it, runs it and serves it over HTTPS. Connect GitHub to deploy on
  every push. A failed deploy puts the previous version back.
- **Databases:** Postgres, MySQL and KV (Redis-compatible), with automatic
  failover and backups.
- **Sandboxes:** isolated machines for AI agents, code interpreters and CI.
  Each one runs in its own Firecracker microVM, or in gVisor on servers
  without KVM.
- **Servers:** start with one machine and add more over Tailscale. Deploys
  have no downtime, and stateless services move to a healthy server when one
  goes down.
- **Operations:** logs, metrics, analytics, a terminal into any service,
  encrypted secrets, a firewall for each service and scheduled backups.

You never have to touch Kubernetes. What Pyo deploys is standard Kubernetes,
and your services keep running when Pyo itself is down.

## For AI agents

- **MCP:** assistants like Claude and Cursor deploy and manage services
  through Pyo's [MCP server](https://pyo.dev/docs/mcp).
- **Coding agents:** `pyo agents` sets up the agent in your project folder to
  deploy to Pyo. See [For AI agents](https://pyo.dev/docs/ai-agents).
- **Sandbox SDK:** [`@pyodev/sandbox`](https://pyo.dev/docs/sandbox) runs
  commands, reads and writes files and opens ports in a sandbox.

## CLI

```bash
curl -fsSL https://pyo.dev/cli.sh | sh
pyo login --url https://your-pyo
pyo link      # choose the service this folder deploys
pyo deploy    # deploy and follow it live
```

In CI, set `PYO_URL` and `PYO_API_KEY` in place of `pyo login`. See the
[CLI docs](https://pyo.dev/docs/cli).

## Docs

Everything else is at [pyo.dev/docs](https://pyo.dev/docs), including
[updating](https://pyo.dev/docs/updating-pyo),
[uninstalling](https://pyo.dev/docs/uninstall) and the
[API](https://pyo.dev/docs/api).

To build from source or contribute, see [CONTRIBUTING.md](CONTRIBUTING.md).
Every image Pyo runs is listed in [IMAGES.md](IMAGES.md).

## Projects

- [pyo-docs](https://github.com/upsetdev/pyo-docs): the documentation.
- [pyo-web](https://github.com/upsetdev/pyo-web): the website, [pyo.dev](https://pyo.dev).
- [pyo-templates](https://github.com/upsetdev/pyo-templates): the one-click templates.
- [pyo-sandbox-images](https://github.com/upsetdev/pyo-sandbox-images): the images of the built-in sandbox templates.

Follow Pyo on X at [@pyo_dev](https://x.com/pyo_dev).

## License

Pyo is open source under the [Apache License 2.0](./LICENSE).
