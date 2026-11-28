-- The path only this tunnel's connector answers (docs/cloudflare-tunnel.md,
-- "Promote once the edge follows", 2026-11-29). Pyo asks Cloudflare's edge
-- for it before a domain goes only through the tunnel, and before a domain
-- moved back leaves it. Each tunnel has its own, so another tunnel (another
-- Pyo's among them) never answers it.
ALTER TABLE pyo.cluster_tunnels
    ADD COLUMN probe_nonce text NOT NULL DEFAULT replace(gen_random_uuid()::text, '-', '');
