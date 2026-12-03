-- B429: a permanent record of each stage publish, written in the publish's
-- own transaction (`StageService::publish_reviewed`).
--
-- No foreign keys: the record outlives the stage and the user it names.
-- `resolution` and `plan` are the JSON of `ConflictResolution` and
-- `PublishPlan`; `items` lists each item the publish moved or deleted with
-- Live's revision of it before and after (`PublishedItem`).
CREATE TABLE IF NOT EXISTS stage_publish (
    id UUID PRIMARY KEY,
    stage_id UUID NOT NULL,
    stage_label TEXT NOT NULL,
    user_id UUID,
    started BIGINT NOT NULL,
    finished BIGINT NOT NULL,
    fingerprint TEXT NOT NULL,
    resolution JSONB NOT NULL,
    plan JSONB NOT NULL,
    counts JSONB NOT NULL,
    items JSONB NOT NULL
);

CREATE INDEX IF NOT EXISTS stage_publish_stage_started
    ON stage_publish (stage_id, started DESC, id DESC);
