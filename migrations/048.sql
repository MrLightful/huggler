CREATE TABLE archive_request (
    path TEXT PRIMARY KEY,
    merged_tip TEXT
) STRICT;

CREATE TABLE archived_checkout (
    path TEXT PRIMARY KEY,
    common_dir TEXT NOT NULL,
    commit_id TEXT NOT NULL,
    git_ref TEXT NOT NULL UNIQUE,
    branch TEXT
) STRICT;

PRAGMA user_version=48;
