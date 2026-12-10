UPDATE asset_extractions e
SET status = 'pending', attempts = 0, available_at = now()
FROM assets a
WHERE (e.workspace_id, e.asset_id) = (a.workspace_id, a.id)
  AND e.status = 'unsupported'
  AND a.status = 'ready'
  AND lower(a.filename) LIKE '%.docx';
