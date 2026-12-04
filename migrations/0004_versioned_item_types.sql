CREATE TABLE content_type_versions (
    workspace_id uuid NOT NULL,
    content_type_id uuid NOT NULL,
    version integer NOT NULL CHECK (version > 0),
    name text NOT NULL,
    fields jsonb NOT NULL,
    PRIMARY KEY (workspace_id, content_type_id, version),
    FOREIGN KEY (workspace_id, content_type_id) REFERENCES content_types (workspace_id, id)
);

INSERT INTO content_type_versions (workspace_id, content_type_id, version, name, fields)
SELECT workspace_id, id, version, name, fields
FROM content_types;

ALTER TABLE content_types
    DROP COLUMN fields,
    ADD CONSTRAINT content_types_current_version_fkey
        FOREIGN KEY (workspace_id, id, version)
        REFERENCES content_type_versions (workspace_id, content_type_id, version)
        DEFERRABLE INITIALLY DEFERRED;

ALTER TABLE item_revisions
    ADD COLUMN content_type_id uuid,
    ADD COLUMN content_type_version integer,
    ADD CONSTRAINT item_revision_type_pair
        CHECK ((content_type_id IS NULL) = (content_type_version IS NULL)),
    ADD CONSTRAINT item_revision_type_version_fkey
        FOREIGN KEY (workspace_id, content_type_id, content_type_version)
        REFERENCES content_type_versions (workspace_id, content_type_id, version);

CREATE INDEX item_revision_content_type_idx
    ON item_revisions (workspace_id, content_type_id, item_id, revision)
    WHERE content_type_id IS NOT NULL;

CREATE TABLE item_revision_references (
    workspace_id uuid NOT NULL,
    item_id uuid NOT NULL,
    revision integer NOT NULL,
    field_key text NOT NULL,
    target_item_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, item_id, revision, field_key),
    FOREIGN KEY (workspace_id, item_id, revision)
        REFERENCES item_revisions (workspace_id, item_id, revision),
    FOREIGN KEY (workspace_id, target_item_id) REFERENCES items (workspace_id, id)
);

CREATE INDEX item_revision_references_target_idx
    ON item_revision_references (workspace_id, target_item_id);
