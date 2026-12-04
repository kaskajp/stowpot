CREATE TYPE stowpot_asset_status AS ENUM ('uploading', 'quarantined');

CREATE TABLE assets (
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    item_id uuid NOT NULL,
    storage_location text NOT NULL,
    filename text NOT NULL,
    size_bytes bigint NOT NULL CHECK (size_bytes >= 0),
    uploaded_bytes bigint NOT NULL DEFAULT 0,
    status stowpot_asset_status NOT NULL DEFAULT 'uploading',
    creation_key text,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, id),
    UNIQUE (workspace_id, item_id, creation_key),
    FOREIGN KEY (workspace_id, item_id) REFERENCES items (workspace_id, id),
    CHECK (uploaded_bytes >= 0 AND uploaded_bytes <= size_bytes),
    CHECK (status <> 'quarantined' OR uploaded_bytes = size_bytes)
);

CREATE INDEX assets_item_page_idx ON assets (workspace_id, item_id, id);
