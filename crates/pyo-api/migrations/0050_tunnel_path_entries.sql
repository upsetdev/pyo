-- A hostname moving to or from the Cloudflare Tunnel waits for every
-- service on it (docs/cloudflare-tunnel.md, "Paths of a hostname"): the
-- routes syncs of the services with paths of it (paths.rs), next to the
-- holder's own (routes_command).
ALTER TABLE pyo.dns_records ADD COLUMN path_commands text[] NOT NULL DEFAULT '{}';

