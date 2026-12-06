ALTER TYPE stowpot_asset_status ADD VALUE 'ready';
ALTER TYPE stowpot_asset_status ADD VALUE 'rejected';
ALTER TYPE stowpot_asset_status ADD VALUE 'scan_failed';

CREATE TYPE stowpot_scan_failure AS ENUM (
    'scanner_unavailable',
    'timed_out',
    'invalid_response',
    'storage_read_failed',
    'size_mismatch',
    'scan_limit'
);

ALTER TABLE assets
    ADD COLUMN scan_claim_id uuid,
    ADD COLUMN scan_lease_until timestamptz,
    ADD COLUMN scan_after timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN scan_attempts integer NOT NULL DEFAULT 0 CHECK (scan_attempts >= 0),
    ADD COLUMN scan_failure stowpot_scan_failure,
    ADD COLUMN sha256 bytea CHECK (sha256 IS NULL OR octet_length(sha256) = 32),
    ADD CONSTRAINT assets_scan_lease_pair CHECK ((scan_claim_id IS NULL) = (scan_lease_until IS NULL)),
    ADD CONSTRAINT assets_ready_digest CHECK (status::text <> 'ready' OR sha256 IS NOT NULL);

CREATE INDEX assets_scan_queue_idx ON assets (scan_after, id) WHERE status = 'quarantined';
