CREATE TABLE workspace_launch (
    command_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL UNIQUE,
    intent TEXT NOT NULL,
    project TEXT REFERENCES project(id) ON DELETE SET NULL,
    path TEXT NOT NULL,
    branch TEXT NOT NULL
) STRICT;
PRAGMA user_version=46;
