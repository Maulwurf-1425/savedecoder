//! SQLite-Spielstände: Tabellen werden als Baum gezeigt, Zellen per SQL geändert.
//! Gearbeitet wird immer auf einer temporären Kopie des (entpackten) Inhalts.

use std::path::PathBuf;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

use super::{Field, FieldEnc, Node, NodeKind, SqlCell};

const MAX_ROWS: usize = 5000;

struct TempDb(PathBuf);

impl TempDb {
    fn new(data: &[u8]) -> Result<Self, String> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("savedecoder-{}-{n}.sqlite", std::process::id()));
        std::fs::write(&path, data).map_err(|e| e.to_string())?;
        Ok(TempDb(path))
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

pub(crate) fn parse(body: &[u8]) -> Result<(Node, Vec<Field>, Vec<String>), String> {
    let tmp = TempDb::new(body)?;
    let conn = Connection::open_with_flags(&tmp.0, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
    let mut fields = Vec::new();
    let mut warnings = Vec::new();
    let mut root = Node::container("(SQLite)", "", NodeKind::Object);

    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
        .map_err(|e| e.to_string())?;

    for table in tables {
        let sql = format!("SELECT rowid, * FROM {} ORDER BY rowid LIMIT {}", quote(&table), MAX_ROWS + 1);
        let mut stmt = match conn.prepare(&sql) {
            Ok(s) => s,
            Err(_) => {
                warnings.push(format!("Tabelle „{table}“ hat keine rowid und wird nicht angezeigt"));
                continue;
            }
        };
        let columns: Vec<String> = stmt.column_names().iter().skip(1).map(|c| c.to_string()).collect();
        let mut tnode = Node::container(table.clone(), "", NodeKind::Array);
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        let mut count = 0;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            count += 1;
            if count > MAX_ROWS {
                warnings.push(format!("Tabelle „{table}“: nur die ersten {MAX_ROWS} Zeilen werden angezeigt"));
                break;
            }
            let rowid: i64 = row.get(0).map_err(|e| e.to_string())?;
            let mut rnode = Node::container(format!("[{rowid}]"), "", NodeKind::Object);
            for (c, name) in columns.iter().enumerate() {
                let cell = SqlCell { table: table.clone(), rowid, column: name.clone() };
                let value = row.get_ref(c + 1).map_err(|e| e.to_string())?;
                let (enc, text) = match value {
                    ValueRef::Integer(v) => (Some(FieldEnc::SqlInt), v.to_string()),
                    ValueRef::Real(v) => (Some(FieldEnc::SqlReal), v.to_string()),
                    ValueRef::Text(t) => match std::str::from_utf8(t) {
                        Ok(s) => (Some(FieldEnc::SqlText), s.to_string()),
                        Err(_) => (None, format!("({} Bytes)", t.len())),
                    },
                    ValueRef::Null => (None, "NULL".into()),
                    ValueRef::Blob(b) => (None, format!("(Blob, {} Bytes)", b.len())),
                };
                let node = match enc {
                    Some(enc) => {
                        let id = fields.len();
                        fields.push(Field { span: 0..0, enc, path: String::new(), value: text.clone(), sql: Some(cell) });
                        Node { key: name.clone(), path: String::new(), kind: enc.kind(), value: Some(text), field: Some(id), children: Vec::new() }
                    }
                    None => Node::readonly(name.clone(), if text == "NULL" { NodeKind::Null } else { NodeKind::Other }, text),
                };
                rnode.children.push(node);
            }
            tnode.children.push(rnode);
        }
        root.children.push(tnode);
    }
    drop(conn);
    super::finalize(&mut root, &mut fields);
    Ok((root, fields, warnings))
}

/// Führt die Änderungen auf einer Kopie aus und liefert die neue Datenbankdatei.
pub(crate) fn apply(body: &[u8], edits: &[(SqlCell, FieldEnc, String)]) -> Result<Vec<u8>, String> {
    let tmp = TempDb::new(body)?;
    {
        let conn = Connection::open(&tmp.0).map_err(|e| e.to_string())?;
        for (cell, enc, value) in edits {
            let sql = format!("UPDATE {} SET {} = ?1 WHERE rowid = ?2", quote(&cell.table), quote(&cell.column));
            let t = value.trim();
            let changed = match enc {
                FieldEnc::SqlInt => conn.execute(&sql, rusqlite::params![t.parse::<i64>().map_err(|e| e.to_string())?, cell.rowid]),
                FieldEnc::SqlReal => conn.execute(&sql, rusqlite::params![t.parse::<f64>().map_err(|e| e.to_string())?, cell.rowid]),
                _ => conn.execute(&sql, rusqlite::params![value, cell.rowid]),
            }
            .map_err(|e| format!("{}.{}: {e}", cell.table, cell.column))?;
            if changed != 1 {
                return Err(format!("{}.{}: Zeile {} nicht gefunden", cell.table, cell.column, cell.rowid));
            }
        }
        conn.close().map_err(|(_, e)| e.to_string())?;
    }
    std::fs::read(&tmp.0).map_err(|e| e.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample_db() -> Vec<u8> {
        let tmp = TempDb::new(&[]).unwrap();
        let _ = std::fs::remove_file(&tmp.0);
        let conn = Connection::open(&tmp.0).unwrap();
        conn.execute_batch(
            "CREATE TABLE player (name TEXT, gold INTEGER, speed REAL);
             INSERT INTO player VALUES ('Held', 500, 2.5);
             CREATE TABLE flags (k TEXT PRIMARY KEY, v INTEGER) WITHOUT ROWID;",
        )
        .unwrap();
        drop(conn);
        std::fs::read(&tmp.0).unwrap()
    }

    #[test]
    fn read_and_update() {
        let db = sample_db();
        let (_, fields, warnings) = parse(&db).unwrap();
        assert!(warnings.iter().any(|w| w.contains("flags")), "{warnings:?}");
        let gold = fields.iter().find(|f| f.path == "player[1].gold").unwrap();
        assert_eq!(gold.value, "500");
        let new = apply(&db, &[(gold.sql.clone().unwrap(), FieldEnc::SqlInt, "9999".into())]).unwrap();
        let (_, fields2, _) = parse(&new).unwrap();
        assert_eq!(fields2.iter().find(|f| f.path == "player[1].gold").unwrap().value, "9999");
        assert_eq!(fields2.iter().find(|f| f.path == "player[1].name").unwrap().value, "Held");
    }
}
