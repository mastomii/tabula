// SQLite files (and local libSQL files, which are SQLite-compatible) through rusqlite.

use std::time::Duration;

use super::{blob_text, sql_transaction, table_refs, Engine};
use crate::db::Cell;
use crate::driver::{ColumnInfo, ConnConfig, Driver, ResultSet, TableInfo, TableRef};

pub struct Sqlite {
    conn: rusqlite::Connection,
    driver: Driver,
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
                    ValueRef::Blob(b) => Cell::Text(blob_text(b)),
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
        for i in 0..fks.rows.len() {
            let from = fks.text(i, 3);
            if let Some(c) = info.columns.iter_mut().find(|c| c.name == from) {
                c.extra = format!("→ {}({})", fks.text(i, 2), fks.text(i, 4));
            }
        }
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
        sql_transaction(self, "BEGIN", statements)
    }
}
