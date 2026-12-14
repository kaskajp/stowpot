ALTER TABLE household_members
    ADD COLUMN person_id uuid,
    ADD COLUMN person_name text,
    ADD CONSTRAINT linked_device_person CHECK (
        (person_id IS NULL AND person_name IS NULL) OR
        (device_client IS NOT NULL AND person_id IS NOT NULL AND person_id <> id AND person_name IS NOT NULL)
    );

ALTER TABLE household_pairings ADD COLUMN person_id uuid;
