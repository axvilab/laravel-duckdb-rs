//! Quoting names and text into SQL that DuckDB can't take as parameters.

/// `text` as a SQL string literal.
pub(crate) fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// `name` quoted as one identifier.
pub(crate) fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A table name such as `events` or `analytics.events`, each part quoted.
pub(crate) fn table(name: &str) -> String {
    name.split('.').map(identifier).collect::<Vec<_>>().join(".")
}

/// Whether `name` is a table name of letters, digits and underscores, with a schema before a
/// dot when it has one.
pub(crate) fn is_table_name(name: &str) -> bool {
    let parts: Vec<_> = name.split('.').collect();

    parts.len() <= 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// Whether `name` is a plain identifier: letters, digits and underscores, not starting with a
/// digit.
pub(crate) fn is_identifier(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_text_are_quoted() {
        assert_eq!(literal("it's"), "'it''s'");
        assert_eq!(identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(table("analytics.events"), "\"analytics\".\"events\"");
        assert!(is_table_name("app.public.orders"));
        assert!(!is_table_name("orders; DROP TABLE x"));
        assert!(!is_table_name("a..b"));
        assert!(is_identifier("started_at"));
        assert!(is_identifier("_x1"));
        assert!(!is_identifier("1x"));
        assert!(!is_identifier("a b"));
        assert!(!is_identifier("ä"));
    }
}
