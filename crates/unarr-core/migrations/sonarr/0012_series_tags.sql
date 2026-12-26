-- The original keeps the tags of a series as a list of numbers, so one that
-- does not exist is saved too: no reference to `tags`.
CREATE TABLE series_tags_new (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    tag_id    INTEGER NOT NULL,
    PRIMARY KEY (series_id, tag_id)
);
INSERT INTO series_tags_new (series_id, tag_id) SELECT series_id, tag_id FROM series_tags;
DROP TABLE series_tags;
ALTER TABLE series_tags_new RENAME TO series_tags;
