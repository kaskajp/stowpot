ALTER TABLE household_pairings
    ADD COLUMN role household_role NOT NULL DEFAULT 'child';

ALTER TABLE household_members
    DROP CONSTRAINT household_identity,
    ADD CONSTRAINT household_identity CHECK (
        (user_id IS NOT NULL AND num_nonnulls(device_client, access_digest, refresh_digest, expires_at, refresh_until) = 0)
        OR (user_id IS NULL AND
            num_nonnulls(device_client, access_digest, refresh_digest, expires_at, refresh_until) = 5)
    );
