ALTER TABLE workspaces ADD COLUMN is_default boolean NOT NULL DEFAULT true;
CREATE UNIQUE INDEX workspaces_default_idx ON workspaces (is_default) WHERE is_default;
DROP INDEX workspaces_single_cms_idx;

CREATE TABLE personal_accounts (
    issuer text NOT NULL,
    client_id text NOT NULL,
    subject text NOT NULL,
    workspace_id uuid NOT NULL UNIQUE,
    user_id uuid NOT NULL UNIQUE,
    quota_bytes bigint CHECK (quota_bytes > 0),
    reserved_bytes numeric NOT NULL DEFAULT 0 CHECK (reserved_bytes >= 0),
    deletion_requested_at timestamptz,
    PRIMARY KEY (issuer, client_id, subject),
    FOREIGN KEY (workspace_id, user_id) REFERENCES users (workspace_id, id)
);

CREATE TABLE sign_in_nonces (
    digest bytea PRIMARY KEY,
    expires_at timestamptz NOT NULL
);
CREATE INDEX sign_in_nonces_expiry_idx ON sign_in_nonces (expires_at);

CREATE TABLE personal_sessions (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES personal_accounts (user_id) ON DELETE CASCADE,
    access_digest bytea NOT NULL UNIQUE,
    refresh_digest bytea NOT NULL UNIQUE,
    expires_at timestamptz NOT NULL,
    refresh_until timestamptz NOT NULL
);
CREATE INDEX personal_sessions_user_idx ON personal_sessions (user_id);
CREATE INDEX personal_sessions_expiry_idx ON personal_sessions (refresh_until);

-- AFTER INSERT counts only successful reservations, including revisions but excluding idempotent retries.
CREATE FUNCTION reserve_personal_storage() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    account personal_accounts%ROWTYPE;
BEGIN
    IF TG_OP = 'DELETE' THEN
        UPDATE personal_accounts SET reserved_bytes = reserved_bytes - OLD.size_bytes
        WHERE workspace_id = OLD.workspace_id;
        RETURN NULL;
    END IF;
    UPDATE personal_accounts SET reserved_bytes = reserved_bytes + NEW.size_bytes
    WHERE workspace_id = NEW.workspace_id RETURNING * INTO account;
    IF account.deletion_requested_at IS NOT NULL OR account.reserved_bytes > account.quota_bytes THEN
        RAISE EXCEPTION 'workspace storage unavailable' USING ERRCODE = 'SP507';
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER reserve_personal_storage AFTER INSERT OR DELETE ON assets
FOR EACH ROW EXECUTE FUNCTION reserve_personal_storage();

CREATE INDEX personal_accounts_purge_idx ON personal_accounts (deletion_requested_at)
    WHERE deletion_requested_at IS NOT NULL;

-- Wait for the file worker to remove all originals and derivatives before erasing their workspace.
CREATE FUNCTION purge_personal_account() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target uuid;
BEGIN
    SELECT a.workspace_id INTO target FROM personal_accounts a
    JOIN workspaces w ON w.id = a.workspace_id AND NOT w.is_default
    WHERE a.deletion_requested_at IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM assets WHERE workspace_id = a.workspace_id)
    ORDER BY a.deletion_requested_at LIMIT 1 FOR UPDATE OF a, w SKIP LOCKED;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    DELETE FROM import_sessions WHERE workspace_id = target;
    DELETE FROM item_revision_references WHERE workspace_id = target;
    DELETE FROM item_revisions WHERE workspace_id = target;
    DELETE FROM items WHERE workspace_id = target;
    DELETE FROM content_type_versions WHERE workspace_id = target;
    DELETE FROM content_types WHERE workspace_id = target;
    DELETE FROM item_search_documents WHERE workspace_id = target;
    DELETE FROM worker_completion_metrics WHERE workspace_id = target;
    DELETE FROM audit_events WHERE workspace_id = target;
    DELETE FROM api_tokens WHERE workspace_id = target;
    DELETE FROM oauth_invitations WHERE workspace_id = target;
    DELETE FROM personal_accounts WHERE workspace_id = target;
    DELETE FROM users WHERE workspace_id = target;
    DELETE FROM workspaces WHERE id = target;
    RETURN true;
END;
$$;
