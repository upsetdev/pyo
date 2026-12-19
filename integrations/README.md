# Integrations

Files that connect AI assistants to Pyo's MCP server. The server is at `<your Pyo>/api/mcp`. Assistants sign in with OAuth in the browser, so no config holds a token.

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

The plugin connects to the Pyo in `PYO_URL`. Set it before you start Claude Code. It's the same variable the `pyo` CLI reads.

```
export PYO_URL=https://pyo.example.com
```

Then run `/mcp` in Claude Code and sign in to `pyo`.

## Cursor and VS Code

The dashboard's MCP page has "Add to Cursor" and "Add to VS Code" links. They fill in your Pyo's own address.
