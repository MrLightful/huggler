ALTER TABLE turn_effect ADD COLUMN compact INTEGER NOT NULL DEFAULT 0 CHECK (compact IN (0, 1));

PRAGMA user_version=52;
