//! How much a tenant holds, for the limit per memory (specs/cloud-limits.md).

/// What a row takes besides its text: keys, indexes, and in the first group a vector of 384 numbers
/// with its place in the vector index.
const VECTOR_ROW: u32 = 4096;
const ROW: u32 = 256;

/// Each table with the cost of a row and the columns whose length has no small bound.
const TABLES: [(&str, u32, &[&str]); 15] = [
    ("episodes", ROW, &["content", "metadata"]),
    ("entities", VECTOR_ROW, &[]),
    ("entity_alias_sources", ROW, &[]),
    ("facts", VECTOR_ROW, &["statement"]),
    ("fact_sources", ROW, &[]),
    ("fact_mentions", ROW, &[]),
    ("blocks", ROW, &["content"]),
    ("block_versions", ROW, &["content"]),
    ("pages", ROW, &[]),
    ("page_versions", ROW, &["body"]),
    ("page_sections", VECTOR_ROW, &["text"]),
    ("insights", VECTOR_ROW, &["statement"]),
    ("insight_sources", ROW, &[]),
    ("reflect_declines", ROW, &[]),
    ("audit_events", ROW, &[]),
];

/// One number for the tenant `$1`. PostgreSQL and SQLite both read it.
pub(crate) fn bytes_sql() -> String {
    let sizes: Vec<String> = TABLES
        .iter()
        .map(|(table, row, texts)| {
            let texts: String = texts
                .iter()
                .map(|column| format!(" + coalesce(sum(octet_length(CAST({column} AS text))), 0)"))
                .collect();
            format!("(SELECT count(*) * {row}{texts} FROM {table} WHERE tenant = $1)")
        })
        .collect();
    format!("SELECT CAST({} AS bigint)", sizes.join(" + "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_table_of_a_tenant_counts() {
        assert_eq!(TABLES.map(|(table, _, _)| table), crate::TENANT_TABLES);
    }
}
