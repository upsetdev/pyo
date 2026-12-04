# Rollouts and health checks

How a service's new version replaces the old one without downtime, and how
its health check decides when a replica is ready.

## Decisions

- **2026-12-03.** A health check's `initialDelaySeconds` is a start
  period, as Compose's `start_period`. The check runs from the start,
  failures in that time don't count, and a replica is ready at the first
  pass. Before, Kubernetes waited the whole delay before the first check.
- **2026-12-03.** Each check may take 5 seconds before it counts as failed.
  Before, Kubernetes' default of 1 second failed apps that answered slowly
  under load.
- **2026-12-03.** A deploy starts all new replicas at once when the
  servers have room for all of them next to the running ones. Otherwise
  they start one at a time, as before. Old replicas still stop only once
  new ones are ready.

## Who it affects and where

| Part | Who it affects | Where it runs |
|---|---|---|
| Start period | every service with a health check (HTTP, TCP or command), on its next deploy | pyo-agent, self-hosted and Pyo Cloud |
| 5 second check timeout | the same services | pyo-agent, self-hosted and Pyo Cloud |
| "Time to start" field | the health check form in the dashboard | dashboard |
| All replicas at once | deploys of a running service with 2 or more replicas, no GPU and no ReadWriteOnce volume | pyo-agent, self-hosted and Pyo Cloud |

For the health check changes, services with no health check, cron jobs
and static sites served by pyo-static don't change.

## Replicas during a deploy

A deploy of a running service keeps its old replicas serving until new ones
are ready, so there's no downtime:

| Service | How it rolls |
|---|---|
| Room on the servers for every new replica | all new replicas start at once. Each old one stops as a new one is ready |
| Not enough room for all of them | one new replica at a time |
| Replicas already waiting for room | old replicas may stop first to make room |
| A GPU | one old replica stops, then a new one starts |
| A ReadWriteOnce volume | all old replicas stop, then the new ones start |

Room is judged when the deploy starts, from each server's allocatable CPU
and memory minus what the pods on it request. Only servers the service may
run on count (placement, tags, taints, ready). A replica has to fit on one
server. When the cluster can't be read, it counts as no room. The deploy
log says "all N new replicas start at once" when they do.

## Health checks

A service's health check is one of:

- `http`: a GET of `path` on `port`, ready on a 2xx or 3xx answer.
- `tcp`: `port` accepts a connection.
- `exec`: `command` exits 0.
- `none`: deploys don't wait for it.

The agent runs it three ways on each replica:

| Probe | When | What a failure does |
|---|---|---|
| Startup | every 2 seconds (or every period, when that's shorter) from the start, until the first pass | restarts the container when nothing passed within the start period, 30 seconds and three periods |
| Readiness | every period, once the startup check passed | takes the replica out of traffic after 3 failures in a row |
| Liveness | every period, once the startup check passed | restarts the container after 3 failures in a row |

A replica with a 120 second start period that answers after 20 seconds is
ready after about 20 seconds. The restart limit is the same as before: the
liveness check used to wait the start period plus 30 seconds.

A deploy fails with "its health check keeps failing" when the check keeps
failing for the start period, 30 seconds and six periods (at least a
minute). Startup check failures aren't shown in the deploy log while the
app starts. The last failure is shown when the deploy fails.

From Compose, `healthcheck.start_period` sets the start period and
`healthcheck.interval` the period.
