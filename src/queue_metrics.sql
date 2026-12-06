SELECT 'scan' AS name, count(*) AS pending,
       COALESCE(GREATEST(0, extract(epoch FROM now() - min(scan_after))), 0)::float8 AS age
FROM assets WHERE workspace_id = $1 AND status = 'quarantined' AND trashed_at IS NULL
UNION ALL
SELECT 'purge', count(*), COALESCE(extract(epoch FROM now() - min(purge_at)), 0)::float8
FROM assets WHERE workspace_id = $1 AND purge_at <= now()
UNION ALL
SELECT 'thumbnail', count(*), COALESCE(GREATEST(0, extract(epoch FROM now() - min(j.available_at))), 0)::float8
FROM asset_thumbnails j JOIN assets a ON (a.workspace_id, a.id) = (j.workspace_id, j.asset_id)
WHERE j.workspace_id = $1 AND j.status = 'pending' AND a.trashed_at IS NULL
UNION ALL
SELECT 'extraction', count(*), COALESCE(GREATEST(0, extract(epoch FROM now() - min(j.available_at))), 0)::float8
FROM asset_extractions j JOIN assets a ON (a.workspace_id, a.id) = (j.workspace_id, j.asset_id)
WHERE j.workspace_id = $1 AND j.status = 'pending' AND a.trashed_at IS NULL
UNION ALL
SELECT 'ocr', count(*), COALESCE(GREATEST(0, extract(epoch FROM now() - min(j.available_at))), 0)::float8
FROM asset_ocr j JOIN assets a ON (a.workspace_id, a.id) = (j.workspace_id, j.asset_id)
WHERE j.workspace_id = $1 AND j.status = 'pending' AND a.trashed_at IS NULL
UNION ALL
SELECT 'audio', count(*), COALESCE(GREATEST(0, extract(epoch FROM now() - min(j.available_at))), 0)::float8
FROM asset_audio j JOIN assets a ON (a.workspace_id, a.id) = (j.workspace_id, j.asset_id)
WHERE j.workspace_id = $1 AND j.status = 'pending' AND a.trashed_at IS NULL
UNION ALL
SELECT 'video', count(*), COALESCE(GREATEST(0, extract(epoch FROM now() - min(j.available_at))), 0)::float8
FROM asset_video j JOIN assets a ON (a.workspace_id, a.id) = (j.workspace_id, j.asset_id)
WHERE j.workspace_id = $1 AND j.status = 'pending' AND a.trashed_at IS NULL
