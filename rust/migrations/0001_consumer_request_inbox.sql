CREATE TABLE IF NOT EXISTS consumer_request_inbox (
    queue text NOT NULL,
    request_id text NOT NULL,
    reply jsonb,
    completed_at timestamptz,
    PRIMARY KEY (queue, request_id),
    CHECK ((reply IS NULL) = (completed_at IS NULL))
);

CREATE INDEX IF NOT EXISTS consumer_request_inbox_completed_idx
    ON consumer_request_inbox (completed_at)
    WHERE completed_at IS NOT NULL;
