//! One writer's view of a run: the folded state plus how much of the log it has seen.

use arena_core::{Event, RunId, RunState};

use crate::{Store, StoreError};

pub struct Journal {
    store: Store,
    state: RunState,
    seen: usize,
}

impl Journal {
    pub async fn create(store: Store, run: RunId, started: Event) -> Result<Self, StoreError> {
        let state = RunState::start(run, &started)?;
        store.append(run, 0, &started).await?;
        Ok(Self {
            store,
            state,
            seen: 1,
        })
    }

    pub async fn open(store: Store, run: RunId) -> Result<Self, StoreError> {
        let events = store.load(run).await?;
        if events.is_empty() {
            return Err(StoreError::UnknownRun(run));
        }
        let state = RunState::replay(run, &events)?;
        Ok(Self {
            store,
            state,
            seen: events.len(),
        })
    }

    pub fn state(&self) -> &RunState {
        &self.state
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Number of events this view includes.
    pub fn version(&self) -> usize {
        self.seen
    }

    /// Checks the event against the state, commits it, and only then lets it count.
    pub async fn record(&mut self, event: Event) -> Result<(), StoreError> {
        let mut next = self.state.clone();
        next.apply(&event)?;
        self.store.append(self.state.id, self.seen, &event).await?;
        self.state = next;
        self.seen += 1;
        Ok(())
    }
}
