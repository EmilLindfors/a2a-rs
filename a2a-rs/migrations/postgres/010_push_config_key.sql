-- A push config's id is its own within its task, PostgreSQL dialect.
--
-- The id was the whole key, and clients choose it. Two that both called theirs
-- `main` shared one row, so the second set took over the first one's, which was
-- never called again.
--
-- Run only while the old key is there: see `Dialect::push_config_key_probe`. A
-- build from before this reads and deletes configs as it did, but cannot set
-- one: its upsert names a unique index on `id`, and that is what has to go.

ALTER TABLE push_notification_configs
    DROP CONSTRAINT push_notification_configs_pkey,
    ADD CONSTRAINT push_notification_configs_pkey PRIMARY KEY (task_id, id);
