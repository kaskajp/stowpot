WITH page AS (
    SELECT DISTINCT d.item_id
    FROM item_search_documents d
    JOIN items i ON (i.workspace_id, i.id) = (d.workspace_id, d.item_id)
                AND (i.archived_at IS NOT NULL) = $6
    LEFT JOIN item_revisions r ON $4::uuid IS NOT NULL
                            AND (r.workspace_id, r.item_id, r.revision) =
                                (i.workspace_id, i.id, i.current_revision)
                            AND r.content_type_id = $4
    LEFT JOIN assets a ON d.revision IS NULL
                     AND (a.workspace_id, a.id, a.item_id) = (d.workspace_id, d.source_id, d.item_id)
                     AND a.status = 'ready' AND a.trashed_at IS NULL AND a.is_current
    WHERE d.workspace_id = $1 AND d.item_id < $2
      AND ($4::uuid IS NULL OR r.item_id IS NOT NULL)
      AND (d.revision = i.current_revision OR a.id IS NOT NULL)
      AND d.document @@ websearch_to_tsquery('simple', $3)
    ORDER BY d.item_id DESC
    LIMIT $5
)
SELECT i.id, r.revision, i.created_at, r.created_at AS updated_at, r.title, r.tags, i.archived_at,
       CASE WHEN r.content_type_id IS NOT NULL THEN
           jsonb_build_object('id', r.content_type_id, 'version', r.content_type_version)
       END AS content_type
FROM page p
JOIN items i ON i.workspace_id = $1 AND i.id = p.item_id
JOIN item_revisions r ON (r.workspace_id, r.item_id, r.revision) =
                         (i.workspace_id, i.id, i.current_revision)
ORDER BY i.id DESC
