-- Pyo Storage (storage.rs): each cluster's one-time move of its static
-- sites' files from the old store beside pyo-static into Pyo Storage.
-- '' not started, then copying, copied, finishing (the last pass before
-- the old store goes), moved; or failed (the old store stays in use).
CREATE TABLE pyo.cluster_storage (
  cluster_id  text PRIMARY KEY REFERENCES pyo.clusters (id) ON DELETE CASCADE,
  sites_move  text NOT NULL DEFAULT '' CHECK (sites_move IN ('', 'copying', 'copied', 'finishing', 'moved', 'failed')),
  -- The MoveSiteFiles command it waits for.
  command_id  text,
  -- Why it failed, in plain words.
  message     text NOT NULL DEFAULT '',
  -- New folders go to Pyo Storage from then on.
  sites_at    timestamptz,
  copied_at   timestamptz,
  moved_at    timestamptz,
  updated_at  timestamptz NOT NULL DEFAULT now()
);
