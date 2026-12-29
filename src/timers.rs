//! Delayed actions of a session, e.g. for \<send\> with a delay.

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::Duration;

use crate::common::{error, monotonic_time};

type Action = Box<dyn FnOnce() + Send>;

/// Time and a unique number. Actions with the same time are executed in the order they were added.
type Key = (Duration, u64);

#[derive(Default)]
struct State {
    actions: BTreeMap<Key, Action>,
    last_number: u64,
    has_thread: bool,
    is_closed: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Main function of the thread.
    fn execute_until_closed(&self) {
        let mut state = self.state();
        while !state.is_closed {
            let now = monotonic_time();
            state = match state.actions.first_key_value().map(|(key, _)| key.0) {
                None => self.changed.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(time) if time > now => {
                    self.changed
                        .wait_timeout(state, time - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                Some(_) => {
                    let action = state.actions.pop_first();
                    // Actions possibly add or cancel other actions.
                    drop(state);
                    if let Some((_, action)) = action {
                        // Already reported, the other actions are still needed.
                        let _ = catch_unwind(AssertUnwindSafe(action));
                    }
                    self.state()
                }
            };
        }
    }
}

/// The delayed actions of one session. They are discarded if this object is dropped.\
/// The actions are executed by an own thread that is started with the first one. If the session is
/// driven by a [host](crate::host_loop::HostLoop), no thread is needed.
#[derive(Default)]
pub struct Timers {
    shared: Arc<Shared>,
    is_driven_by_host: bool,
}

impl Timers {
    pub fn new() -> Timers {
        Timers::default()
    }

    /// The owner has to call [execute_next](Self::execute_next), no thread is started.
    pub(crate) fn set_driven_by_host(&mut self) {
        self.is_driven_by_host = true;
    }

    /// Executes the action after the delay, if the returned guard is not dropped before.
    pub fn schedule(&self, delay: Duration, action: impl FnOnce() + Send + 'static) -> Guard {
        let mut state = self.shared.state();
        state.last_number += 1;
        let key = (monotonic_time().saturating_add(delay), state.last_number);
        state.actions.insert(key, Box::new(action));
        if !self.is_driven_by_host && !state.has_thread {
            let shared = self.shared.clone();
            let thread = thread::Builder::new()
                .name("timer".to_string())
                .spawn(move || shared.execute_until_closed());
            match thread {
                Ok(_) => state.has_thread = true,
                Err(err) => error!("Failed to start the timer: {}", err),
            }
        }
        drop(state);
        self.shared.changed.notify_one();
        Guard {
            shared: Arc::downgrade(&self.shared),
            key: Some(key),
        }
    }

    /// The time of the next action, see [monotonic_time].
    pub(crate) fn next_time(&self) -> Option<Duration> {
        let state = self.shared.state();
        state.actions.first_key_value().map(|(key, _)| key.0)
    }

    /// Executes the next action, independent of its time.
    pub(crate) fn execute_next(&self) {
        let action = self.shared.state().actions.pop_first();
        if let Some((_, action)) = action {
            action();
        }
    }
}

impl Drop for Timers {
    fn drop(&mut self) {
        let actions = {
            let mut state = self.shared.state();
            state.is_closed = true;
            std::mem::take(&mut state.actions)
        };
        self.shared.changed.notify_one();
        // The actions possibly own guards, so they must not be dropped while the state is locked.
        drop(actions);
    }
}

/// Cancels the action if dropped.
pub struct Guard {
    shared: Weak<Shared>,
    key: Option<Key>,
}

impl Guard {
    /// The action can't be cancelled anymore.
    pub fn ignore(mut self) {
        self.key = None;
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let (Some(key), Some(shared)) = (self.key, self.shared.upgrade()) {
            let action = shared.state().actions.remove(&key);
            // See Timers::drop
            drop(action);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};

    const LONG: Duration = Duration::from_secs(20);

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    /// Adds actions that send their number. The value of "delays" is the delay in ms.
    fn schedule(timers: &Timers, delays: &[u64]) -> (Vec<Guard>, Receiver<usize>) {
        let (sender, receiver) = channel();
        let guards = delays
            .iter()
            .enumerate()
            .map(|(index, delay)| {
                let sender = sender.clone();
                timers.schedule(ms(*delay), move || sender.send(index).unwrap())
            })
            .collect();
        (guards, receiver)
    }

    #[test]
    fn actions_are_executed_in_the_order_of_their_time() {
        let timers = Timers::new();
        let start = monotonic_time();
        let (_guards, receiver) = schedule(&timers, &[120, 60, 180, 60]);
        let order: Vec<usize> = (0..4)
            .map(|_| receiver.recv_timeout(LONG).unwrap())
            .collect();
        assert_eq!(order, [1, 3, 0, 2]);
        assert!(monotonic_time() - start >= ms(180));
    }

    #[test]
    fn dropped_guards_cancel_and_ignored_guards_do_not() {
        let timers = Timers::new();
        let (mut guards, receiver) = schedule(&timers, &[50, 60, 70]);
        drop(guards.remove(1));
        guards.remove(0).ignore();
        assert_eq!(receiver.recv_timeout(LONG), Ok(0));
        assert_eq!(receiver.recv_timeout(LONG), Ok(2));
        // All actions are gone, and with them the senders.
        assert_eq!(
            receiver.recv_timeout(LONG),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn actions_are_discarded_with_the_timers() {
        let timers = Timers::new();
        let (_guards, receiver) = schedule(&timers, &[100]);
        drop(timers);
        assert_eq!(
            receiver.recv_timeout(LONG),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn actions_can_use_the_timers() {
        let timers = Arc::new(Timers::new());
        let (sender, receiver) = channel();
        let inner = timers.clone();
        let guard = timers.schedule(ms(1), move || {
            inner
                .schedule(ms(1), move || sender.send(()).unwrap())
                .ignore();
        });
        receiver.recv_timeout(LONG).unwrap();
        drop(guard);
    }

    #[test]
    fn a_panic_does_not_stop_the_other_actions() {
        let timers = Timers::new();
        timers.schedule(ms(1), || panic!("Expected")).ignore();
        let (_guards, receiver) = schedule(&timers, &[20]);
        assert_eq!(receiver.recv_timeout(LONG), Ok(0));
    }

    #[test]
    fn a_host_executes_the_actions_itself() {
        let mut timers = Timers::new();
        timers.set_driven_by_host();
        assert_eq!(timers.next_time(), None);
        let (_guards, receiver) = schedule(&timers, &[5_000, 0]);
        assert!(!timers.shared.state().has_thread);
        assert!(timers.next_time().unwrap() <= monotonic_time());
        timers.execute_next();
        assert_eq!(receiver.try_recv(), Ok(1));
        assert!(timers.next_time().unwrap() > monotonic_time());
        assert!(receiver.try_recv().is_err());
    }
}
