CREATE TABLE agent_project_access (
    run_id TEXT NOT NULL REFERENCES run(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    can_launch INTEGER NOT NULL CHECK (can_launch IN (0, 1)),
    base_ref TEXT,
    start_from_origin INTEGER NOT NULL CHECK (start_from_origin IN (0, 1)),
    PRIMARY KEY (run_id, project_id)
) STRICT;

ALTER TABLE agent_workspace_launch ADD COLUMN follow_revoked INTEGER NOT NULL DEFAULT 0
    CHECK (follow_revoked IN (0, 1));

PRAGMA user_version=51;
