-- A null stop hold leaves the run on the normal interruption path. A
-- non-null value records whether Resume arrived before the stop settled.
ALTER TABLE turn_effect ADD COLUMN stop_hold INTEGER;
-- On retry, rebuild any portable history that was part of the original input.
ALTER TABLE turn_effect ADD COLUMN retry_inline_context INTEGER NOT NULL DEFAULT 0;
ALTER TABLE turn_effect ADD COLUMN submitted_app_context TEXT;

PRAGMA user_version=45;
