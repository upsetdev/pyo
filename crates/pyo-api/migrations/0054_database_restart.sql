-- Restart (databases.rs `restart`): a new value restarts the database.
-- The Database object's spec.restart. Empty: never restarted.
ALTER TABLE pyo.databases ADD COLUMN restart text NOT NULL DEFAULT '';
