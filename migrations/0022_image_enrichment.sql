CREATE TYPE stowpot_image_enrichment_status AS ENUM ('pending', 'ready', 'failed', 'removed');
CREATE TYPE stowpot_image_enrichment_failure AS ENUM (
    'storage_unavailable', 'model_unavailable', 'model_not_local', 'invalid_output',
    'timed_out', 'interrupted'
);

CREATE TABLE asset_image_enrichment (
    workspace_id uuid NOT NULL,
    asset_id uuid NOT NULL,
    status stowpot_image_enrichment_status NOT NULL DEFAULT 'pending',
    failure stowpot_image_enrichment_failure,
    suggestions jsonb,
    model text,
    model_digest text,
    reviewed boolean NOT NULL DEFAULT false,
    claim_id uuid,
    lease_until timestamptz,
    available_at timestamptz NOT NULL DEFAULT now(),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    search_document tsvector GENERATED ALWAYS AS (
        jsonb_to_tsvector('simple'::regconfig, suggestions, '["string"]'::jsonb)
    ) STORED,
    PRIMARY KEY (workspace_id, asset_id),
    FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id) ON DELETE CASCADE,
    CHECK ((claim_id IS NULL) = (lease_until IS NULL)),
    CHECK (claim_id IS NULL OR status = 'pending'),
    CHECK ((status = 'ready') = (suggestions IS NOT NULL)),
    CHECK ((model IS NULL) = (model_digest IS NULL)),
    CHECK (status <> 'ready' OR (model IS NOT NULL AND failure IS NULL)),
    CHECK (status <> 'failed' OR failure IS NOT NULL),
    CHECK (NOT reviewed OR status = 'ready')
);

CREATE INDEX image_enrichment_queue_idx ON asset_image_enrichment (available_at, asset_id)
    WHERE status = 'pending';
CREATE UNIQUE INDEX image_enrichment_single_claim ON asset_image_enrichment ((true))
    WHERE claim_id IS NOT NULL;

CREATE FUNCTION queue_image_enrichment() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO asset_image_enrichment (workspace_id, asset_id)
    VALUES (NEW.workspace_id, NEW.asset_id)
    ON CONFLICT (workspace_id, asset_id) DO NOTHING;
    RETURN NULL;
END;
$$;

CREATE TRIGGER image_enrichment_queue
AFTER INSERT OR UPDATE OF status ON asset_thumbnails FOR EACH ROW
WHEN (NEW.status = 'ready') EXECUTE FUNCTION queue_image_enrichment();

INSERT INTO asset_image_enrichment (workspace_id, asset_id)
SELECT t.workspace_id, t.asset_id FROM asset_thumbnails t
JOIN assets a ON (a.workspace_id, a.id) = (t.workspace_id, t.asset_id)
WHERE t.status = 'ready' AND a.is_current;

ALTER TABLE item_search_documents DROP CONSTRAINT item_search_documents_source_check;
ALTER TABLE item_search_documents ADD CONSTRAINT item_search_documents_source_check
    CHECK (source IN ('item', 'filename', 'extraction', 'ocr', 'image_enrichment')) NOT VALID;

CREATE TRIGGER item_search_image_enrichment
AFTER INSERT OR UPDATE OF status, suggestions OR DELETE ON asset_image_enrichment
FOR EACH ROW EXECUTE FUNCTION sync_item_search_asset_text('image_enrichment');
