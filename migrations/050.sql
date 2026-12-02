-- Attached checkouts have their lifecycle managed by Git or an allocation.
ALTER TABLE worktree ADD COLUMN attachment_only INTEGER NOT NULL DEFAULT 0
    CHECK (attachment_only IN (0, 1));

CREATE TABLE agent_workspace_launch (
    caller_thread TEXT NOT NULL REFERENCES thread(id) ON DELETE CASCADE,
    request_key TEXT NOT NULL,
    intent TEXT NOT NULL,
    command_id TEXT NOT NULL UNIQUE,
    thread_id TEXT NOT NULL UNIQUE,
    plan TEXT NOT NULL,
    PRIMARY KEY(caller_thread, request_key)
) STRICT;

PRAGMA user_version=50;
