ALTER TABLE assets
    ADD COLUMN series_id uuid,
    ADD COLUMN version integer NOT NULL DEFAULT 1 CHECK (version > 0),
    ADD COLUMN is_current boolean NOT NULL DEFAULT true;

UPDATE assets SET series_id = id;
ALTER TABLE assets ALTER COLUMN series_id SET NOT NULL;
ALTER TABLE assets ADD UNIQUE (workspace_id, series_id, version);
CREATE UNIQUE INDEX asset_series_current_idx ON assets (workspace_id, series_id) WHERE is_current;
