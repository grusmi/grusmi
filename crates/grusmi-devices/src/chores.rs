use std::sync::Arc;
use std::thread;

use tokio::sync::watch;

#[derive(Clone, Default)]
pub(crate) struct Chores(Arc<watch::Sender<usize>>);

struct Begun(Chores);

impl Drop for Begun {
    fn drop(&mut self) {
        self.0.0.send_modify(|count| *count -= 1);
    }
}

impl Chores {
    pub(crate) fn start(&self, work: impl FnOnce() + Send + 'static) {
        self.0.send_modify(|count| *count += 1);
        let begun = Begun(self.clone());
        thread::spawn(move || {
            work();
            drop(begun);
        });
    }

    pub(crate) async fn done(&self) {
        let _ = self.0.subscribe().wait_for(|count| *count == 0).await;
    }
}
