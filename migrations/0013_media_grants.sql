CREATE TYPE stowpot_media_grant_kind AS ENUM ('thumbnail', 'audio', 'video');

CREATE TABLE media_grants (
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    asset_id uuid NOT NULL,
    token_id uuid NOT NULL REFERENCES api_tokens (id),
    digest bytea NOT NULL UNIQUE CHECK (octet_length(digest) = 32),
    kind stowpot_media_grant_kind NOT NULL,
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    PRIMARY KEY (workspace_id, id),
    FOREIGN KEY (workspace_id, asset_id) REFERENCES assets (workspace_id, id) ON DELETE CASCADE
);
CREATE INDEX media_grants_asset_idx ON media_grants (workspace_id, asset_id);
