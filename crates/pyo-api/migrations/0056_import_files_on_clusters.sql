-- File imports into the cluster's Pyo Storage (database_imports.rs): the
-- cluster an upload's file goes to. NULL: Pyo's own store, as before.
ALTER TABLE pyo.database_import_uploads
  ADD COLUMN cluster_id text REFERENCES pyo.clusters (id) ON DELETE CASCADE;

-- A part of an upload on its way to a cluster's agent: the agent dials
-- back to /api/agent/v1/database-imports/transfers/<id> for its bytes, and
-- the replica holding the part (`relay`) gets the socket.
CREATE TABLE pyo.import_transfers (
  id         text PRIMARY KEY,
  cluster_id text NOT NULL REFERENCES pyo.clusters (id) ON DELETE CASCADE,
  upload_id  text NOT NULL,
  relay      text,
  created_at timestamptz NOT NULL DEFAULT now()
);
