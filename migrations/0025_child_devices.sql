ALTER TABLE household_members
    ALTER COLUMN user_id DROP NOT NULL,
    ADD COLUMN device_client text,
    ADD COLUMN access_digest bytea UNIQUE,
    ADD COLUMN refresh_digest bytea UNIQUE,
    ADD COLUMN expires_at timestamptz,
    ADD COLUMN refresh_until timestamptz,
    ADD CONSTRAINT household_identity CHECK (
        (user_id IS NOT NULL AND num_nonnulls(device_client, access_digest, refresh_digest, expires_at, refresh_until) = 0)
        OR (user_id IS NULL AND role = 'child' AND
            num_nonnulls(device_client, access_digest, refresh_digest, expires_at, refresh_until) = 5)
    );

CREATE TABLE household_pairings (
    id uuid PRIMARY KEY,
    client_id text NOT NULL,
    code_digest bytea NOT NULL UNIQUE,
    device_digest bytea NOT NULL UNIQUE,
    expires_at timestamptz NOT NULL,
    issuer_id uuid REFERENCES household_members ON DELETE CASCADE,
    child_name text,
    CHECK ((issuer_id IS NULL) = (child_name IS NULL))
);
CREATE INDEX household_pairings_expiry ON household_pairings(expires_at);
CREATE INDEX household_pairings_issuer ON household_pairings(issuer_id);
