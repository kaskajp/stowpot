CREATE TABLE worker_completion_metrics (
    workspace_id uuid NOT NULL REFERENCES workspaces (id),
    queue text NOT NULL CHECK (queue IN ('scan', 'thumbnail', 'extraction', 'ocr', 'audio', 'video', 'purge')),
    outcome text NOT NULL CHECK (outcome IN ('ready', 'unsupported', 'failed', 'rejected', 'scan_failed', 'purged')),
    completed bigint NOT NULL CHECK (completed > 0),
    PRIMARY KEY (workspace_id, queue, outcome)
);

CREATE FUNCTION count_worker_completion() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    completion_outcome text;
BEGIN
    IF TG_OP = 'DELETE' THEN
        completion_outcome := 'purged';
    ELSE
        completion_outcome := NEW.status::text;
    END IF;

    INSERT INTO worker_completion_metrics AS metrics (workspace_id, queue, outcome, completed)
    VALUES (OLD.workspace_id, TG_ARGV[0], completion_outcome, 1)
    ON CONFLICT (workspace_id, queue, outcome) DO UPDATE
    SET completed = metrics.completed + 1;
    RETURN NULL;
END;
$$;

CREATE TRIGGER count_scan_completion
AFTER UPDATE OF status ON assets FOR EACH ROW
WHEN (OLD.scan_claim_id IS NOT NULL AND OLD.status = 'quarantined'
      AND NEW.status IN ('ready', 'rejected', 'scan_failed'))
EXECUTE FUNCTION count_worker_completion('scan');

CREATE TRIGGER count_thumbnail_completion
AFTER UPDATE OF status ON asset_thumbnails FOR EACH ROW
WHEN (OLD.claim_id IS NOT NULL AND OLD.status = 'pending' AND NEW.status <> 'pending')
EXECUTE FUNCTION count_worker_completion('thumbnail');

CREATE TRIGGER count_extraction_completion
AFTER UPDATE OF status ON asset_extractions FOR EACH ROW
WHEN (OLD.claim_id IS NOT NULL AND OLD.status = 'pending' AND NEW.status <> 'pending')
EXECUTE FUNCTION count_worker_completion('extraction');

CREATE TRIGGER count_ocr_completion
AFTER UPDATE OF status ON asset_ocr FOR EACH ROW
WHEN (OLD.claim_id IS NOT NULL AND OLD.status = 'pending' AND NEW.status <> 'pending')
EXECUTE FUNCTION count_worker_completion('ocr');

CREATE TRIGGER count_audio_completion
AFTER UPDATE OF status ON asset_audio FOR EACH ROW
WHEN (OLD.claim_id IS NOT NULL AND OLD.status = 'pending' AND NEW.status <> 'pending')
EXECUTE FUNCTION count_worker_completion('audio');

CREATE TRIGGER count_video_completion
AFTER UPDATE OF status ON asset_video FOR EACH ROW
WHEN (OLD.claim_id IS NOT NULL AND OLD.status = 'pending' AND NEW.status <> 'pending')
EXECUTE FUNCTION count_worker_completion('video');

CREATE TRIGGER count_purge_completion
AFTER DELETE ON assets FOR EACH ROW
WHEN (OLD.purge_claim_id IS NOT NULL AND OLD.purge_started_at IS NOT NULL)
EXECUTE FUNCTION count_worker_completion('purge');
