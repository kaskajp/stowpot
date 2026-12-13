CREATE TYPE household_role AS ENUM ('adult', 'child');

CREATE TABLE households (
    id uuid PRIMARY KEY,
    name text NOT NULL,
    revision bigint NOT NULL DEFAULT 0,
    planner jsonb CHECK (jsonb_typeof(planner) = 'object')
);

CREATE TABLE household_members (
    id uuid PRIMARY KEY,
    household_id uuid NOT NULL REFERENCES households ON DELETE CASCADE,
    user_id uuid NOT NULL UNIQUE REFERENCES personal_accounts(user_id),
    name text NOT NULL,
    role household_role NOT NULL
);
CREATE INDEX household_members_household_idx ON household_members(household_id);

CREATE TABLE household_invitations (
    id uuid PRIMARY KEY,
    issuer_id uuid NOT NULL REFERENCES household_members ON DELETE CASCADE,
    digest bytea NOT NULL UNIQUE,
    role household_role NOT NULL,
    expires_at timestamptz NOT NULL
);
CREATE INDEX household_invitations_issuer_idx ON household_invitations(issuer_id);
