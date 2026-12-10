CREATE TABLE import_sessions (
    workspace_id uuid NOT NULL REFERENCES workspaces (id),
    id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, id)
);

CREATE TABLE import_files (
    workspace_id uuid NOT NULL,
    import_id uuid NOT NULL,
    path_hash bytea NOT NULL CHECK (octet_length(path_hash) = 32),
    relative_path text NOT NULL CHECK (octet_length(relative_path) BETWEEN 1 AND 4096),
    asset_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, import_id, path_hash),
    UNIQUE (workspace_id, import_id, asset_id),
    FOREIGN KEY (workspace_id, import_id) REFERENCES import_sessions (workspace_id, id)
        ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id)
        ON DELETE CASCADE
);

CREATE INDEX import_files_asset_idx ON import_files (workspace_id, asset_id);
