CREATE TABLE content_types (
    workspace_id uuid NOT NULL REFERENCES workspaces (id),
    id uuid NOT NULL,
    name text NOT NULL,
    version integer NOT NULL DEFAULT 1 CHECK (version > 0),
    fields jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, id)
);

CREATE UNIQUE INDEX content_types_name_idx ON content_types (workspace_id, lower(name));
