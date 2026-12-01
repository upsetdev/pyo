// One-click install links for MCP clients, pointing at this Pyo's /api/mcp.
// Cursor: https://cursor.com/docs/context/mcp/install-links
// VS Code: https://code.visualstudio.com/api/extension-guides/ai/mcp

function base64(text: string) {
  let bin = "";
  for (const b of new TextEncoder().encode(text)) bin += String.fromCharCode(b);
  return btoa(bin);
}

/** Cursor deep link. `config` is the base64 server entry, URL-encoded. */
export function cursorInstallLink(url: string, name = "pyo") {
  const config = base64(JSON.stringify({ url }));
  return `cursor://anysphere.cursor-deeplink/mcp/install?name=${encodeURIComponent(name)}&config=${encodeURIComponent(config)}`;
}

/** VS Code link. The query is the URL-encoded server entry with its name. */
export function vscodeInstallLink(url: string, name = "pyo") {
  return `vscode:mcp/install?${encodeURIComponent(JSON.stringify({ name, type: "http", url }))}`;
}
