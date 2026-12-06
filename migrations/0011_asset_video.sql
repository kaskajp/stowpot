ALTER TYPE stowpot_audio_status RENAME TO stowpot_media_status;
ALTER TYPE stowpot_audio_failure RENAME TO stowpot_media_failure;

CREATE TYPE stowpot_video_tier AS ENUM ('source', 'p720', 'p1080', 'p2160');

CREATE TABLE asset_video (
    workspace_id uuid NOT NULL,
    asset_id uuid NOT NULL,
    status stowpot_media_status NOT NULL DEFAULT 'pending',
    failure stowpot_media_failure,
    claim_id uuid,
    lease_until timestamptz,
    available_at timestamptz NOT NULL DEFAULT now(),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    PRIMARY KEY (workspace_id, asset_id),
    FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id),
    CHECK ((claim_id IS NULL) = (lease_until IS NULL)),
    CHECK (status <> 'ready' OR failure IS NULL)
);

CREATE INDEX video_queue_idx ON asset_video (available_at, asset_id) WHERE status = 'pending';

CREATE TABLE asset_video_variants (
    workspace_id uuid NOT NULL,
    asset_id uuid NOT NULL,
    id uuid NOT NULL UNIQUE,
    tier stowpot_video_tier NOT NULL,
    width integer NOT NULL CHECK (width BETWEEN 2 AND 3840 AND width % 2 = 0),
    height integer NOT NULL CHECK (height BETWEEN 2 AND 3840 AND height % 2 = 0),
    bandwidth_bps bigint NOT NULL CHECK (bandwidth_bps > 0),
    segment_count integer NOT NULL CHECK (segment_count BETWEEN 1 AND 460),
    PRIMARY KEY (workspace_id, asset_id, tier),
    FOREIGN KEY (workspace_id, asset_id) REFERENCES asset_video (workspace_id, asset_id)
);

INSERT INTO asset_video (workspace_id, asset_id)
SELECT workspace_id, id FROM assets WHERE status = 'ready';
