-- Overture library schema, version 2: measured loudness for volume normalization.

ALTER TABLE tracks ADD COLUMN loudness REAL;
ALTER TABLE tracks ADD COLUMN peak REAL;

PRAGMA user_version = 2;
