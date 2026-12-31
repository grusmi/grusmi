use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    pub each: usize,
    pub total: usize,
}

type Taken = Arc<Mutex<BTreeMap<u32, usize>>>;

#[derive(Clone)]
pub(crate) struct Room {
    limit: Option<Limit>,
    taken: Taken,
}

pub struct Seat {
    uid: u32,
    taken: Taken,
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = taken.get_mut(&self.uid) {
            *count -= 1;
            if *count == 0 {
                taken.remove(&self.uid);
            }
        }
    }
}

impl Room {
    pub(crate) fn new(limit: Option<Limit>) -> Room {
        Room {
            limit,
            taken: Arc::default(),
        }
    }

    pub(crate) fn take(&self, uid: u32) -> Option<Seat> {
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        let own = taken.get(&uid).copied().unwrap_or_default();
        if self
            .limit
            .is_some_and(|limit| own >= limit.each || taken.values().sum::<usize>() >= limit.total)
        {
            return None;
        }
        taken.insert(uid, own + 1);
        Some(Seat {
            uid,
            taken: Arc::clone(&self.taken),
        })
    }
}

#[derive(Clone)]
pub(crate) struct Turns {
    each: usize,
    queues: Arc<Mutex<BTreeMap<u32, Arc<Semaphore>>>>,
}

impl Turns {
    pub(crate) fn new(each: usize) -> Turns {
        Turns {
            each,
            queues: Arc::default(),
        }
    }

    pub(crate) async fn wait(&self, uid: u32) -> Option<OwnedSemaphorePermit> {
        let queue = {
            let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
            queues.retain(|_, queue| Arc::strong_count(queue) > 1);
            let queue = queues
                .entry(uid)
                .or_insert_with(|| Arc::new(Semaphore::new(self.each)));
            Arc::clone(queue)
        };
        queue.acquire_owned().await.ok()
    }
}
