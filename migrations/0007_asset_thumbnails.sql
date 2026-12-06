CREATE TYPE stowpot_thumbnail_status AS ENUM ('pending', 'ready', 'unsupported', 'failed');
CREATE TYPE stowpot_thumbnail_failure AS ENUM (
    'invalid_image',
    'source_limit',
    'storage_unavailable',
    'processor_unavailable',
    'processor_failed',
    'timed_out'
);

CREATE TABLE asset_thumbnails (
    workspace_id uuid NOT NULL,
    asset_id uuid NOT NULL,
    status stowpot_thumbnail_status NOT NULL DEFAULT 'pending',
    failure stowpot_thumbnail_failure,
    width integer,
    height integer,
    size_bytes bigint,
    claim_id uuid,
    lease_until timestamptz,
    available_at timestamptz NOT NULL DEFAULT now(),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    PRIMARY KEY (workspace_id, asset_id),
    FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id),
    CHECK ((claim_id IS NULL) = (lease_until IS NULL)),
    CHECK (width IS NULL OR width BETWEEN 1 AND 512),
    CHECK (height IS NULL OR height BETWEEN 1 AND 512),
    CHECK (size_bytes IS NULL OR size_bytes BETWEEN 1 AND 1048576),
    CHECK ((status = 'ready') = (width IS NOT NULL)),
    CHECK ((status = 'ready') = (height IS NOT NULL)),
    CHECK ((status = 'ready') = (size_bytes IS NOT NULL)),
    CHECK (status <> 'ready' OR failure IS NULL)
);

CREATE INDEX thumbnail_queue_idx ON asset_thumbnails (available_at, asset_id) WHERE status = 'pending';

INSERT INTO asset_thumbnails (workspace_id, asset_id)
SELECT workspace_id, id FROM assets WHERE status = 'ready';
