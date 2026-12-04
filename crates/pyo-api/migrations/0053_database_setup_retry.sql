-- Retry setup (databases.rs `retry_setup`): a new value starts a failed
-- setup over. The Database object's spec.setupRetry. Empty: never retried.
ALTER TABLE pyo.databases ADD COLUMN setup_retry text NOT NULL DEFAULT '';
