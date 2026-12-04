// Pyo Gateway's TLS on a service's domain: TLS 1.2 and 1.3, HTTP/2, and
// a client that offers only the post-quantum hybrid X25519MLKEM768
// (feat/gateway-hardening: before it, Envoy offered X25519 and P-256
// only, and such a client couldn't connect).

import { check, equal } from "../../lib/expect";
import { ECHO_IMAGE, deployCompose, waitLive } from "../../lib/deploy";
import { handshake, httpVersion, opensslVersion } from "../../lib/http";
import type { Test } from "../../lib/types";

export default {
  name: "TLS versions, HTTP/2 and post-quantum key exchange",
  needs: { pyo: true, commands: ["openssl", "curl"] },
  tags: ["network", "tls", "gateway"],
  async run(ctx) {
    const pyo = ctx.pyo;
    const name = ctx.name("tls");
    const host = pyo.nipHost(name);
    const address = pyo.machine.address;
    const project = await ctx.step("deploy a service with a domain", () =>
      deployCompose(ctx, name, `services:\n  web:\n    image: ${ECHO_IMAGE}\n    ports: ["80"]\n`, { web: host }),
    );
    await ctx.step("the domain answers over HTTPS", () => waitLive(ctx, project!, host));

    await ctx.step("TLS 1.3", async () => {
      const h = await handshake(host, address, { tls: "1.3" });
      check(h.ok, `No TLS 1.3 handshake: ${last(h.output)}`);
      equal(h.protocol, "TLSv1.3", "protocol");
    });
    await ctx.step("TLS 1.2", async () => {
      const h = await handshake(host, address, { tls: "1.2" });
      check(h.ok, `No TLS 1.2 handshake: ${last(h.output)}`);
      equal(h.protocol, "TLSv1.2", "protocol");
    });
    await ctx.step("HTTP/2", async () => {
      equal(await httpVersion(`https://${host}/`, pyo.insecureTls), "2", "HTTP version curl used");
    });
    const [major, minor] = await opensslVersion();
    await ctx.step(
      "X25519MLKEM768 offered alone",
      async () => {
        const h = await handshake(host, address, { groups: "X25519MLKEM768" });
        check(h.ok, `No handshake with X25519MLKEM768 alone: ${last(h.output)}`);
        equal(h.group, "X25519MLKEM768", "negotiated group");
      },
      {
        feature: "gateway-hardening",
        skipIf: major > 3 || (major === 3 && minor >= 5) ? null : `needs OpenSSL 3.5 or newer on this host (it has ${major}.${minor})`,
      },
    );
  },
} satisfies Test;

function last(output: string): string {
  return output.trim().split("\n").slice(-2).join(" ");
}
