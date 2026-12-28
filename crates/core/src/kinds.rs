//! Entity kinds that name the same sort of thing (specs/graph-links.md, R-008). Agents pick a kind
//! freely, so one project was stored as a project, a tool and a product.

const FAMILIES: [&[&str]; 3] = [
    &[
        "project",
        "tool",
        "software",
        "product",
        "app",
        "application",
        "cli",
    ],
    &["machine", "computer", "device", "laptop"],
    &["server", "deployment", "host", "vps"],
];

/// Every kind in the family of `kind`, itself included. Empty for a kind that has no family.
pub fn kind_family(kind: &str) -> &'static [&'static str] {
    FAMILIES
        .into_iter()
        .find(|family| family.contains(&kind))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_is_in_at_most_one_family() {
        for family in FAMILIES {
            for kind in family {
                assert_eq!(kind_family(kind), family, "{kind}");
            }
        }
        assert!(kind_family("person").is_empty());
    }
}
