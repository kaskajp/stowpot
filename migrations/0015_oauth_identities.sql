ALTER TABLE users ADD COLUMN oauth_subject text, ADD COLUMN oauth_issuer text,
    ADD CHECK ((oauth_subject IS NULL) = (oauth_issuer IS NULL));
CREATE UNIQUE INDEX users_oauth_subject_idx ON users (oauth_issuer, oauth_subject) WHERE oauth_subject IS NOT NULL;

CREATE TABLE oauth_invitations (
    workspace_id uuid NOT NULL,
    id uuid NOT NULL,
    user_id uuid NOT NULL,
    subject text NOT NULL,
    issuer text NOT NULL,
    digest bytea NOT NULL UNIQUE CHECK (octet_length(digest) = 32),
    expires_at timestamptz NOT NULL,
    redeemed_at timestamptz,
    PRIMARY KEY (workspace_id, id),
    FOREIGN KEY (workspace_id, user_id) REFERENCES users (workspace_id, id)
);
