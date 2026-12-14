ALTER TABLE household_assistants
    DROP CONSTRAINT household_assistants_client_check,
    ADD CONSTRAINT household_assistants_client_check CHECK (client IN ('chatgpt', 'claude', 't3'));
