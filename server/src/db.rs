//! Embedded SQLite database for users, emails, and license metadata (`data/license.db`).
//!
//! Uses `rusqlite` with the bundled SQLite engine and WAL mode so the activation server
//! ships as a single self-contained binary with zero external database daemon required.

use std::path::Path;

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRecord {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub notes: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LicenseMetaRecord {
    pub license_uuid: String,
    pub user_id: Option<String>,
    pub email: String,
    pub product_id: String,
    pub tier: String,
    pub created_at: i64,
}

pub struct UserDb {
    conn: Connection,
}

impl UserDb {
    /// Opens (or creates) `license.db` in `data_dir` with WAL mode and foreign keys enabled.
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(data_dir).map_err(|e| format!("create data_dir: {e}"))?;
        let db_path = data_dir.join("license.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("open sqlite {}: {e}", db_path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS users (
                 id           TEXT PRIMARY KEY,
                 email        TEXT NOT NULL UNIQUE COLLATE NOCASE,
                 display_name TEXT NOT NULL DEFAULT '',
                 notes        TEXT NOT NULL DEFAULT '',
                 created_at   INTEGER NOT NULL,
                 updated_at   INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS licenses_meta (
                 license_uuid TEXT PRIMARY KEY,
                 user_id      TEXT REFERENCES users(id) ON DELETE SET NULL,
                 email        TEXT NOT NULL DEFAULT '',
                 product_id   TEXT NOT NULL,
                 tier         TEXT NOT NULL,
                 created_at   INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);
             CREATE INDEX IF NOT EXISTS idx_licenses_email ON licenses_meta(email);",
        )
        .map_err(|e| format!("init sqlite schema: {e}"))?;
        Ok(Self { conn })
    }

    /// Creates or updates a user by email (case-insensitive) and returns the stored record.
    pub fn upsert_user(
        &self,
        email: &str,
        display_name: &str,
        notes: &str,
        now: i64,
    ) -> Result<UserRecord, String> {
        let email = email.trim().to_ascii_lowercase();
        if email.is_empty() || !email.contains('@') {
            return Err("valid email is required".to_string());
        }
        if let Some(existing) = self.find_by_email(&email)? {
            let new_name = if display_name.trim().is_empty() {
                existing.display_name.clone()
            } else {
                display_name.trim().to_string()
            };
            let new_notes = if notes.trim().is_empty() {
                existing.notes.clone()
            } else {
                notes.trim().to_string()
            };
            self.conn
                .execute(
                    "UPDATE users SET display_name = ?1, notes = ?2, updated_at = ?3 WHERE id = ?4",
                    params![new_name, new_notes, now, existing.id],
                )
                .map_err(|e| format!("update user: {e}"))?;
            return Ok(UserRecord {
                id: existing.id,
                email,
                display_name: new_name,
                notes: new_notes,
                created_at: existing.created_at,
                updated_at: now,
            });
        }

        let mut raw = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
        let id = format!(
            "{}-{}-{}-{}-{}",
            hex::encode(&raw[0..4]),
            hex::encode(&raw[4..6]),
            hex::encode(&raw[6..8]),
            hex::encode(&raw[8..10]),
            hex::encode(&raw[10..16])
        );
        self.conn
            .execute(
                "INSERT INTO users (id, email, display_name, notes, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, email, display_name.trim(), notes.trim(), now, now],
            )
            .map_err(|e| format!("insert user: {e}"))?;
        Ok(UserRecord {
            id,
            email,
            display_name: display_name.trim().to_string(),
            notes: notes.trim().to_string(),
            created_at: now,
            updated_at: now,
        })
    }

    pub fn find_by_email(&self, email: &str) -> Result<Option<UserRecord>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, email, display_name, notes, created_at, updated_at
                 FROM users WHERE email = ?1 COLLATE NOCASE",
            )
            .map_err(|e| format!("prepare find_by_email: {e}"))?;
        let mut rows = stmt
            .query(params![email.trim()])
            .map_err(|e| format!("query find_by_email: {e}"))?;
        if let Some(row) = rows.next().map_err(|e| format!("row: {e}"))? {
            Ok(Some(UserRecord {
                id: row.get(0).map_err(|e| e.to_string())?,
                email: row.get(1).map_err(|e| e.to_string())?,
                display_name: row.get(2).map_err(|e| e.to_string())?,
                notes: row.get(3).map_err(|e| e.to_string())?,
                created_at: row.get(4).map_err(|e| e.to_string())?,
                updated_at: row.get(5).map_err(|e| e.to_string())?,
            }))
        } else {
            Ok(None)
        }
    }

    /// Lists users filtered by optional substring search on email or display_name.
    pub fn list_users(&self, query: Option<&str>) -> Result<Vec<UserRecord>, String> {
        let pattern = format!("%{}%", query.unwrap_or("").trim());
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, email, display_name, notes, created_at, updated_at
                 FROM users
                 WHERE email LIKE ?1 OR display_name LIKE ?1 OR notes LIKE ?1
                 ORDER BY updated_at DESC
                 LIMIT 500",
            )
            .map_err(|e| format!("prepare list_users: {e}"))?;
        let rows = stmt
            .query_map(params![pattern], |row| {
                Ok(UserRecord {
                    id: row.get(0)?,
                    email: row.get(1)?,
                    display_name: row.get(2)?,
                    notes: row.get(3)?,
                    created_at: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            })
            .map_err(|e| format!("query list_users: {e}"))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn delete_user(&self, id: &str) -> Result<bool, String> {
        let n = self
            .conn
            .execute("DELETE FROM users WHERE id = ?1", params![id])
            .map_err(|e| format!("delete user: {e}"))?;
        Ok(n > 0)
    }

    pub fn user_count(&self) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM users", [], |row| row.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as usize
    }

    /// Links a newly issued license to a user email in SQLite (auto-creating the user if needed).
    pub fn record_license_link(
        &self,
        license_uuid: &str,
        email: &str,
        product_id: &str,
        tier: &str,
        now: i64,
    ) -> Result<(), String> {
        let user_id = if !email.trim().is_empty() && email.contains('@') {
            self.upsert_user(email, "", "", now).ok().map(|u| u.id)
        } else {
            None
        };
        self.conn
            .execute(
                "INSERT OR REPLACE INTO licenses_meta (license_uuid, user_id, email, product_id, tier, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![license_uuid, user_id, email.trim().to_ascii_lowercase(), product_id, tier, now],
            )
            .map_err(|e| format!("record_license_link: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn sqlite_users_crud_and_license_link() {
        let tmp = TempDir::new("sqlite-db");
        let db = UserDb::open(tmp.path()).unwrap();
        let u = db.upsert_user("Alice@Example.com", "Alice", "Pro buyer", 1000).unwrap();
        assert_eq!(u.email, "alice@example.com");
        assert_eq!(db.user_count(), 1);

        // Upsert updates existing email case-insensitively
        let u2 = db.upsert_user("alice@example.com", "Alice W.", "", 2000).unwrap();
        assert_eq!(u2.id, u.id);
        assert_eq!(u2.display_name, "Alice W.");
        assert_eq!(u2.notes, "Pro buyer");

        db.record_license_link("lic-1", "bob@example.com", "supercopy", "pro", 3000).unwrap();
        assert_eq!(db.user_count(), 2);

        let found = db.list_users(Some("bob")).unwrap();
        assert_eq!(found.len(), 1);
        assert!(db.delete_user(&found[0].id).unwrap());
        assert_eq!(db.user_count(), 1);
    }
}
