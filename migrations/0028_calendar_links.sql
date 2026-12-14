CREATE TABLE calendar_links (
    id uuid PRIMARY KEY,
    issuer uuid NOT NULL UNIQUE REFERENCES household_members ON DELETE CASCADE,
    digest bytea NOT NULL UNIQUE
);
