CREATE TABLE household_notifications (
    membership_id uuid PRIMARY KEY REFERENCES household_members ON DELETE CASCADE,
    todo boolean NOT NULL,
    reminder boolean NOT NULL,
    homework boolean NOT NULL,
    chore boolean NOT NULL
);
