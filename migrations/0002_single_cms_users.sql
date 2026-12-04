DO $$
BEGIN
    IF (SELECT count(*) FROM workspaces) > 1 THEN
        RAISE EXCEPTION 'Stowpot now supports one CMS per database. Preserve each existing workspace in its own database before upgrading.';
    END IF;
END
$$;

CREATE UNIQUE INDEX workspaces_single_cms_idx ON workspaces ((true));

CREATE TYPE stowpot_user_role AS ENUM ('admin', 'user');

CREATE TABLE users (
    id uuid PRIMARY KEY,
    workspace_id uuid NOT NULL REFERENCES workspaces (id),
    name text NOT NULL,
    role stowpot_user_role NOT NULL,
    active boolean NOT NULL DEFAULT true,
    edit_items boolean NOT NULL,
    manage_content_types boolean NOT NULL,
    UNIQUE (workspace_id, id),
    CHECK (role <> 'admin' OR (active AND edit_items AND manage_content_types))
);

INSERT INTO users (id, workspace_id, name, role, active, edit_items, manage_content_types)
SELECT id, workspace_id, 'Legacy credential', 'user'::stowpot_user_role, revoked_at IS NULL, can_write, false
FROM api_tokens;

ALTER TABLE api_tokens
    ADD COLUMN user_id uuid,
    ADD COLUMN can_manage_types boolean NOT NULL DEFAULT false,
    ADD COLUMN can_administer boolean NOT NULL DEFAULT false;

UPDATE api_tokens SET user_id = id;

ALTER TABLE api_tokens
    ALTER COLUMN user_id SET NOT NULL,
    ADD CONSTRAINT api_tokens_user_fkey FOREIGN KEY (workspace_id, user_id)
        REFERENCES users (workspace_id, id);
