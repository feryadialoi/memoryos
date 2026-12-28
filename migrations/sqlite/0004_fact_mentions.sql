-- SQLite equivalent of PostgreSQL migration 0007. See there for what the table and column mean.
CREATE TABLE fact_mentions (
    fact_id   TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    tenant    TEXT NOT NULL,
    PRIMARY KEY (fact_id, entity_id),
    FOREIGN KEY (tenant, fact_id) REFERENCES facts (tenant, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant, entity_id) REFERENCES entities (tenant, id) ON DELETE CASCADE
);
CREATE INDEX fact_mentions_fact_idx ON fact_mentions (tenant, fact_id);
CREATE INDEX fact_mentions_entity_idx ON fact_mentions (tenant, entity_id, fact_id DESC);

ALTER TABLE entities ADD COLUMN linked INTEGER NOT NULL DEFAULT 0 CHECK (linked IN (0, 1));
CREATE INDEX entities_unlinked_idx ON entities (tenant, scope, id) WHERE linked = 0;
