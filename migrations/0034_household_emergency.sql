CREATE TABLE household_emergency (
    household_id uuid NOT NULL REFERENCES households ON DELETE CASCADE,
    id uuid NOT NULL,
    entry jsonb NOT NULL,
    PRIMARY KEY (household_id, id)
);
