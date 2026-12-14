CREATE TABLE household_cars (
    household_id uuid NOT NULL REFERENCES households ON DELETE CASCADE,
    id uuid NOT NULL,
    task_id uuid NOT NULL UNIQUE,
    car jsonb NOT NULL,
    PRIMARY KEY (household_id, id)
);
