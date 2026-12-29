//! Executes sessions without own threads, e.g. in a browser.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::common::{error, monotonic_time};
use crate::fsm::{SessionStart, SessionTask, TurnResult};
use crate::fsm_executor::FsmExecutor;

/// Sessions that were started but not yet added to the loop. Can be used by all threads.
pub(crate) type StartQueue = Arc<Mutex<Vec<SessionStart>>>;

/// Executes the sessions of an executor inside the thread that calls [run](HostLoop::run).\
/// By default each session has an own thread that waits for events. This is not possible in a
/// browser, as WebAssembly normally has no threads there and the page must not be blocked. With
/// this loop the host, e.g. the web page, calls [run](HostLoop::run) if there is something to do.\
/// Invoked sessions are part of the same loop. If the loop is dropped, its sessions are aborted.
/// ```ignore
/// let mut executor = FsmExecutor::new_without_io_processor();
/// let mut host = HostLoop::new(&executor);
/// let session = executor.execute("light.scxml", ActionWrapper::new(), TraceMode::NONE)?;
/// session.sender.send(Box::new(Event::new_simple("next")))?;
/// let next_call = host.run(Duration::from_millis(10));
/// ```
pub struct HostLoop {
    new_sessions: StartQueue,
    sessions: Vec<SessionTask>,
}

impl HostLoop {
    /// All sessions that are started by the executor or one of its clones from now on belong to the
    /// loop. The sessions have no thread, so "ScxmlSession::thread" is None.\
    /// There must be only one loop for each executor.
    pub fn new(executor: &FsmExecutor) -> HostLoop {
        HostLoop {
            new_sessions: executor.use_host_loop(),
            sessions: Vec::new(),
        }
    }

    /// Executes the sessions until none of them has something to do or until the time is over.\
    /// All sessions get their turn, even if one of them never gets idle. Only a script that doesn't
    /// end blocks the others.\
    /// Returns the time after that this method has to be called again: Zero if there is still
    /// something to do, None if all sessions wait for events from outside. Has to be called too
    /// after an event was sent or if a session was started, canceled, paused or continued.
    pub fn run(&mut self, max_time: Duration) -> Option<Duration> {
        let end = monotonic_time().saturating_add(max_time);
        loop {
            let mut is_active = self.execute_delayed_actions();
            is_active |= self.add_new_sessions();
            is_active |= self.execute_turns();
            if !is_active {
                break;
            }
            if monotonic_time() >= end {
                return Some(Duration::ZERO);
            }
        }
        self.sessions
            .iter()
            .filter_map(|session| session.timers().next_time())
            .min()
            .map(|time| time.saturating_sub(monotonic_time()))
    }

    /// True if all sessions have ended.
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.new_sessions.lock().unwrap().is_empty()
    }

    /// Executes all actions whose time is reached, in the order of their time.
    fn execute_delayed_actions(&self) -> bool {
        let now = monotonic_time();
        let mut is_active = false;
        while let Some((_, timers)) = self
            .sessions
            .iter()
            .filter_map(|session| Some((session.timers().next_time()?, session.timers())))
            .filter(|(time, _)| *time <= now)
            .min_by_key(|(time, _)| *time)
        {
            is_active = true;
            if catch_unwind(AssertUnwindSafe(|| timers.execute_next())).is_err() {
                error!("A delayed action has failed");
            }
        }
        is_active
    }

    fn add_new_sessions(&mut self) -> bool {
        let new_sessions = std::mem::take(&mut *self.new_sessions.lock().unwrap());
        let is_active = !new_sessions.is_empty();
        for start in new_sessions {
            // As for a thread, a panic only ends the session itself. In WebAssembly it can't be
            // caught.
            match catch_unwind(AssertUnwindSafe(|| SessionTask::new(start))) {
                Ok(task) => self.sessions.push(task),
                Err(_) => error!("A session couldn't be started"),
            }
        }
        is_active
    }

    fn execute_turns(&mut self) -> bool {
        let mut is_active = false;
        self.sessions.retain_mut(|session| {
            let result = catch_unwind(AssertUnwindSafe(|| session.execute_turn(false)));
            is_active |= !matches!(result, Ok(TurnResult::Idle));
            match result {
                Ok(TurnResult::Finished) => false,
                Ok(_) => true,
                Err(_) => {
                    session.set_failed();
                    false
                }
            }
        });
        is_active
    }
}
