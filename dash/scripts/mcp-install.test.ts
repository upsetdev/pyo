// One-click MCP install links for Cursor and VS Code.
// bun test scripts/mcp-install.test.ts
import { expect, test } from "bun:test";
import { cursorInstallLink, vscodeInstallLink } from "../src/lib/pyo/mcpInstall";

const url = "https://pyo.example.com/api/mcp";

test("cursor link carries the server url as base64 json", () => {
  const link = new URL(cursorInstallLink(url));
  expect(link.protocol).toBe("cursor:");
  expect(link.host).toBe("anysphere.cursor-deeplink");
  expect(link.pathname).toBe("/mcp/install");
  expect(link.searchParams.get("name")).toBe("pyo");
  const config = JSON.parse(atob(link.searchParams.get("config")!));
  expect(config).toEqual({ url });
});

test("cursor config survives base64 characters that need escaping", () => {
  // "?>" puts a "/" in the base64, which must be escaped in the query.
  const odd = "https://pyo.example.com/api/mcp?>?>";
  const raw = cursorInstallLink(odd).split("config=")[1];
  expect(raw).not.toMatch(/[+/=]/);
  const link = new URL(cursorInstallLink(odd));
  expect(JSON.parse(atob(link.searchParams.get("config")!))).toEqual({ url: odd });
});

test("vs code link carries the server entry with its name", () => {
  const link = vscodeInstallLink(url);
  expect(link.startsWith("vscode:mcp/install?")).toBe(true);
  const entry = JSON.parse(decodeURIComponent(link.slice("vscode:mcp/install?".length)));
  expect(entry).toEqual({ name: "pyo", type: "http", url });
});
