CREATE TYPE stowpot_extraction_status AS ENUM ('pending', 'ready', 'unsupported', 'failed');
CREATE TYPE stowpot_extraction_format AS ENUM ('image', 'text', 'pdf', 'docx');
CREATE TYPE stowpot_extraction_failure AS ENUM (
    'invalid_document',
    'input_limit',
    'output_limit',
    'storage_unavailable',
    'processor_unavailable',
    'timed_out'
);

CREATE TABLE asset_extractions (
    workspace_id uuid NOT NULL,
    asset_id uuid NOT NULL,
    status stowpot_extraction_status NOT NULL DEFAULT 'pending',
    format stowpot_extraction_format,
    failure stowpot_extraction_failure,
    metadata jsonb NOT NULL DEFAULT '{}',
    extracted_text text NOT NULL DEFAULT '',
    truncated boolean NOT NULL DEFAULT false,
    search_document tsvector,
    claim_id uuid,
    lease_until timestamptz,
    available_at timestamptz NOT NULL DEFAULT now(),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    PRIMARY KEY (workspace_id, asset_id),
    FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id),
    CHECK ((claim_id IS NULL) = (lease_until IS NULL)),
    CHECK ((status = 'ready') = (format IS NOT NULL)),
    CHECK ((status = 'ready') = (search_document IS NOT NULL)),
    CHECK (status <> 'ready' OR failure IS NULL),
    CHECK (jsonb_typeof(metadata) = 'object')
);

CREATE INDEX extraction_queue_idx ON asset_extractions (available_at, asset_id) WHERE status = 'pending';
CREATE INDEX extraction_search_idx ON asset_extractions USING gin (search_document) WHERE status = 'ready';

ALTER TABLE assets ADD COLUMN filename_document tsvector GENERATED ALWAYS AS (
    to_tsvector('simple', filename) || to_tsvector('simple', translate(filename, '._-', '   '))
) STORED;
CREATE INDEX assets_filename_idx ON assets USING gin (filename_document) WHERE status = 'ready';

INSERT INTO asset_extractions (workspace_id, asset_id)
SELECT workspace_id, id FROM assets WHERE status = 'ready';
