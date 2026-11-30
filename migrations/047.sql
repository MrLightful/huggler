ALTER TABLE allocated_workspace ADD COLUMN launch_until INTEGER;
-- Give unattached legacy allocations the same grace period on first upgrade.
UPDATE allocated_workspace SET launch_until=unixepoch()+900
WHERE NOT EXISTS (
    SELECT 1 FROM thread t JOIN project p ON p.id=t.project
    WHERE t.project=allocated_workspace.project
       OR t.worktree_path=(SELECT root FROM project WHERE id=allocated_workspace.project)
       OR p.root=(SELECT root FROM project WHERE id=allocated_workspace.project)
);

CREATE TRIGGER attach_allocated_workspace AFTER INSERT ON thread BEGIN
    UPDATE allocated_workspace SET launch_until=NULL
    WHERE project=NEW.project OR project IN (SELECT id FROM project WHERE root=NEW.worktree_path);
END;
CREATE TRIGGER move_to_allocated_workspace AFTER UPDATE OF project,worktree_path ON thread BEGIN
    UPDATE allocated_workspace SET launch_until=NULL
    WHERE project=NEW.project OR project IN (SELECT id FROM project WHERE root=NEW.worktree_path);
END;

CREATE TABLE build_cache (
    path TEXT PRIMARY KEY,
    checkout TEXT,
    external INTEGER NOT NULL,
    used_at INTEGER NOT NULL CHECK(used_at>=0)
) STRICT;
CREATE UNIQUE INDEX external_build_cache ON build_cache(checkout) WHERE external=1;
CREATE TABLE build_cache_policy (
    id INTEGER PRIMARY KEY CHECK(id=1),
    budget_bytes INTEGER NOT NULL CHECK(budget_bytes>=0)
) STRICT;

PRAGMA user_version=47;
