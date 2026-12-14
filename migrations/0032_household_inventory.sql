CREATE TABLE household_inventory (
    household_id uuid NOT NULL REFERENCES households ON DELETE CASCADE,
    id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    archived boolean NOT NULL,
    fields jsonb NOT NULL,
    PRIMARY KEY (household_id, id)
);
CREATE UNIQUE INDEX household_inventory_code ON household_inventory
    (household_id, lower(fields->>'code')) WHERE fields ? 'code';
CREATE UNIQUE INDEX household_inventory_source ON household_inventory
    (household_id, lower(fields->>'source')) WHERE fields ? 'source';

CREATE TABLE household_inventory_files (
    household_id uuid NOT NULL,
    item_id uuid NOT NULL,
    digest text NOT NULL,
    name text NOT NULL,
    content bytea NOT NULL,
    PRIMARY KEY (household_id, item_id, digest),
    FOREIGN KEY (household_id, item_id) REFERENCES household_inventory ON DELETE CASCADE
);

CREATE VIEW household_inventory_records AS
SELECT i.household_id, i.id, jsonb_build_object(
    'id', i.id, 'revision', i.revision, 'archived', i.archived,
    'fields', i.fields || jsonb_strip_nulls(jsonb_build_object(
        'room', r.fields->>'name', 'container', c.fields->>'name'
    )),
    'files', coalesce((
        SELECT jsonb_agg(jsonb_build_object('name', name, 'digest', digest) ORDER BY name, digest)
        FROM household_inventory_files WHERE household_id = i.household_id AND item_id = i.id
    ), '[]'::jsonb)
) AS item
FROM household_inventory i
LEFT JOIN household_inventory r ON r.household_id = i.household_id AND r.id = (i.fields->>'room_id')::uuid
LEFT JOIN household_inventory c ON c.household_id = i.household_id AND c.id = (i.fields->>'container_id')::uuid;
