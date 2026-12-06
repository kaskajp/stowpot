ALTER TABLE items ADD COLUMN archived_at timestamptz;
CREATE INDEX archived_items_idx ON items (workspace_id, id) WHERE archived_at IS NOT NULL;

ALTER TABLE workspaces ADD COLUMN trash_retention_days integer NOT NULL DEFAULT 30
    CHECK (trash_retention_days BETWEEN 0 AND 90000000);

ALTER TABLE assets
    ADD COLUMN trashed_at timestamptz,
    ADD COLUMN purge_at timestamptz,
    ADD COLUMN purge_started_at timestamptz,
    ADD COLUMN purge_claim_id uuid,
    ADD COLUMN purge_lease_until timestamptz,
    ADD COLUMN purge_retry_at timestamptz,
    ADD CONSTRAINT asset_trash_dates_check CHECK ((trashed_at IS NULL) = (purge_at IS NULL)),
    ADD CONSTRAINT asset_purge_claim_check CHECK ((purge_claim_id IS NULL) = (purge_lease_until IS NULL)),
    ADD CONSTRAINT asset_purge_state_check CHECK (purge_started_at IS NULL OR trashed_at IS NOT NULL);

CREATE INDEX asset_trash_idx ON assets (workspace_id, id) WHERE trashed_at IS NOT NULL;
CREATE INDEX asset_purge_queue_idx ON assets (purge_at, id) WHERE purge_at IS NOT NULL;

ALTER TABLE asset_thumbnails DROP CONSTRAINT asset_thumbnails_workspace_id_asset_id_fkey,
    ADD FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id) ON DELETE CASCADE;
ALTER TABLE asset_extractions DROP CONSTRAINT asset_extractions_workspace_id_asset_id_fkey,
    ADD FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id) ON DELETE CASCADE;
ALTER TABLE asset_ocr DROP CONSTRAINT asset_ocr_workspace_id_asset_id_fkey,
    ADD FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id) ON DELETE CASCADE;
ALTER TABLE asset_audio DROP CONSTRAINT asset_audio_workspace_id_asset_id_fkey,
    ADD FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id) ON DELETE CASCADE;
ALTER TABLE asset_video DROP CONSTRAINT asset_video_workspace_id_asset_id_fkey,
    ADD FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id) ON DELETE CASCADE;
ALTER TABLE asset_video_variants DROP CONSTRAINT asset_video_variants_workspace_id_asset_id_fkey,
    ADD FOREIGN KEY (workspace_id, asset_id) REFERENCES asset_video (workspace_id, asset_id) ON DELETE CASCADE;

CREATE TABLE audit_events (
    workspace_id uuid NOT NULL REFERENCES workspaces (id),
    id uuid NOT NULL,
    actor_id uuid,
    action text NOT NULL,
    target_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, id),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES users (workspace_id, id)
);
