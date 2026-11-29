# Deploying a tag or digest

Pyo 0.52.1. CI builds an image and wants Pyo to run exactly that image,
with a credential that can only deploy. Before this, only `saveService`
could change an image service's tag, and it needs a full-access key.

## Decisions

- **2026-11-29.** The `deploy` operation and a service's deploy hook take
  an optional `reference`: a tag or a digest.
- **2026-11-29.** The reference changes only the tag or digest of the
  service's image repository. The repository and registry never change
  this way.
- **2026-11-29.** The reference is saved as the service's own. The next
  plain deploy uses it, and the dashboard shows it.
- **2026-11-29.** A deploy hook can report the status of a deploy it
  started, with its own token. CI can wait without an API key.
- **2026-11-29.** A tag deploy to a cluster whose agent is older than
  0.52.1 goes ahead with a warning. It isn't refused.
- **2026-11-29.** When the registry can't be reached for the tag lookup,
  the deploy goes on. The servers pull the tag fresh
  (`imagePullPolicy: Always`), and the digest the pods run is recorded
  and pinned.
- **2026-11-29.** A deploy that set a new reference and didn't succeed
  puts the reference before it back on the service.
- **2026-11-29.** The Compose edge case below ("A service synced before
  0.52.1") stays as it is, documented.

## Who it affects and where

| Part | Who uses it | Where it runs |
|---|---|---|
| `deploy` operation, `reference` | API keys with deploy or full access, the CLI, the dashboard's API | pyo-api, self-hosted and Pyo Cloud |
| Deploy hook body, `reference` | anyone with a service's hook URL | pyo-api, self-hosted and Pyo Cloud |
| Hook status, `GET /api/hooks/deploy/{token}/{deploymentId}` | anyone with the hook URL | pyo-api, self-hosted and Pyo Cloud |
| `pyo deploy --ref` | CLI users and CI | the user's machine |
| MCP `deploy_service`, `reference` | assistants with a deploy or full-access key | pyo-api's MCP endpoint, self-hosted and Pyo Cloud |
| Hook panel example | developers of the team | dashboard |
| Tag lookup before a rollout | every deploy of an image service by a tag, with or without `reference` | pyo-api and pyo-agent, self-hosted and Pyo Cloud |
| Warning for an agent before 0.52.1 | tag deploys to clusters not updated yet | pyo-api (`deploy` response, hook response and status, deployment), dashboard's deployment page, CLI and MCP output |
| Pull fresh when the registry can't be reached | clusters whose servers pull through a registry mirror, offline ones included | pyo-agent 0.52.1, and pyo-api for Pyo registry |
| Reference put back after a failed deploy | every deploy that sets a new reference: API, CLI, hook, MCP, rollback | pyo-api, self-hosted and Pyo Cloud |

A deploy without a reference changes only in one way: a tag is looked up
before the rollout (see "A tag runs what it points to now").

## The reference

Accepted:

- A tag, by the OCI distribution spec: `[a-zA-Z0-9_][a-zA-Z0-9._-]{0,127}`.
- A digest: `sha256:` and 64 lowercase hex characters. Other algorithms are
  refused.

Anything with `/`, `@` or `:` that isn't a digest is refused with "Send
only a tag or a digest. A deploy can't change the service's image
repository." So `registry.example.com/other:v1` and `other@sha256:…` both
fail.

It applies to services whose source is `image`. Git and folder services
are built by Pyo and have no reference to set. Template services are
refused too: they move through the template's own upgrade path.

A reference doesn't go with `rollbackOf`, `retryOf` or `uploadId`.

`saveService` and `createService` hold an image service's saved
reference to the same grammar. A repository in the tag field gets "The
tag takes only a tag or a digest. Put the registry and repository in the
image." Before 0.52.1 a save took any text there, and the deploy failed
at the pull.

MCP's `deploy_service` takes an optional `reference` and passes it to the
`deploy` operation, so the same checks and messages apply.

`deploy::create` checks it, sets `spec.source.reference` on the service
with `jsonb_set` (env values stay sealed), and builds the deployment from
that. The deployment records it like any deploy: `data.source.reference`
and `revisionLabel`. The activity and audit entry say it in full:
"Deploying web with tag v1.2.3" or "… with digest sha256:…".

## A tag runs what it points to now

Found on Pyo Cloud 0.52.0 (2026-11-29). A service went from a digest to
the tag `go` and was deployed. It ran an old image. The server already had
an older `…:go` image, and the pod asked for the tag with Kubernetes'
default pull policy (`IfNotPresent`), so nothing was pulled.

- **2026-11-29.** A deploy of an image service by a tag looks the tag up
  in its registry first. The pods run `image@digest`, never the tag.

| Image | Who looks it up | How |
|---|---|---|
| Pyo registry, on the cluster Pyo runs on or one that pulls through its door | pyo-api, in `deploy::create` | `HEAD` of the manifest at the registry in Pyo's cluster, no login |
| The cluster's own registry (Pyo Cloud) | the agent | `HEAD` at `pyo-registry.pyo-system.svc.cluster.local:5000` |
| Any other registry | the agent | `HEAD` at the registry, with the team's login for its host |

- The agent reaches what the servers reach and already fetches the team's
  login for the pull secret. The API sends where to look in the
  deployment's `resolveTag` (registry, repository, tag).
- `HEAD` first, as `install.sh` does: Docker Hub doesn't count it against
  its pull limit. A registry that sends no `Docker-Content-Digest` gets a
  `GET`, and the manifest is hashed.
- A login goes to a token service over https only.
- The log says "Tag go of ghcr.io/acme/web is sha256:…". The digest is
  recorded as `imageId` straight away, so the hook status has
  `imageDigest` before the rollout ends.
- When the registry answers but doesn't give a digest, the deploy fails
  and nothing is applied. The live version keeps running, and the
  service stays `running`. It never falls back to an image a server has
  by that tag. The messages:
  - "The registry has no tag go for ghcr.io/acme/web. Push it, or deploy
    another tag."
  - "The registry refused to say what ghcr.io/acme/web is without a
    login. If it's private, add a login for its registry in Integrations,
    then deploy again."
  - "Couldn't ask the registry what tag go of ghcr.io/acme/web is now (it
    answered 503 Service Unavailable). Deploy again, or deploy a digest."
    Also for a token service that sends no token, and a manifest over
    4 MiB.
- When the registry can't be reached, the deploy goes on (see "When the
  registry can't be reached").
- A digest isn't looked up. Git and folder services are pushed and run by
  digest already.
- A failed rollout puts back exactly what ran (`pinnedImage`), not the
  tag again. Before, the fallback used the tag.
- A restart or a new replica runs the same digest, because the pod spec
  has it.

Why a digest and not `imagePullPolicy: Always`: the digest makes rollback
exact, it's what `imageId` records, and a restart doesn't go to the
registry. With `Always`, a replica started after the tag moved would run
the new image next to the old ones.

### When the registry can't be reached

Found 2026-11-29. Offline clusters reach registries only through a
containerd mirror on their servers. The agent can't look the tag up
there, but the servers can still pull it.

- Only for a connection or DNS failure, or no answer in time, from the
  registry or its token service. A registry that answers still fails the
  deploy as above.
- The pods get the tag with `imagePullPolicy: Always`, so containerd pulls
  it fresh, through its mirror when it has one. A server's older image by
  that tag doesn't run.
- The log and the deployment say: "Couldn't ask the registry what tag go
  of ghcr.io/acme/web is now (it couldn't be reached). The servers pull
  the tag fresh instead, and Pyo records its digest once it runs."
- The deployment records `tagUnresolved: true` and the line in
  `warnings`. `imageId` is empty until the pods run. Then it's their
  `imageID`, and the hook status has it as `imageDigest`.
- On success the deployment is pinned to that digest (`pinnedImage`). A
  rollback to it, and the next deploy's fallback, run that digest, not
  the tag.
- Pyo registry, looked up by pyo-api: the same. The spec has
  `pullAlways` and the warning comes back in the `deploy` response.
- Not pinned in place: the live pods keep the tag with `Always` until the
  next deploy. A replica that starts after the tag moved pulls the new
  image. The next deploy looks the tag up again.

### Agents before 0.52.1

An agent before 0.52.1 ignores `resolveTag` and `pullAlways` and runs the
tag as before. A cluster gets the new agent with its next update.

- The agent reports `resolveTag: true` in its capabilities from 0.52.1,
  like `tunnel`. The API reads it from `pyo.clusters.capabilities`.
- A tag deploy to a cluster that reported without it goes ahead, with:
  "This cluster's agent is older than 0.52.1, so it may run an older
  image already on the server for this tag. Update the cluster, or deploy
  a digest."
- Shown as `warning` in the `deploy` and `saveService` responses (the CLI
  and MCP print it), as `warning` on each started deploy in the hook's
  response, in `warnings` on the deployment and the hook status, and on
  the deployment's page in the dashboard.
- A cluster that never reported isn't warned about. A digest deploy and a
  rollback run a digest on any agent, so they aren't either. Neither is a
  tag in Pyo registry that pyo-api looked up itself.

## Why this is safe for a deploy credential

- A deploy key could already deploy, roll back, restart, stop and scale.
  A reference adds only the choice of which tag or digest of the image the
  service already runs.
- The image name the cluster pulls is still `source.image`, which only a
  full-access key or the dashboard can change. The checks that keep a
  team to its own images in Pyo registry run after the reference is set,
  as on every deploy.
- A registry login is still matched by the image's host, which doesn't
  change.
- A hook's body is parsed with unknown fields refused. `{"image": …}` gets
  a 400, not a silent ignore.
- A project's hook refuses a reference: one tag for every service of a
  project is rarely right.

## Hook status

`GET /api/hooks/deploy/{token}/{deploymentId}` returns:

```json
{
  "deploymentId": "dpl_…",
  "serviceId": "svc_…",
  "status": "succeeded",
  "done": true,
  "imageDigest": "sha256:…",
  "failure": null
}
```

- `imageDigest` is what the server pulled, once known. A digest deploy has
  it from the start.
- `failure` is the failure message when `status` is `failed`.
- Only deployments this hook started. The hook writes `data.hookId` on
  each one it starts. Another hook's token, a wrong token or a deployment
  the hook didn't start, even of the same service, gets 404.
- A wrong token counts against the address, as on the POST
  (`deploy-hook-wrong:ip`). Reads count per hook (`deploy-hook-status:hook`,
  720 an hour, one every 5 seconds).

Deployments a hook started before this change have no `hookId`, so their
status isn't readable this way.

## Rollback and previews

- A rollback still uses the earlier deployment's pinned image
  (`data.pinnedImage`, or the digest it was deployed with). A reference
  deploy is pinned the same way when it succeeds.
- **2026-11-29.** A rollback of an image service also puts back the
  reference that version ran with. After rolling back from `v2` to `v1`,
  the service says `v1`, and the next plain deploy runs `v1` (its digest
  now). Before 0.52.1 the service kept `v2`, and the next plain deploy ran
  `v2` again.
- Only within the same repository. When the image was changed since that
  version, the rollback still runs that version's pinned image, and the
  service keeps its reference.
- A version deployed without a reference puts the service back to none
  (`latest`).
- Previews copy Git services only, so a reference never applies to them.

### A failed deploy with a new reference

- **2026-11-29.** A deploy that changed the service's reference and then
  failed, was rolled back by the agent, or was cancelled puts the
  reference before it back. The next plain deploy runs the one that
  worked, not the failed one again.
- The deployment records the one before as `referenceBefore` ("" for
  none). It's put back only while the service still has the reference
  this deploy set. One changed since, in the dashboard or by another
  deploy, stays.
- The deployment's log says: "web is set back to tag v1. The next deploy
  runs it, not tag v2."
- A success keeps the new reference. A deploy that didn't change the
  reference changes nothing when it fails.
- The same for a rollback that set a reference: when it fails, the
  reference from before the rollback comes back.
- A tag that pyo-api can't find in Pyo registry is refused before
  anything is saved, so there's nothing to put back.

## Compose sync

- **2026-11-29.** A Compose sync applies the file's image and tag only
  when the file changed them since the last sync. A tag a deploy set, or
  one set in Pyo, stays while the file still names the image it named
  then. Before, every sync put the file's tag back.
- A service remembers the image the file named at the last sync, in
  `spec.compose.image` ("ghcr.io/acme/web:v1"). The import and every sync
  write it.
- The plan lists a kept tag as a note, not a change: "It stays
  ghcr.io/acme/web:v2, set by a deploy or in Pyo. The file still names
  ghcr.io/acme/web:v1, as at the last sync." Nothing is deployed for it.
- When the file names another tag or image, that one applies and is
  deployed, as before.
- A service synced before 0.52.1 doesn't remember the file's image. Its
  first deploy with a reference writes the image it ran until then, which
  was the file's after that sync. Without a reference deploy, its next
  sync applies the file's image as before, and remembers it from then on.

### A service synced before 0.52.1, with a tag changed in the dashboard

Known, and left as it is (2026-11-29).

A Compose service last synced before 0.52.1 doesn't remember the file's
image. When its tag was changed in the dashboard since that sync, and no
deploy with a reference ran since, its next sync can't tell the
dashboard's tag from the file's. It applies the file's tag once, as every
sync did before 0.52.1, and deploys it.

- It happens once. That sync remembers the file's image, and later syncs
  keep a tag set in the dashboard.
- To keep the dashboard's tag: deploy it with a reference before the
  next sync (`pyo deploy --ref v2`, or the deploy hook with
  `{"reference": "v2"}`). That deploy remembers the file's image too.
- Or set the tag in the file, so both name the same one.

## Not done

- The hook endpoints aren't in the OpenAPI spec, which covers API-key
  endpoints only. The `reference` field of `deploy` is.
