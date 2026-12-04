CREATE TABLE workspaces (
    id uuid PRIMARY KEY,
    name text NOT NULL
);

CREATE TABLE api_tokens (
    id uuid PRIMARY KEY,
    workspace_id uuid NOT NULL REFERENCES workspaces (id),
    digest bytea NOT NULL UNIQUE,
    can_write boolean NOT NULL,
    revoked_at timestamptz
);

CREATE TABLE items (
    workspace_id uuid NOT NULL REFERENCES workspaces (id),
    id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    current_revision integer NOT NULL CHECK (current_revision > 0),
    creation_key text,
    PRIMARY KEY (workspace_id, id),
    UNIQUE (workspace_id, creation_key)
);

CREATE TABLE item_revisions (
    workspace_id uuid NOT NULL,
    item_id uuid NOT NULL,
    revision integer NOT NULL CHECK (revision > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    title text NOT NULL,
    content jsonb NOT NULL,
    tags text[] NOT NULL,
    search_document tsvector NOT NULL,
    PRIMARY KEY (workspace_id, item_id, revision),
    FOREIGN KEY (workspace_id, item_id) REFERENCES items (workspace_id, id)
);

ALTER TABLE items ADD CONSTRAINT items_current_revision_fkey
    FOREIGN KEY (workspace_id, id, current_revision)
    REFERENCES item_revisions (workspace_id, item_id, revision)
    DEFERRABLE INITIALLY DEFERRED;

CREATE INDEX item_revisions_search_idx ON item_revisions USING gin (search_document);
