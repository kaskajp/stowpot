ALTER TABLE assets ADD COLUMN public_id uuid;
CREATE UNIQUE INDEX assets_public_id_idx ON assets (public_id) WHERE public_id IS NOT NULL;

CREATE FUNCTION clear_inactive_asset_public_id() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.public_id := NULL;
    RETURN NEW;
END;
$$;

CREATE TRIGGER clear_inactive_asset_public_id
BEFORE UPDATE OF status, is_current, trashed_at ON assets
FOR EACH ROW
WHEN (OLD.public_id IS NOT NULL AND
      (NEW.status <> 'ready' OR NOT NEW.is_current OR NEW.trashed_at IS NOT NULL))
EXECUTE FUNCTION clear_inactive_asset_public_id();
