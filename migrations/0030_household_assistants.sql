CREATE TABLE household_assistants (
    id uuid PRIMARY KEY,
    issuer uuid NOT NULL REFERENCES household_members ON DELETE CASCADE,
    subject uuid NOT NULL REFERENCES household_members ON DELETE CASCADE,
    client text NOT NULL CHECK (client IN ('chatgpt','claude')),
    code_digest bytea UNIQUE,
    expires_at timestamptz NOT NULL,
    UNIQUE (issuer,subject,client)
);
