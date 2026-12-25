-- Files renamed or deleted, one row per file, written in the same
-- transaction as the domain event that records the change. Event payloads are
-- compressed, so SQL cannot read their paths; these rows let the
-- Sonarr/Radarr compatibility history page rename and delete records in SQL.
--
-- id is "{event_sequence}:{position}", the change's place in its event.
-- change_kind and delete_reason are stored codes (FileChangeKind,
-- FileDeleteReason), decoded through their one conversion.
--
-- Retention: a row goes when its domain event is pruned, by the
-- workflow-operation housekeeping pass, and its episode links and history id
-- go with it in the same pass. Events from before this table existed have no
-- rows: history shows their renames and deletes from the upgrade onward.
CREATE TABLE IF NOT EXISTS domain_event_file_changes (
    id TEXT PRIMARY KEY NOT NULL,
    event_sequence BIGINT NOT NULL,
    change_kind TEXT NOT NULL,
    occurred_at TIMESTAMPTZ NOT NULL,
    title_id TEXT,
    facet TEXT,
    file_id TEXT,
    path TEXT,
    source_path TEXT,
    delete_reason TEXT,
    source_title TEXT NOT NULL
);

-- History pages one kind of change, newest first.
CREATE INDEX IF NOT EXISTS idx_domain_event_file_changes_kind_occurred
    ON domain_event_file_changes (change_kind, occurred_at, id);

-- History of one movie: its changes, newest first.
CREATE INDEX IF NOT EXISTS idx_domain_event_file_changes_title_kind_occurred
    ON domain_event_file_changes (title_id, change_kind, occurred_at, id);

-- The prune seeks changes by event.
CREATE INDEX IF NOT EXISTS idx_domain_event_file_changes_event
    ON domain_event_file_changes (event_sequence);

-- The episodes each change names. The primary key serves the prune by change;
-- the index serves the history of one episode.
CREATE TABLE IF NOT EXISTS domain_event_file_change_episodes (
    change_id TEXT NOT NULL,
    episode_id TEXT NOT NULL,
    PRIMARY KEY (change_id, episode_id)
);

CREATE INDEX IF NOT EXISTS idx_domain_event_file_change_episodes_episode
    ON domain_event_file_change_episodes (episode_id, change_id);
