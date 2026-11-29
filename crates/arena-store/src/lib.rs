//! Append-only event log and content-addressed artifacts in SQLite.
//!
//! Every append names the number of events the writer has seen. Two processes that act on the
//! same state therefore cannot both succeed, which is what keeps approvals single-use across
//! processes.

mod journal;

use std::{path::Path, time::Duration};

use arena_core::{ArtifactId, Event, RunId};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

pub use journal::Journal;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("cannot prepare the database file: {0}")]
    Io(#[from] std::io::Error),
    #[error("stored event is not readable: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("someone else wrote to the run first")]
    Conflict,
    #[error("no run with id {0}")]
    UnknownRun(RunId),
    #[error("artifact {0} is missing or does not match its hash")]
    BadArtifact(ArtifactId),
    #[error(transparent)]
    Transition(#[from] arena_core::TransitionError),
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS events (
  seq         INTEGER PRIMARY KEY,
  run_id      TEXT NOT NULL,
  run_seq     INTEGER NOT NULL,
  ts          TEXT NOT NULL,
  kind        TEXT NOT NULL,
  approval_id TEXT,
  payload     TEXT NOT NULL,
  UNIQUE (run_id, run_seq)
);
-- Each approval is requested, resolved and consumed at most once.
CREATE UNIQUE INDEX IF NOT EXISTS events_approval ON events (approval_id, kind)
  WHERE approval_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS artifacts (
  id      TEXT PRIMARY KEY,
  content BLOB NOT NULL
);";

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    /// Opens or creates the database. It holds the approvals, so it is readable by its owner only
    /// and must stay out of reach of every tool and sandbox.
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        let mut file = std::fs::OpenOptions::new();
        file.append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
        file.open(path)?;

        let options = SqliteConnectOptions::new()
            .filename(path)
            .journal_mode(SqliteJournalMode::Wal)
            // An event must be on disk before its effect counts.
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        sqlx::raw_sql(SCHEMA).execute(&pool).await?;
        Ok(Self { pool })
    }

    /// Appends after exactly `seen` events, or fails with [`StoreError::Conflict`].
    /// Callers go through [`Journal`], which also checks that the event is legal.
    async fn append(&self, run: RunId, seen: usize, event: &Event) -> Result<(), StoreError> {
        let result = sqlx::query(
            "INSERT INTO events (run_id, run_seq, ts, kind, approval_id, payload)
             SELECT ?1, ?2 + 1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?3, ?4, ?5
             WHERE (SELECT COUNT(*) FROM events WHERE run_id = ?1) = ?2",
        )
        .bind(run.to_string())
        .bind(seen as i64)
        .bind(event.kind())
        .bind(event.approval_id().map(|id| id.to_string()))
        .bind(serde_json::to_string(event)?)
        .execute(&self.pool)
        .await;
        match result {
            Ok(done) if done.rows_affected() == 1 => Ok(()),
            Ok(_) => Err(StoreError::Conflict),
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Err(StoreError::Conflict),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn load(&self, run: RunId) -> Result<Vec<Event>, StoreError> {
        sqlx::query("SELECT payload FROM events WHERE run_id = ? ORDER BY run_seq")
            .bind(run.to_string())
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|row| Ok(serde_json::from_str(row.try_get::<&str, _>("payload")?)?))
            .collect()
    }

    /// Run ids, oldest first.
    pub async fn runs(&self) -> Result<Vec<RunId>, StoreError> {
        let rows = sqlx::query("SELECT run_id FROM events WHERE run_seq = 1 ORDER BY seq")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .iter()
            .filter_map(|row| row.try_get::<&str, _>("run_id").ok()?.parse().ok())
            .collect())
    }

    pub async fn put_artifact(&self, content: &[u8]) -> Result<ArtifactId, StoreError> {
        let id = ArtifactId::of(content);
        sqlx::query("INSERT OR IGNORE INTO artifacts (id, content) VALUES (?, ?)")
            .bind(id.to_string())
            .bind(content)
            .execute(&self.pool)
            .await?;
        Ok(id)
    }

    /// Verifies the content against its id, so what was approved is what is read back.
    pub async fn artifact(&self, id: ArtifactId) -> Result<Vec<u8>, StoreError> {
        let row = sqlx::query("SELECT content FROM artifacts WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        let content: Option<Vec<u8>> = row.map(|r| r.try_get("content")).transpose()?;
        content
            .filter(|c| ArtifactId::of(c) == id)
            .ok_or(StoreError::BadArtifact(id))
    }
}

#[cfg(test)]
mod tests {
    use arena_core::{Budget, Outcome, Phase};

    use super::*;

    fn temp() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("arena-store-{}.db", RunId::generate()))
    }

    fn started() -> Event {
        Event::RunStarted {
            goal: "g".into(),
            model: "default".into(),
            budget: Budget {
                max_tokens: 1,
                max_llm_steps: 1,
                max_revisions: 1,
            },
        }
    }

    fn failed() -> Event {
        Event::RunFinished {
            outcome: Outcome::Failed { reason: "r".into() },
        }
    }

    #[tokio::test]
    async fn events_survive_reopening_and_stale_writers_lose() {
        let path = temp();
        let run = RunId::generate();
        let store = Store::open(&path).await.unwrap();
        let mut first = Journal::create(store.clone(), run, started())
            .await
            .unwrap();
        let mut second = Journal::open(store, run).await.unwrap();
        first.record(failed()).await.unwrap();
        assert!(matches!(
            second.record(failed()).await,
            Err(StoreError::Conflict)
        ));

        let reopened = Journal::open(Store::open(&path).await.unwrap(), run)
            .await
            .unwrap();
        assert!(matches!(reopened.state().phase, Phase::Finished { .. }));
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn a_tampered_artifact_is_refused() {
        let path = temp();
        let store = Store::open(&path).await.unwrap();
        let id = store.put_artifact(b"plan").await.unwrap();
        assert_eq!(store.artifact(id).await.unwrap(), b"plan");
        sqlx::query("UPDATE artifacts SET content = 'evil'")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(matches!(
            store.artifact(id).await,
            Err(StoreError::BadArtifact(_))
        ));
        std::fs::remove_file(path).unwrap();
    }
}
