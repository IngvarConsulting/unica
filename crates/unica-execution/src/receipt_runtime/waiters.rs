//! Notifications are hints. Only the receipt owner can return a Task snapshot.
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::Instant;
use unica_execution_contract::invocation::TaskId;

#[derive(Default)]
pub(super) struct TaskWaiters(Mutex<Vec<Arc<Listener>>>);

struct Listener {
    holder: TaskId,
    leader: TaskId,
    ready: mpsc::SyncSender<()>,
}

struct Subscription<'a> {
    waiters: &'a TaskWaiters,
    listener: Arc<Listener>,
    events: mpsc::Receiver<()>,
}

impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        self.waiters
            .listeners()
            .retain(|other| !Arc::ptr_eq(other, &self.listener));
    }
}

impl TaskWaiters {
    fn listeners(&self) -> MutexGuard<'_, Vec<Arc<Listener>>> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn subscribe(&self, holder: TaskId, leader: TaskId) -> Subscription<'_> {
        // Keep one pending wakeup even if publication races the initial read.
        let (ready, events) = mpsc::sync_channel(1);
        let listener = Arc::new(Listener {
            holder,
            leader,
            ready,
        });
        self.listeners().push(listener.clone());
        Subscription {
            waiters: self,
            listener,
            events,
        }
    }

    pub(super) fn wait<T, E>(
        &self,
        holder: TaskId,
        deadline: Instant,
        leader: impl Fn() -> TaskId,
        mut read: impl FnMut() -> Result<T, E>,
        terminal: impl Fn(&T) -> bool,
    ) -> Result<T, E> {
        while Instant::now() < deadline {
            let subscribed = self.subscribe(holder, leader());
            let state = read()?;
            if terminal(&state) || Instant::now() >= deadline {
                return Ok(state);
            }
            if leader() != subscribed.listener.leader {
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = subscribed.events.recv_timeout(remaining);
        }
        // Zero wait or timeout: include progress made during the wait.
        read()
    }

    fn notify(&self, matches: impl Fn(&Listener) -> bool) {
        for listener in self.listeners().iter().filter(|item| matches(item)) {
            // A full channel already guarantees a reread. Never block the publisher.
            let _ = listener.ready.try_send(());
        }
    }

    pub(super) fn completed(&self, task: TaskId) {
        self.notify(|listener| listener.leader == task || listener.holder == task);
    }

    pub(super) fn released(&self, holder: TaskId) {
        self.notify(|listener| listener.holder == holder);
    }

    pub(super) fn fail_stop(&self) {
        self.notify(|_| true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Duration;

    #[test]
    fn a_quiet_wait_reads_only_at_entry_and_timeout_and_returns_latest_progress() {
        let waiters = TaskWaiters::default();
        let task = TaskId::new();
        let mut reads = 0;
        let deadline = Instant::now() + Duration::from_millis(80);
        let progress = waiters.wait(
            task,
            deadline,
            || task,
            || {
                reads += 1;
                Ok::<_, ()>(reads)
            },
            |_| false,
        );
        assert!(Instant::now() >= deadline);
        assert_eq!(progress, Ok(2));
        assert!(waiters.listeners().is_empty());
        assert_eq!(
            waiters.wait(
                task,
                Instant::now(),
                || unreachable!(),
                || Ok::<_, ()>(3),
                |_| false
            ),
            Ok(3)
        );
    }

    #[test]
    fn completion_during_the_read_is_retained_and_wakes_every_holder() {
        let waiters = TaskWaiters::default();
        let leader = TaskId::new();
        let alias = TaskId::new();
        let (ready, registered) = mpsc::channel();
        std::thread::scope(|scope| {
            let deadline = Instant::now() + Duration::from_secs(5);
            for holder in [leader, alias] {
                let (resume, published) = mpsc::channel();
                let ready = &ready;
                let waiters = &waiters;
                scope.spawn(move || {
                    let mut reads = 0;
                    let result = waiters.wait(
                        holder,
                        deadline,
                        || leader,
                        || {
                            reads += 1;
                            if reads == 1 {
                                ready.send(resume.clone()).unwrap();
                                published.recv_timeout(Duration::from_secs(5)).unwrap();
                            }
                            Ok::<_, ()>(reads == 2)
                        },
                        |done| *done,
                    );
                    assert_eq!(result, Ok(true));
                    assert!(Instant::now() < deadline);
                });
            }
            let first = registered.recv_timeout(Duration::from_secs(5)).unwrap();
            let second = registered.recv_timeout(Duration::from_secs(5)).unwrap();
            waiters.completed(leader);
            first.send(()).unwrap();
            second.send(()).unwrap();
        });
        assert!(waiters.listeners().is_empty());
    }

    #[test]
    fn release_is_private_and_only_fail_stop_wakes_unrelated_tasks() {
        let waiters = TaskWaiters::default();
        let leader = TaskId::new();
        let first = waiters.subscribe(leader, leader);
        let other = waiters.subscribe(TaskId::new(), leader);
        let unrelated = TaskId::new();
        let third = waiters.subscribe(unrelated, unrelated);
        waiters.released(leader);
        assert_eq!(first.events.try_recv(), Ok(()));
        assert_eq!(other.events.try_recv(), Err(mpsc::TryRecvError::Empty));
        waiters.completed(leader);
        assert_eq!(other.events.try_recv(), Ok(()));
        assert_eq!(third.events.try_recv(), Err(mpsc::TryRecvError::Empty));
        waiters.fail_stop();
        assert_eq!(third.events.try_recv(), Ok(()));
    }

    #[test]
    fn changed_leader_resubscribes_and_a_failed_read_drops_the_listener() {
        let waiters = TaskWaiters::default();
        let holder = TaskId::new();
        let next = TaskId::new();
        let leader = Cell::new(holder);
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = waiters.wait(
            holder,
            deadline,
            || leader.get(),
            || {
                if leader.replace(next) == holder {
                    return Ok(false);
                }
                assert_eq!(waiters.listeners()[0].leader, next);
                Err("read failed")
            },
            |done| *done,
        );
        assert_eq!(result, Err("read failed"));
        assert!(waiters.listeners().is_empty());
    }
}
