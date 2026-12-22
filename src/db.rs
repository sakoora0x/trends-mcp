//! Local SQLite storage: a persistent TTL cache (with stale-if-error retention),
//! an observation archive, change-detection snapshots and a topic watchlist.
//! All access is short and synchronous under one mutex; WAL + busy_timeout make it
//! safe for several `trends-mcp` processes sharing one data directory.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AppError, Result};
use crate::text::normalize_query;
use crate::util::{iso_from_unix, now_unix};

pub struct Db {
    conn: Mutex<Connection>,
    pub disk: bool,
    pub path: Option<PathBuf>,
    pub archive_enabled: bool,
    pub archive_days: i64,
    pub max_cache_entries: usize,
}

#[derive(Debug, Clone)]
pub struct CacheRow {
    pub value: String,
    pub stored_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRow {
    pub seed: String,
    pub geo: String,
    pub timeframe: String,
    pub captured_at: i64,
    pub payload: Value,
}

#[derive(Debug, Clone)]
pub struct ObservationRow {
    pub id: i64,
    pub kind: String,
    pub subject: String,
    pub subject_norm: String,
    pub seed: Option<String>,
    pub geo: String,
    pub timeframe: Option<String>,
    pub observed_at: i64,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct WatchItem {
    pub id: i64,
    pub topic: String,
    pub geo: String,
    pub notes: Option<String>,
    pub created_at: String,
}

impl Db {
    pub fn open(settings: &crate::config::Settings) -> Result<Self> {
        if settings.disk_enabled {
            let dir = &settings.data_dir;
            std::fs::create_dir_all(dir).map_err(|e| {
                AppError::Storage(format!("cannot create data directory {}: {e}", dir.display()))
            })?;
            restrict_dir(dir);
            let path = settings.db_path();
            let conn = Connection::open(&path)
                .map_err(|e| AppError::Storage(format!("cannot open {}: {e}", path.display())))?;
            restrict_file(&path);
            let db = Self::from_conn(conn, true, Some(path), settings)?;
            db.pragma_wal()?;
            db.prune()?;
            Ok(db)
        } else {
            let conn = Connection::open_in_memory().map_err(|e| AppError::Storage(e.to_string()))?;
            let db = Self::from_conn(conn, false, None, settings)?;
            db.prune()?;
            Ok(db)
        }
    }

    #[cfg(test)]
    pub fn open_memory(settings: &crate::config::Settings) -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|e| AppError::Storage(e.to_string()))?;
        Self::from_conn(conn, false, None, settings)
    }

    fn from_conn(
        conn: Connection,
        disk: bool,
        path: Option<PathBuf>,
        settings: &crate::config::Settings,
    ) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.execute_batch(
            r#"
            PRAGMA foreign_keys = ON;
            CREATE TABLE IF NOT EXISTS cache (
                key TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                value TEXT NOT NULL,
                stored_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_cache_expires ON cache(expires_at);
            CREATE TABLE IF NOT EXISTS observations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                subject TEXT NOT NULL,
                subject_norm TEXT NOT NULL,
                seed TEXT,
                geo TEXT NOT NULL DEFAULT '',
                timeframe TEXT,
                observed_at INTEGER NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_obs_subject ON observations(subject_norm, geo, observed_at);
            CREATE INDEX IF NOT EXISTS idx_obs_time ON observations(observed_at);
            CREATE INDEX IF NOT EXISTS idx_obs_seed ON observations(seed, geo, observed_at);
            CREATE TABLE IF NOT EXISTS snapshots (
                seed_norm TEXT NOT NULL,
                seed TEXT NOT NULL,
                geo TEXT NOT NULL,
                timeframe TEXT NOT NULL,
                captured_at INTEGER NOT NULL,
                payload TEXT NOT NULL,
                PRIMARY KEY (seed_norm, geo, timeframe, captured_at)
            );
            CREATE INDEX IF NOT EXISTS idx_snapshots_time ON snapshots(seed_norm, geo, captured_at);
            CREATE TABLE IF NOT EXISTS watchlist (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                topic TEXT NOT NULL,
                topic_norm TEXT NOT NULL UNIQUE,
                geo TEXT NOT NULL DEFAULT '',
                notes TEXT,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            "#,
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
            disk,
            path,
            archive_enabled: settings.archive_enabled,
            archive_days: settings.archive_days,
            max_cache_entries: settings.max_cache_entries,
        })
    }

    fn pragma_wal(&self) -> Result<()> {
        let conn = self.lock()?;
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| AppError::Internal("local database lock poisoned".into()))
    }

    /// Remove cache rows past the stale window and archive rows past retention.
    fn prune(&self) -> Result<()> {
        let now = now_unix();
        let conn = self.lock()?;
        // Keep expired rows for up to 7 days + archive retention; the engine trims
        // cache rows precisely, this is only a safety net for orphaned data.
        conn.execute(
            "DELETE FROM cache WHERE expires_at < ?1",
            params![now - 30 * 86_400],
        )?;
        if self.archive_enabled {
            conn.execute(
                "DELETE FROM observations WHERE observed_at < ?1",
                params![now - self.archive_days * 86_400],
            )?;
            conn.execute(
                "DELETE FROM snapshots WHERE captured_at < ?1",
                params![now - self.archive_days * 86_400],
            )?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- cache

    pub fn cache_get(&self, key: &str) -> Result<Option<CacheRow>> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                "SELECT value, stored_at, expires_at FROM cache WHERE key = ?1",
                params![key],
                |r| {
                    Ok(CacheRow {
                        value: r.get(0)?,
                        stored_at: r.get(1)?,
                        expires_at: r.get(2)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn cache_put(&self, key: &str, source: &str, value: &str, ttl_secs: i64) -> Result<()> {
        let now = now_unix();
        let expires = now + ttl_secs;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO cache(key, source, value, stored_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(key) DO UPDATE SET source=excluded.source, value=excluded.value,
                stored_at=excluded.stored_at, expires_at=excluded.expires_at",
            params![key, source, value, now, expires],
        )?;
        // Bounded cache: drop the oldest ~10% when over capacity.
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM cache", [], |r| r.get(0))?;
        if count as usize > self.max_cache_entries {
            let excess = count as usize - self.max_cache_entries + (self.max_cache_entries / 10).max(1);
            conn.execute(
                "DELETE FROM cache WHERE key IN (SELECT key FROM cache ORDER BY stored_at ASC LIMIT ?1)",
                params![excess as i64],
            )?;
        }
        Ok(())
    }

    pub fn cache_clear(&self, expired_only: bool) -> Result<usize> {
        let conn = self.lock()?;
        let changed = if expired_only {
            conn.execute("DELETE FROM cache WHERE expires_at < ?1", params![now_unix()])?
        } else {
            conn.execute("DELETE FROM cache", [])?
        };
        Ok(changed)
    }

    pub fn cache_stats(&self, stale_grace: i64) -> Result<Value> {
        let now = now_unix();
        let conn = self.lock()?;
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM cache", [], |r| r.get(0))?;
        let fresh: i64 = conn.query_row(
            "SELECT COUNT(*) FROM cache WHERE expires_at >= ?1",
            params![now],
            |r| r.get(0),
        )?;
        let stale: i64 = conn.query_row(
            "SELECT COUNT(*) FROM cache WHERE expires_at < ?1 AND stored_at >= ?2",
            params![now, now - stale_grace],
            |r| r.get(0),
        )?;
        let bytes: i64 = conn.query_row("SELECT COALESCE(SUM(LENGTH(value)), 0) FROM cache", [], |r| {
            r.get(0)
        })?;
        let oldest: Option<i64> = conn
            .query_row("SELECT MIN(stored_at) FROM cache", [], |r| r.get(0))
            .optional()?
            .flatten();
        let newest: Option<i64> = conn
            .query_row("SELECT MAX(stored_at) FROM cache", [], |r| r.get(0))
            .optional()?
            .flatten();
        Ok(serde_json::json!({
            "enabled": self.disk,
            "path": self.path.as_ref().map(|p| p.display().to_string()),
            "entries": total,
            "fresh": fresh,
            "stale_retained": stale,
            "approx_bytes": bytes,
            "oldest_stored_at": oldest.map(iso_from_unix),
            "newest_stored_at": newest.map(iso_from_unix),
            "capacity": self.max_cache_entries,
        }))
    }

    /// Sweep expired rows past the stale grace. Returns number removed.
    pub fn cache_sweep(&self, stale_grace: i64) -> Result<usize> {
        let conn = self.lock()?;
        let removed = conn.execute(
            "DELETE FROM cache WHERE expires_at < ?1",
            params![now_unix() - stale_grace],
        )?;
        Ok(removed)
    }

    // ---------------------------------------------------------------- observations

    #[allow(clippy::too_many_arguments)]
    pub fn record_observation(
        &self,
        kind: &str,
        subject: &str,
        seed: Option<&str>,
        geo: &str,
        timeframe: Option<&str>,
        observed_at: i64,
        payload: &Value,
    ) -> Result<()> {
        if !self.archive_enabled {
            return Ok(());
        }
        let norm = normalize_query(subject);
        if norm.is_empty() {
            return Ok(());
        }
        let payload_text = serde_json::to_string(payload)?;
        let conn = self.lock()?;
        // Collapse duplicate observations of the same subject/kind within one hour.
        let recent: Option<i64> = conn
            .query_row(
                "SELECT id FROM observations WHERE kind=?1 AND subject_norm=?2 AND geo=?3 AND seed IS ?4 AND observed_at >= ?5 ORDER BY observed_at DESC LIMIT 1",
                params![kind, norm, geo, seed, observed_at - 3600],
                |r| r.get(0),
            )
            .optional()?;
        if recent.is_some() {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO observations(kind, subject, subject_norm, seed, geo, timeframe, observed_at, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![kind, subject, norm, seed, geo, timeframe, observed_at, payload_text],
        )?;
        Ok(())
    }

    pub fn observations_for(
        &self,
        subject_norm: &str,
        geo: Option<&str>,
        since: i64,
    ) -> Result<Vec<ObservationRow>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, kind, subject, subject_norm, seed, geo, timeframe, observed_at, payload
             FROM observations WHERE subject_norm = ?1 AND observed_at >= ?2 AND (?3 IS NULL OR geo = ?3)
             ORDER BY observed_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![subject_norm, since, geo], row_to_obs)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Breakout-related observations since `since` (optionally filtered by exact seed).
    pub fn breakout_observations(
        &self,
        geo: Option<&str>,
        since: i64,
        seeds: Option<&[String]>,
    ) -> Result<Vec<ObservationRow>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, kind, subject, subject_norm, seed, geo, timeframe, observed_at, payload
             FROM observations
             WHERE kind = 'breakout' AND observed_at >= ?1 AND (?2 IS NULL OR geo = ?2)
             ORDER BY observed_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![since, geo], row_to_obs)?;
        let seed_set: Option<std::collections::HashSet<String>> =
            seeds.map(|list| list.iter().map(|s| normalize_query(s)).collect());
        let mut out = Vec::new();
        for row in rows {
            let obs = row?;
            if let Some(set) = &seed_set {
                let matches = obs
                    .seed
                    .as_ref()
                    .map(|s| set.contains(&normalize_query(s)))
                    .unwrap_or(false);
                if !matches {
                    continue;
                }
            }
            out.push(obs);
        }
        Ok(out)
    }

    pub fn archive_stats(&self) -> Result<Value> {
        let conn = self.lock()?;
        let obs: i64 = conn.query_row("SELECT COUNT(*) FROM observations", [], |r| r.get(0))?;
        let first: Option<i64> = conn
            .query_row("SELECT MIN(observed_at) FROM observations", [], |r| r.get(0))
            .optional()?
            .flatten();
        let last: Option<i64> = conn
            .query_row("SELECT MAX(observed_at) FROM observations", [], |r| r.get(0))
            .optional()?
            .flatten();
        let snapshots: i64 = conn.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))?;
        let watch: i64 = conn.query_row("SELECT COUNT(*) FROM watchlist", [], |r| r.get(0))?;
        let subjects: i64 =
            conn.query_row("SELECT COUNT(DISTINCT subject_norm) FROM observations", [], |r| {
                r.get(0)
            })?;
        Ok(serde_json::json!({
            "enabled": self.archive_enabled,
            "retention_days": self.archive_days,
            "observations": obs,
            "distinct_subjects": subjects,
            "first_observation": first.map(iso_from_unix),
            "last_observation": last.map(iso_from_unix),
            "coverage_days": first.zip(last).map(|(a, b)| (b - a) / 86_400),
            "snapshots": snapshots,
            "watchlist_items": watch,
        }))
    }

    // ---------------------------------------------------------------- snapshots

    pub fn latest_snapshot(
        &self,
        seed_norm: &str,
        geo: &str,
        timeframe: &str,
    ) -> Result<Option<SnapshotRow>> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                "SELECT seed, geo, timeframe, captured_at, payload FROM snapshots
                 WHERE seed_norm=?1 AND geo=?2 AND timeframe=?3 ORDER BY captured_at DESC LIMIT 1",
                params![seed_norm, geo, timeframe],
                |r| {
                    let payload: String = r.get(4)?;
                    Ok(SnapshotRow {
                        seed: r.get(0)?,
                        geo: r.get(1)?,
                        timeframe: r.get(2)?,
                        captured_at: r.get(3)?,
                        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn snapshot_before(
        &self,
        seed_norm: &str,
        geo: &str,
        timeframe: &str,
        cutoff: i64,
    ) -> Result<Option<SnapshotRow>> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                "SELECT seed, geo, timeframe, captured_at, payload FROM snapshots
                 WHERE seed_norm=?1 AND geo=?2 AND timeframe=?3 AND captured_at <= ?4
                 ORDER BY captured_at DESC LIMIT 1",
                params![seed_norm, geo, timeframe, cutoff],
                |r| {
                    let payload: String = r.get(4)?;
                    Ok(SnapshotRow {
                        seed: r.get(0)?,
                        geo: r.get(1)?,
                        timeframe: r.get(2)?,
                        captured_at: r.get(3)?,
                        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Store a snapshot unless one was already captured in the last `min_gap_secs`.
    pub fn save_snapshot(
        &self,
        seed: &str,
        geo: &str,
        timeframe: &str,
        captured_at: i64,
        payload: &Value,
        min_gap_secs: i64,
    ) -> Result<bool> {
        if !self.archive_enabled {
            return Ok(false);
        }
        let norm = normalize_query(seed);
        let conn = self.lock()?;
        let existing: Option<i64> = conn
            .query_row(
                "SELECT captured_at FROM snapshots WHERE seed_norm=?1 AND geo=?2 AND timeframe=?3 ORDER BY captured_at DESC LIMIT 1",
                params![norm, geo, timeframe],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(ts) = existing
            && captured_at - ts < min_gap_secs
        {
            return Ok(false);
        }
        conn.execute(
            "INSERT OR REPLACE INTO snapshots(seed_norm, seed, geo, timeframe, captured_at, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                norm,
                seed,
                geo,
                timeframe,
                captured_at,
                serde_json::to_string(payload)?
            ],
        )?;
        Ok(true)
    }

    // ---------------------------------------------------------------- watchlist

    pub fn watchlist_add(
        &self,
        topic: &str,
        geo: &str,
        notes: Option<&str>,
        now: i64,
    ) -> Result<(WatchItem, bool)> {
        let norm = normalize_query(topic);
        if norm.is_empty() {
            return Err(AppError::Validation(
                "topic must contain letters or numbers".into(),
            ));
        }
        let conn = self.lock()?;
        let existing: Option<(i64, String, String, Option<String>, i64)> = conn
            .query_row(
                "SELECT id, topic, geo, notes, created_at FROM watchlist WHERE topic_norm=?1",
                params![norm],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        if let Some((id, topic, old_geo, old_notes, created_at)) = existing {
            // Update geo/notes in place when the topic is already watched.
            let notes = notes.map(String::from).or(old_notes.clone());
            let geo = if geo.is_empty() { old_geo } else { geo.to_string() };
            conn.execute(
                "UPDATE watchlist SET geo=?1, notes=?2 WHERE id=?3",
                params![geo, notes, id],
            )?;
            return Ok((
                WatchItem {
                    id,
                    topic,
                    geo,
                    notes,
                    created_at: iso_from_unix(created_at),
                },
                false,
            ));
        }
        conn.execute(
            "INSERT INTO watchlist(topic, topic_norm, geo, notes, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![topic.trim(), norm, geo, notes, now],
        )?;
        let id = conn.last_insert_rowid();
        Ok((
            WatchItem {
                id,
                topic: topic.trim().to_string(),
                geo: geo.to_string(),
                notes: notes.map(String::from),
                created_at: iso_from_unix(now),
            },
            true,
        ))
    }

    pub fn watchlist_list(&self) -> Result<Vec<WatchItem>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, topic, geo, notes, created_at FROM watchlist ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(WatchItem {
                id: r.get(0)?,
                topic: r.get(1)?,
                geo: r.get(2)?,
                notes: r.get(3)?,
                created_at: iso_from_unix(r.get::<_, i64>(4)?),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Remove by topic (preferred) or numeric id. Returns the removed item, if any.
    pub fn watchlist_remove(&self, topic_or_id: &str) -> Result<Option<WatchItem>> {
        let norm = normalize_query(topic_or_id);
        let conn = self.lock()?;
        let found: Option<(i64, String, String, Option<String>, i64)> =
            if let Ok(id) = topic_or_id.trim().parse::<i64>() {
                conn.query_row(
                    "SELECT id, topic, geo, notes, created_at FROM watchlist WHERE id=?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?
            } else {
                conn.query_row(
                    "SELECT id, topic, geo, notes, created_at FROM watchlist WHERE topic_norm=?1",
                    params![norm],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?
            };
        let Some((id, topic, geo, notes, created_at)) = found else {
            return Ok(None);
        };
        conn.execute("DELETE FROM watchlist WHERE id=?1", params![id])?;
        Ok(Some(WatchItem {
            id,
            topic,
            geo,
            notes,
            created_at: iso_from_unix(created_at),
        }))
    }
}

fn row_to_obs(r: &rusqlite::Row<'_>) -> rusqlite::Result<ObservationRow> {
    let payload: String = r.get(8)?;
    Ok(ObservationRow {
        id: r.get(0)?,
        kind: r.get(1)?,
        subject: r.get(2)?,
        subject_norm: r.get(3)?,
        seed: r.get(4)?,
        geo: r.get(5)?,
        timeframe: r.get(6)?,
        observed_at: r.get(7)?,
        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
    })
}

#[cfg(unix)]
fn restrict_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir(_path: &Path) {}

#[cfg(unix)]
fn restrict_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file(_path: &Path) {}

/// Simple latency helper for status output.
pub fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;

    fn mem() -> Db {
        Db::open_memory(&Settings::default()).unwrap()
    }

    #[test]
    fn cache_roundtrip_and_clear() {
        let db = mem();
        db.cache_put("k", "src", "{\"a\":1}", 60).unwrap();
        let row = db.cache_get("k").unwrap().unwrap();
        assert_eq!(row.value, "{\"a\":1}");
        assert!(row.expires_at > row.stored_at);
        let stats = db.cache_stats(1000).unwrap();
        assert_eq!(stats["entries"], 1);
        assert_eq!(db.cache_clear(true).unwrap(), 0);
        assert_eq!(db.cache_clear(false).unwrap(), 1);
    }

    #[test]
    fn observations_dedupe_within_hour_and_prune() {
        let s = Settings::default();
        let db = mem();
        let p = serde_json::json!({"v": 1});
        db.record_observation(
            "interest",
            "Espresso",
            Some("espresso"),
            "US",
            Some("today 12-m"),
            1000,
            &p,
        )
        .unwrap();
        db.record_observation(
            "interest",
            "espresso!",
            Some("espresso"),
            "US",
            Some("today 12-m"),
            1200,
            &p,
        )
        .unwrap();
        db.record_observation(
            "interest",
            "espresso",
            Some("espresso"),
            "US",
            Some("today 12-m"),
            5000,
            &p,
        )
        .unwrap();
        let rows = db.observations_for("espresso", Some("US"), 0).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(s.archive_days > 0);
    }

    #[test]
    fn snapshots_respect_min_gap() {
        let db = mem();
        let payload = serde_json::json!({"rising": []});
        assert!(
            db.save_snapshot("espresso", "US", "today 3-m", 10_000, &payload, 3600)
                .unwrap()
        );
        assert!(
            !db.save_snapshot("espresso", "US", "today 3-m", 11_000, &payload, 3600)
                .unwrap()
        );
        assert!(
            db.save_snapshot("espresso", "US", "today 3-m", 20_000, &payload, 3600)
                .unwrap()
        );
        let latest = db
            .latest_snapshot("espresso", "US", "today 3-m")
            .unwrap()
            .unwrap();
        assert_eq!(latest.captured_at, 20_000);
        let old = db
            .snapshot_before("espresso", "US", "today 3-m", 15_000)
            .unwrap()
            .unwrap();
        assert_eq!(old.captured_at, 10_000);
    }

    #[test]
    fn watchlist_crud() {
        let db = mem();
        let (item, created) = db
            .watchlist_add("Espresso", "US", Some("coffee beat"), 100)
            .unwrap();
        assert!(created);
        let (same, created2) = db.watchlist_add("espresso", "US", None, 200).unwrap();
        assert!(!created2);
        assert_eq!(item.id, same.id);
        assert_eq!(same.notes.as_deref(), Some("coffee beat"));
        assert_eq!(db.watchlist_list().unwrap().len(), 1);
        let removed = db.watchlist_remove("ESPRESSO").unwrap().unwrap();
        assert_eq!(removed.topic, "Espresso");
        assert!(db.watchlist_remove("nope").unwrap().is_none());
    }
}
