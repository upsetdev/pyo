---
name: pyo
description: Deploy and manage apps on Pyo. Use when the project has a pyo.jsonc file, or when the user asks to deploy, check or fix a Pyo service.
---

# Pyo

A project with a `pyo.jsonc` file deploys to Pyo. The file names the service and holds its settings.

## Deploy

- `pyo deploy` applies `pyo.jsonc`, sends this folder and follows the deployment to the end. Use it for local changes.
- The MCP tool `deploy_service` deploys a service with its current settings. A service built from Git builds its branch head, so push first. It returns a deployment id.
- In a folder with no `pyo.jsonc`, `pyo deploy` creates a service and links the folder. `pyo link` links the folder to an existing service.

## When a deployment fails

1. Read `get_deployment` with the deployment id. It has the status, why it failed, and the build and rollout logs.
2. If the build passed but the app crashes, read `get_service_logs` for the service.
3. Fix the cause in the code or in `pyo.jsonc`.
4. Deploy again and check the new deployment the same way.

The CLI has the same reads: `pyo status` and `pyo logs`.

## Try a version on some visitors

A service with a domain and no volumes can run a new version next to the current one.

1. `start_split` with the service id and `percent`, the share of visitors who get it. For a Git service it builds the branch head, or `commit`. For an image it runs `reference`.
2. `get_split` has its state, and requests, errors and p95 per version. `worse` is true when the new version fails clearly more often.
3. `set_split` changes the share. `finish_split` gives the new version to everyone. `stop_split` goes back to the current one. Ask the user before `finish_split`.

`deploy_service` is refused while traffic is split. These tools are found with `search_api` and run with `call_api`.

## Cron jobs

A cron job is a command that a service runs on a schedule, in UTC, with the service's image and variables.

- `list_cron_jobs` shows a team's jobs with their ids and latest runs.
- `save_cron_job` adds a job. With a job's `id` it changes only the fields you send, so `paused` alone pauses or resumes it.
- `run_cron_job` runs a job now. `list_cron_runs` shows how its runs ended and what they printed.

## Other operations

Use the MCP tool `search_api` to find an operation, such as adding a domain or scaling a service. Run it with `call_api`.

## Docs

https://pyo.dev/llms.txt lists every docs page as Markdown.
