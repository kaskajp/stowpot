CREATE TYPE stowpot_audio_status AS ENUM ('pending', 'ready', 'unsupported', 'failed');
CREATE TYPE stowpot_audio_failure AS ENUM (
    'invalid_media', 'input_limit', 'output_limit',
    'storage_unavailable', 'processor_unavailable', 'timed_out'
);

CREATE TABLE asset_audio (
    workspace_id uuid NOT NULL,
    asset_id uuid NOT NULL,
    status stowpot_audio_status NOT NULL DEFAULT 'pending',
    failure stowpot_audio_failure,
    rendition_id uuid UNIQUE,
    channels integer CHECK (channels IN (1, 2)),
    duration_ms bigint CHECK (duration_ms BETWEEN 1 AND 14400000),
    size_bytes bigint CHECK (size_bytes BETWEEN 1 AND 268435456),
    claim_id uuid,
    lease_until timestamptz,
    available_at timestamptz NOT NULL DEFAULT now(),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    PRIMARY KEY (workspace_id, asset_id),
    FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id),
    CHECK ((claim_id IS NULL) = (lease_until IS NULL)),
    CHECK ((status = 'ready') = (rendition_id IS NOT NULL)),
    CHECK ((status = 'ready') = (channels IS NOT NULL)),
    CHECK ((status = 'ready') = (duration_ms IS NOT NULL)),
    CHECK ((status = 'ready') = (size_bytes IS NOT NULL)),
    CHECK (status <> 'ready' OR failure IS NULL)
);

CREATE INDEX audio_queue_idx ON asset_audio (available_at, asset_id) WHERE status = 'pending';

INSERT INTO asset_audio (workspace_id, asset_id)
SELECT workspace_id, id FROM assets WHERE status = 'ready';
