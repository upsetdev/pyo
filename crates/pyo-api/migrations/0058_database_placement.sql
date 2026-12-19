-- Keep the saved rule separate from the servers on the running workloads.
-- Editing a rule must not move instances or strand their local disks.
ALTER TABLE pyo.databases ADD COLUMN scheduling jsonb NOT NULL DEFAULT '{}';
