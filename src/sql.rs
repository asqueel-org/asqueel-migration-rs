//! Python `_sql`: SQL identifier quoting shared by migration writers and readers.

/// Quote one ANSI identifier, not a path or an authored SQL expression.
pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
