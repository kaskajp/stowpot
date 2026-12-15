CREATE TABLE household_files (
    household_id uuid NOT NULL REFERENCES households ON DELETE CASCADE,
    scope text NOT NULL CHECK (scope IN ('car', 'project')),
    owner_id uuid NOT NULL,
    digest text NOT NULL,
    name text NOT NULL,
    content bytea NOT NULL,
    PRIMARY KEY (household_id, scope, owner_id, digest)
);
