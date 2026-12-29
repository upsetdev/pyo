-- Traffic splits (splits.rs): a new version next to a service's current
-- one, which a share of its visitors get. It's a copy of the service, as a
-- preview's is (`preview_of`), with its split here: {"percent", "state",
-- "startedAt", "versionSince", "deployment", "command", "commit", "head",
-- "error"}. NULL on every other service.
ALTER TABLE pyo.services ADD COLUMN split jsonb;
-- At most one per service: starting one locks the service's row.
CREATE INDEX services_split_idx ON pyo.services (preview_of)
  WHERE split IS NOT NULL AND NOT deleting;

-- Commits a stopped split tried: deploy on push doesn't give them to
-- everyone after all.
ALTER TABLE pyo.services ADD COLUMN skip_commits text[] NOT NULL DEFAULT '{}';
