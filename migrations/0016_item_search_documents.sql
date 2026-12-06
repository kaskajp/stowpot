CREATE TABLE item_search_documents (
    workspace_id uuid NOT NULL,
    item_id uuid NOT NULL,
    source text NOT NULL CHECK (source IN ('item', 'filename', 'extraction', 'ocr')),
    source_id uuid NOT NULL,
    revision integer,
    document tsvector NOT NULL,
    PRIMARY KEY (workspace_id, source, source_id),
    CHECK ((source = 'item') = (revision IS NOT NULL))
);

CREATE FUNCTION sync_item_search_revision() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        DELETE FROM item_search_documents
        WHERE (workspace_id, source, source_id) = (OLD.workspace_id, 'item', OLD.id);
        RETURN NULL;
    END IF;

    INSERT INTO item_search_documents (workspace_id, item_id, source, source_id, revision, document)
    SELECT i.workspace_id, i.id, 'item', i.id, r.revision, r.search_document
    FROM items i
    JOIN item_revisions r ON (r.workspace_id, r.item_id, r.revision) =
                             (i.workspace_id, i.id, i.current_revision)
    WHERE (i.workspace_id, i.id) = (NEW.workspace_id, NEW.id)
    ON CONFLICT (workspace_id, source, source_id) DO UPDATE
    SET revision = EXCLUDED.revision, document = EXCLUDED.document;
    RETURN NULL;
END;
$$;

-- An item can point to its next revision before inserting it in the same transaction.
CREATE CONSTRAINT TRIGGER item_search_revision
AFTER INSERT OR UPDATE OF current_revision OR DELETE ON items
DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION sync_item_search_revision();

CREATE FUNCTION sync_item_search_filename() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        DELETE FROM item_search_documents
        WHERE (workspace_id, source, source_id) = (OLD.workspace_id, 'filename', OLD.id);
        RETURN NULL;
    END IF;

    IF TG_OP = 'UPDATE' AND NEW.status = OLD.status AND NEW.filename = OLD.filename THEN
        RETURN NULL;
    END IF;

    IF NEW.status = 'ready' THEN
        INSERT INTO item_search_documents (workspace_id, item_id, source, source_id, document)
        VALUES (NEW.workspace_id, NEW.item_id, 'filename', NEW.id, NEW.filename_document)
        ON CONFLICT (workspace_id, source, source_id) DO UPDATE SET document = EXCLUDED.document;
    ELSIF TG_OP = 'UPDATE' AND OLD.status = 'ready' THEN
        DELETE FROM item_search_documents
        WHERE (workspace_id, source, source_id) = (NEW.workspace_id, 'filename', NEW.id);
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER item_search_filename
AFTER INSERT OR UPDATE OF status, filename OR DELETE ON assets
FOR EACH ROW EXECUTE FUNCTION sync_item_search_filename();

CREATE FUNCTION sync_item_search_asset_text() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    document_source text := TG_ARGV[0];
BEGIN
    IF TG_OP = 'DELETE' THEN
        DELETE FROM item_search_documents
        WHERE (workspace_id, source, source_id) = (OLD.workspace_id, document_source, OLD.asset_id);
        RETURN NULL;
    END IF;

    IF TG_OP = 'UPDATE' AND NEW.status = OLD.status AND NEW.search_document IS NOT DISTINCT FROM OLD.search_document THEN
        RETURN NULL;
    END IF;

    IF NEW.status = 'ready' AND (document_source <> 'ocr' OR NEW.search_document <> ''::tsvector) THEN
        INSERT INTO item_search_documents (workspace_id, item_id, source, source_id, document)
        SELECT a.workspace_id, a.item_id, document_source, a.id, NEW.search_document
        FROM assets a WHERE (a.workspace_id, a.id) = (NEW.workspace_id, NEW.asset_id)
        ON CONFLICT (workspace_id, source, source_id) DO UPDATE SET document = EXCLUDED.document;
    ELSIF TG_OP = 'UPDATE' AND OLD.status = 'ready' THEN
        DELETE FROM item_search_documents
        WHERE (workspace_id, source, source_id) = (NEW.workspace_id, document_source, NEW.asset_id);
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER item_search_extraction
AFTER INSERT OR UPDATE OF status, search_document OR DELETE ON asset_extractions
FOR EACH ROW EXECUTE FUNCTION sync_item_search_asset_text('extraction');

CREATE TRIGGER item_search_ocr
AFTER INSERT OR UPDATE OF status, search_document OR DELETE ON asset_ocr
FOR EACH ROW EXECUTE FUNCTION sync_item_search_asset_text('ocr');

INSERT INTO item_search_documents (workspace_id, item_id, source, source_id, revision, document)
SELECT i.workspace_id, i.id, 'item', i.id, r.revision, r.search_document
FROM items i
JOIN item_revisions r ON (r.workspace_id, r.item_id, r.revision) = (i.workspace_id, i.id, i.current_revision)
UNION ALL
SELECT workspace_id, item_id, 'filename', id, NULL, filename_document
FROM assets WHERE status = 'ready'
UNION ALL
SELECT a.workspace_id, a.item_id, 'extraction', a.id, NULL, e.search_document
FROM asset_extractions e
JOIN assets a ON (a.workspace_id, a.id) = (e.workspace_id, e.asset_id)
WHERE e.status = 'ready'
UNION ALL
SELECT a.workspace_id, a.item_id, 'ocr', a.id, NULL, o.search_document
FROM asset_ocr o
JOIN assets a ON (a.workspace_id, a.id) = (o.workspace_id, o.asset_id)
WHERE o.status = 'ready' AND o.search_document <> ''::tsvector;

CREATE INDEX item_search_documents_terms_idx ON item_search_documents USING gin (document);
CREATE INDEX item_search_documents_page_idx ON item_search_documents (workspace_id, item_id);
ANALYZE item_search_documents;

DROP INDEX item_revisions_search_idx, assets_filename_idx, extraction_search_idx, ocr_search_idx;
