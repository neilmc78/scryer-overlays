-- The separate items a media server keeps for one movie, such as the one Plex
-- shows for each edition. They share the movie's external ids, so none of
-- them is the movie's single item in media_server_playback_items; watch,
-- lifecycle and overlay code reads that table and never this one. These rows
-- only give a movie its watch links.
--
-- Retention: each full catalog scan replaces its connection's rows, and they
-- go with their connection.
CREATE TABLE IF NOT EXISTS media_server_title_versions (
    connection_id TEXT NOT NULL,
    title_id TEXT NOT NULL,
    provider_item_id TEXT NOT NULL,
    edition TEXT,
    PRIMARY KEY (connection_id, title_id, provider_item_id),
    FOREIGN KEY (connection_id) REFERENCES media_server_connections(id) ON DELETE CASCADE
);

-- The watch links of a movie, on every connection.
CREATE INDEX IF NOT EXISTS idx_media_server_title_versions_title
    ON media_server_title_versions (title_id);
