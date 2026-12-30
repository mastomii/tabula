// SQLite files (and local libSQL files, which are SQLite-compatible) through rusqlite.

use std::time::Duration;

use super::{table_refs, Engine};
use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Driver, ResultSet, TableInfo, TableRef};

pub struct Sqlite {
    conn: rusqlite::Connection,
    driver: Driver,
}

/// PRAGMA foreign_key_list returns one row per *component*. Keep the display
/// labels for all keys, but only navigate explicit, unambiguous scalar references.
pub(super) fn foreign_keys(info: &mut TableInfo, keys: &ResultSet) {
    for i in 0..keys.rows.len() {
        let from = keys.text(i, 3);
        let Some(c) = info.columns.iter_mut().find(|c| c.name.eq_ignore_ascii_case(&from)) else { continue };
        let table = keys.text(i, 2);
        let column = keys.text(i, 4);
        c.extra = format!("→ {table}({column})");
        if table.is_empty() || column.is_empty() || keys.opt(i, 0).is_none() || keys.text(i, 1) != "0" {
            continue;
        }
        let ambiguous = (0..keys.rows.len())
            .any(|j| j != i && (keys.cell(i, 0) == keys.cell(j, 0) || from.eq_ignore_ascii_case(&keys.text(j, 3))));
        if !ambiguous {
            info.references.insert(c.name.clone(), (table, column));
        }
    }
}

pub fn connect(cfg: &ConnConfig) -> Result<Box<dyn Engine>, String> {
    let path = cfg.path.trim();
    if path.is_empty() {
        return Err("Choose a database file first.".into());
    }
    let conn = rusqlite::Connection::open(path).map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
    Ok(Box::new(Sqlite { conn, driver: cfg.driver }))
}

impl Engine for Sqlite {
    fn interrupt_handle(&self) -> Option<rusqlite::InterruptHandle> {
        Some(self.conn.get_interrupt_handle())
    }

    fn version(&self) -> String {
        format!("{} {}", self.driver.short(), rusqlite::version())
    }

    fn run(&mut self, sql: &str) -> Result<ResultSet, String> {
        use rusqlite::types::ValueRef;
        let mut stmt = self.conn.prepare(sql).map_err(|e| e.to_string())?;
        let ncol = stmt.column_count();
        let mut rs = ResultSet::default();
        if ncol == 0 {
            rs.affected = Some(stmt.execute([]).map_err(|e| e.to_string())? as u64);
            return Ok(rs);
        }
        rs.columns = stmt.column_names().iter().map(|s| s.to_string()).collect();
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let mut out = Vec::with_capacity(ncol);
            for i in 0..ncol {
                out.push(match row.get_ref(i).map_err(|e| e.to_string())? {
                    ValueRef::Null => Cell::Null,
                    ValueRef::Integer(n) => Cell::Int(n),
                    ValueRef::Real(f) => Cell::Real(f),
                    ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).into_owned()),
                    ValueRef::Blob(b) => Cell::Blob(b.to_vec()),
                });
            }
            rs.rows.push(out);
        }
        Ok(rs)
    }

    fn tables(&mut self) -> Result<Vec<TableRef>, String> {
        let rs = self.run(
            "SELECT 'main', name, type FROM sqlite_master \
             WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?;
        Ok(table_refs(&rs))
    }

    fn table_info(&mut self, _schema: &str, table: &str) -> Result<TableInfo, String> {
        let qt = Driver::Sqlite.quote_str(table);
        let cols = self.run(&format!("PRAGMA table_info({})", qt))?;
        let mut info = TableInfo::default();
        for i in 0..cols.rows.len() {
            info.columns.push(ColumnInfo {
                name: cols.text(i, 1),
                ty: cols.text(i, 2),
                // An INTEGER PRIMARY KEY is the rowid and can never be NULL, whatever the pragma says.
                nullable: cols.text(i, 3) == "0" && cols.text(i, 5) == "0",
                default: cols.opt(i, 4),
                pk: cols.text(i, 5) != "0",
                extra: String::new(),
            });
        }
        let fks = self.run(&format!("PRAGMA foreign_key_list({})", qt))?;
        foreign_keys(&mut info, &fks);
        let idx = self.run(&format!(
            "SELECT name, COALESCE(sql, '(automatic)') FROM sqlite_master \
             WHERE type = 'index' AND tbl_name = {} ORDER BY name",
            qt
        ))?;
        for i in 0..idx.rows.len() {
            info.indexes.push((idx.text(i, 0), idx.text(i, 1)));
        }
        let ddl = self.run(&format!("SELECT sql FROM sqlite_master WHERE name = {}", qt))?;
        info.ddl = ddl.text(0, 0);
        for (_, def) in &info.indexes {
            if def.starts_with("CREATE") {
                info.ddl.push_str(";\n\n");
                info.ddl.push_str(def);
            }
        }
        if !info.ddl.is_empty() {
            info.ddl.push(';');
        }
        Ok(info)
    }

    fn apply(&mut self, statements: &[String]) -> Result<u64, String> {
        // Grid statements target exactly one row. Roll back stale keys along with earlier edits.
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        for sql in statements {
            let count = tx.execute(sql, []).map_err(|e| format!("{e}\n\nStatement: {sql}"))?;
            if count != 1 {
                return Err(format!("Expected to change one row, changed {count}. All edits rolled back.\n\n{sql}"));
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(statements.len() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{to_csv, Edits};
    use crate::workspace::build_commit;

    fn database() -> Sqlite {
        let mut db = Sqlite { conn: rusqlite::Connection::open_in_memory().unwrap(), driver: Driver::Sqlite };
        db.run("CREATE TABLE items (k BLOB PRIMARY KEY, v TEXT)").unwrap();
        db.run("INSERT INTO items VALUES (X'6162', 'binary'), ('ab', 'text'), (zeroblob(40), 'long')").unwrap();
        db
    }

    #[test]
    fn foreign_key_links_skip_composite_implicit_and_ambiguous_targets() {
        let mut db = database();
        db.run(
            "CREATE TABLE child(a,b,c,d,e, FOREIGN KEY(a,b) REFERENCES pair(x,y),
             FOREIGN KEY(c) REFERENCES items, FOREIGN KEY(d) REFERENCES items(k),
             FOREIGN KEY(d) REFERENCES other(k), FOREIGN KEY(e) REFERENCES items(k))",
        )
        .unwrap();
        let info = db.table_info("main", "child").unwrap();
        assert_eq!(info.references.len(), 1);
        assert_eq!(info.references["e"], ("items".into(), "k".into()));
    }

    #[test]
    fn blob_keys_keep_type_and_all_bytes_in_grid_commits_and_csv() {
        let mut db = database();
        let page = db.run("SELECT * FROM items ORDER BY rowid").unwrap();
        assert_eq!(page.rows[0][0], Cell::Blob(b"ab".to_vec()));
        assert_eq!(page.rows[1][0], Cell::Text("ab".into()));
        assert!(page.rows[2][0].display().contains('…'));
        assert!(to_csv(&page).contains(&format!("X'{}'", "00".repeat(40))));

        let mut edits = Edits::default();
        edits.changed.insert((0, 1), Cell::Text("updated".into()));
        edits.deleted.insert(2);
        let sql = build_commit(db.driver, "main", "items", &page, &["k".into()], &edits).unwrap();
        assert_eq!(db.apply(&sql).unwrap(), 2);
        let rows = db.run("SELECT * FROM items ORDER BY rowid").unwrap().rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], [Cell::Blob(b"ab".to_vec()), Cell::Text("updated".into())]);
        assert_eq!(rows[1], page.rows[1]);
    }

    #[test]
    fn stale_grid_keys_roll_back_the_entire_commit() {
        let mut db = database();
        for stale in ["DELETE FROM items WHERE k = 9", "UPDATE items SET v = 'x' WHERE k = 9"] {
            let sql = ["DELETE FROM items WHERE k = 'ab'".into(), stale.into()];
            assert!(db.apply(&sql).unwrap_err().contains("changed 0"));
            assert_eq!(db.run("SELECT count(*) FROM items").unwrap().rows[0][0], Cell::Int(3));
        }
        assert_eq!(db.run("DELETE FROM items WHERE k = 9").unwrap().affected, Some(0));
    }
}
