// SQL syntax colouring for the query editor.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId};

use crate::theme::Palette;

const KEYWORDS: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "AUTO_INCREMENT",
    "BEGIN",
    "BETWEEN",
    "BIGINT",
    "BOOLEAN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT_DATE",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DESCRIBE",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FETCH",
    "FOREIGN",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IF",
    "ILIKE",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTEGER",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PRAGMA",
    "PRIMARY",
    "REFERENCES",
    "RENAME",
    "REPLACE",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "SCHEMA",
    "SELECT",
    "SET",
    "SHOW",
    "TABLE",
    "TEXT",
    "THEN",
    "TO",
    "TRANSACTION",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USE",
    "USING",
    "VALUES",
    "VARCHAR",
    "VIEW",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
];

const FUNCTIONS: &[&str] = &[
    "AVG",
    "COALESCE",
    "CONCAT",
    "COUNT",
    "DATE",
    "GROUP_CONCAT",
    "IFNULL",
    "LENGTH",
    "LOWER",
    "MAX",
    "MIN",
    "NOW",
    "NULLIF",
    "ROUND",
    "STRING_AGG",
    "SUBSTR",
    "SUBSTRING",
    "SUM",
    "TRIM",
    "UPPER",
    "ROW_NUMBER",
    "RANK",
];

/// `highlight`, memoised per frame on (text, font, theme): the editor's layouter runs every
/// frame, and re-tokenising a long script each time is wasted work.
pub fn highlight_cached(ctx: &egui::Context, text: &str, font: &FontId, pal: &Palette) -> LayoutJob {
    #[derive(Default)]
    struct Highlighter;
    impl egui::util::cache::ComputerMut<(&str, &FontId, Palette), LayoutJob> for Highlighter {
        fn compute(&mut self, (text, font, pal): (&str, &FontId, Palette)) -> LayoutJob {
            highlight(text, font.clone(), &pal)
        }
    }
    type Cache = egui::util::cache::FrameCache<LayoutJob, Highlighter>;
    ctx.memory_mut(|m| m.caches.cache::<Cache>().get((text, font, *pal)))
}

fn highlight(text: &str, font: FontId, pal: &Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    let keyword = pal.accent;
    let func = pal.teal;
    let string = pal.green;
    let number = pal.amber;
    let comment = pal.faint;
    let plain = pal.text;
    let punct = pal.dim;

    let fmt = |c: Color32| TextFormat { font_id: font.clone(), color: c, ..Default::default() };
    let bytes: Vec<(usize, char)> = text.char_indices().collect();
    let len = bytes.len();
    let at = |i: usize| bytes.get(i).map(|x| x.1);
    let pos = |i: usize| bytes.get(i).map(|x| x.0).unwrap_or(text.len());
    let mut i = 0usize;
    while i < len {
        let c = bytes[i].1;
        let start = i;
        let color;
        if c == '-' && at(i + 1) == Some('-') || c == '#' {
            while i < len && bytes[i].1 != '\n' {
                i += 1;
            }
            color = comment;
        } else if c == '/' && at(i + 1) == Some('*') {
            i += 2;
            while i < len && !(bytes[i].1 == '*' && at(i + 1) == Some('/')) {
                i += 1;
            }
            i = (i + 2).min(len);
            color = comment;
        } else if c == '\'' || c == '"' || c == '`' {
            i += 1;
            while i < len {
                if bytes[i].1 == c {
                    if at(i + 1) == Some(c) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            color = if c == '\'' { string } else { plain };
        } else if c.is_ascii_digit() {
            while i < len && (bytes[i].1.is_ascii_alphanumeric() || bytes[i].1 == '.') {
                i += 1;
            }
            color = number;
        } else if c.is_alphabetic() || c == '_' {
            while i < len && (bytes[i].1.is_alphanumeric() || bytes[i].1 == '_') {
                i += 1;
            }
            let word = text[pos(start)..pos(i)].to_uppercase();
            let next_is_paren = text[pos(i)..].trim_start().starts_with('(');
            color = if KEYWORDS.binary_search(&word.as_str()).is_ok() {
                keyword
            } else if next_is_paren && FUNCTIONS.contains(&word.as_str()) {
                func
            } else {
                plain
            };
        } else {
            i += 1;
            color = if c.is_whitespace() { plain } else { punct };
        }
        job.append(&text[pos(start)..pos(i)], 0.0, fmt(color));
    }
    job
}

#[cfg(test)]
mod tests {
    #[test]
    fn keywords_are_sorted_for_binary_search() {
        let mut sorted = super::KEYWORDS.to_vec();
        sorted.sort();
        assert_eq!(sorted, super::KEYWORDS);
    }
}
