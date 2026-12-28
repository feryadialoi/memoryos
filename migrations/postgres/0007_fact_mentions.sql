-- Which other entities a fact's statement names (specs/graph-links.md, ADR 0009). A fact's subject
-- and object are never listed here. Additive: nothing existing is rewritten, and dropping the table
-- and the column undoes it. Facts stored before this get their mentions at the next commit in their
-- scope, or from `memoryos graph repair`.
CREATE TABLE fact_mentions (
    fact_id   uuid NOT NULL REFERENCES facts (id) ON DELETE CASCADE,
    entity_id uuid NOT NULL REFERENCES entities (id) ON DELETE CASCADE,
    tenant    text NOT NULL,
    PRIMARY KEY (fact_id, entity_id)
);
-- Walks an entity's newest mentions, and serves the cascade from entities.
CREATE INDEX fact_mentions_entity_idx ON fact_mentions (entity_id, fact_id DESC);

ALTER TABLE fact_mentions ENABLE ROW LEVEL SECURITY;
ALTER TABLE fact_mentions FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON fact_mentions TO memoryos_app
    USING (tenant = current_setting('app.tenant', true))
    WITH CHECK (tenant = current_setting('app.tenant', true));
GRANT SELECT, INSERT, UPDATE, DELETE ON fact_mentions TO memoryos_app;

-- False until the facts stored before the entity, or before its newest alias, were searched for it.
ALTER TABLE entities ADD COLUMN linked boolean NOT NULL DEFAULT false;
CREATE INDEX entities_unlinked_idx ON entities (tenant, scope, id) WHERE NOT linked;
