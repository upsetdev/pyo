# Integrations

Files that connect AI assistants to Pyo's MCP server. The server is at `<your Pyo>/api/mcp`. Pyo Cloud's is `https://cloud.pyo.dev/api/mcp`. Assistants sign in with OAuth in the browser, so no config holds a token.

## Claude Code plugin

`claude-code/` is a Claude Code plugin. It adds Pyo's MCP server and a `pyo` skill that covers deploying with `pyo deploy` or `deploy_service`, and fixing failed builds. The marketplace that lists it is `/.claude-plugin/marketplace.json` at the repo root.

Install it in Claude Code:

```
/plugin marketplace add upsetdev/pyo
/plugin install pyo@pyo
```

On Claude Code 2.1.275 or later this also works in one step:

```
/plugin install pyo --marketplace upsetdev/pyo
```

The plugin connects to Pyo Cloud. For your own Pyo, set `PYO_URL` before you start Claude Code. It's the same variable the `pyo` CLI reads.

```
export PYO_URL=https://pyo.example.com
```

Then run `/mcp` in Claude Code and sign in to `pyo`.

## MCP Registry entry

`mcp-registry/server.json` lists Pyo Cloud's MCP server in the official MCP Registry as `io.github.upsetdev/pyo`. It follows the `2025-12-11` schema. Bump `version` for each publish, since the registry rejects a version it already has.

To publish, an owner of the `upsetdev` GitHub organization runs [`mcp-publisher`](https://modelcontextprotocol.io/registry/quickstart) from `mcp-registry/`:

```
mcp-publisher login github --token <token with read:org>
mcp-publisher publish
```

`mcp-publisher login github` without a token can't publish to an organization namespace. A GitHub Actions workflow with OIDC (`mcp-publisher login github-oidc`) also works.

## Cursor and VS Code

The dashboard's MCP page has "Add to Cursor" and "Add to VS Code" links. They fill in your Pyo's own address.
