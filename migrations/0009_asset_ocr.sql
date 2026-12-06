CREATE TABLE asset_ocr (
    workspace_id uuid NOT NULL,
    asset_id uuid NOT NULL,
    status stowpot_extraction_status NOT NULL DEFAULT 'pending',
    failure stowpot_extraction_failure,
    recognized_text text NOT NULL DEFAULT '',
    pages_processed integer NOT NULL DEFAULT 0 CHECK (pages_processed >= 0),
    truncated boolean NOT NULL DEFAULT false,
    search_document tsvector,
    claim_id uuid,
    lease_until timestamptz,
    available_at timestamptz NOT NULL DEFAULT now(),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    PRIMARY KEY (workspace_id, asset_id),
    FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id),
    CHECK ((claim_id IS NULL) = (lease_until IS NULL)),
    CHECK ((status = 'ready') = (search_document IS NOT NULL)),
    CHECK (status <> 'ready' OR failure IS NULL)
);

CREATE INDEX ocr_queue_idx ON asset_ocr (available_at, asset_id) WHERE status = 'pending';
CREATE INDEX ocr_search_idx ON asset_ocr USING gin (search_document)
    WHERE status = 'ready' AND search_document <> ''::tsvector;

INSERT INTO asset_ocr (workspace_id, asset_id)
SELECT workspace_id, id FROM assets WHERE status = 'ready';
