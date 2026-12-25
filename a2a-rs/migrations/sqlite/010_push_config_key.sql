-- A push config's id is its own within its task.
--
-- The id was the whole key, and clients choose it. Two that both called theirs
-- `main` shared one row, so the second set took over the first one's, which was
-- never called again.
--
-- SQLite cannot change a primary key, so the table is copied. Run only while
-- the old key is there: see `Dialect::push_config_key_probe`. A build from
-- before this keeps working on the result.

BEGIN IMMEDIATE;

CREATE TABLE push_notification_configs_by_task (
    id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    url TEXT NOT NULL,
    token TEXT,
    authentication JSONB,
    created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT (datetime('now')),
    updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (task_id, id),
    FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
);

-- One whose task is gone, which a connection that did not enforce foreign keys
-- could leave, would fail the copy and with it the startup.
INSERT INTO push_notification_configs_by_task
    (id, task_id, url, token, authentication, created_at, updated_at)
SELECT id, task_id, url, token, authentication, created_at, updated_at
FROM push_notification_configs
WHERE task_id IN (SELECT id FROM tasks);

-- Its index and trigger go with it, so they are made again.
DROP TABLE push_notification_configs;
ALTER TABLE push_notification_configs_by_task RENAME TO push_notification_configs;

CREATE INDEX idx_push_configs_task_id ON push_notification_configs(task_id);

CREATE TRIGGER update_push_configs_updated_at
    AFTER UPDATE ON push_notification_configs
    FOR EACH ROW
BEGIN
    UPDATE push_notification_configs SET updated_at = datetime('now')
    WHERE task_id = NEW.task_id AND id = NEW.id;
END;

COMMIT;
