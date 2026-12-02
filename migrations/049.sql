CREATE TABLE thread_rename_receipt (
    thread_id TEXT NOT NULL REFERENCES thread(id) ON DELETE CASCADE,
    request_key TEXT NOT NULL,
    expected_revision INTEGER NOT NULL,
    title TEXT NOT NULL,
    resulting_revision INTEGER NOT NULL,
    PRIMARY KEY(thread_id, request_key)
) STRICT;

PRAGMA user_version=49;
