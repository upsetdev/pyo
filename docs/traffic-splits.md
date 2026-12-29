# Traffic splits

A service's traffic can be split between its current version and a new
one, to try the new version on some visitors before everyone gets it.

## Decisions

- **2026-12-29.** A visitor stays on one version by IP address. Pyo sets no
  cookie and stores nothing in the browser.
- **2026-12-29.** The new version has more errors: the dashboard warns. It
  doesn't stop the split by itself.
- **2026-12-29.** While traffic is split, the service itself can't be
  deployed. A push to its branch replaces the new version and keeps the
  share.

## Who it affects and where

| Part | Who it affects | Where it runs |
|---|---|---|
| Weighted routes | services with a split. The routes of others don't change | pyo-agent, self-hosted and hosted |
| Requests and errors per version | services with a split | pyo-agent and the Pyo API |
| Split traffic, the split card | everyone who may deploy the service | dashboard |
| `startSplit`, `setSplit`, `stopSplit`, `finishSplit`, `GET /services/{id}/split` | API keys and assistants with deploy access (the last one with read access) | the Pyo API and MCP |

A cluster needs an agent that reports `gatewayRules: 3`, and an install
that isn't outdated: its admission policy has to allow `loadBalancer` on
route policies. Starting a split says so when it doesn't.

## What can be split

A running service with a domain and no volumes, that runs an image or
builds from Git. A split covers all its domains. These can't be split:

- a service with a volume, since two versions can't use it at once
- a service built from an uploaded folder
- a cron job, or a service without a domain
- TCP and UDP ports: they keep going to the current version

## How it works

The new version is a copy of the service in the same project, as a pull
request's preview is. It has the same variables, databases, size and number
of replicas. It has no domains, public ports or cron jobs of its own.
A database migration in the new version affects both.

The gateway sends each request to one of the two by weight. It picks by a
hash of the visitor's IP address:

- The same address gets the same version, also after a restart of the
  gateway or the service.
- Raising the share moves visitors from the current version to the new
  one, never back.
- People behind one address get the same version.
- A visitor whose address changes can get the other version.

Behind a load balancer, turn on PROXY protocol. Without it every visitor
has the load balancer's address and gets the same version.

Each request carries `x-pyo-version: current` or `x-pyo-version: new` to
the service, so it can log which version it is.

## States

| State | What it means | What ends it |
|---|---|---|
| `starting` | the new version is being built and started. Everyone gets the current one | it's ready, or the split is stopped |
| `running` | the share of visitors gets the new version | `stopSplit` or `finishSplit` |
| `finishing` | the service is being deployed with the new version. Both keep serving | that deployment. If it fails or is cancelled, the split goes back to `running` |
| `stopping` | the routes go back to one version, then the copy is deleted | the agent's answer. If it couldn't change them, the split goes back to `running` with the reason |

Finishing deploys the image the new version runs. Nothing is built again,
except for a static site, whose files are built again from the same commit.
The service's own settings count, so a variable changed during the split
goes live with it.

## Pushes and deploy hooks

While traffic is split, a push or a deploy hook deploys to the new version.
Stopping a split leaves its commits out of deploy on push: the service gets
the next commit, or one you deploy by hand.

A split started on a commit you picked keeps it until the branch gets a new
one.

## Numbers

Requests, server errors and p95 are counted per version since the new
version last changed, on clusters that collect analytics. They come a
minute or two late. The new version counts as worse from 50 requests on,
when its error rate is at least twice the current version's and at least 1
point higher.
