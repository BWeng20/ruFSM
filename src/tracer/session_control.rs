//! Control of a running session, e.g. by a trace client.

use std::collections::{HashSet, VecDeque};
use std::fmt::{Debug, Formatter};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::datamodel::DataArc;
use crate::fsm::{Event, EVENT_CANCEL_SESSION, EVENT_WAKE_UP};

/// Gets the result of an evaluation. Called by the thread of the session.
pub type EvaluationCallback = Box<dyn FnOnce(Result<DataArc, String>) + Send>;

/// An expression that has to be evaluated by the session.
pub(crate) struct Evaluation {
    pub expression: String,
    callback: Option<EvaluationCallback>,
}

impl Evaluation {
    pub fn finish(mut self, result: Result<DataArc, String>) {
        if let Some(callback) = self.callback.take() {
            callback(result);
        }
    }
}

impl Drop for Evaluation {
    fn drop(&mut self) {
        if let Some(callback) = self.callback.take() {
            callback(Err("The session has ended".to_string()));
        }
    }
}

#[derive(Default)]
struct ControlState {
    /// The session is paused as long as there is some owner.
    pause_owners: HashSet<u64>,
    /// Number of events that are permitted although the session is paused.
    steps: u32,
    evaluations: VecDeque<Evaluation>,
}

/// Sends events to a session, pauses it and evaluates expressions.\
/// A session is only paused between two external events: All transitions that follow from an event
/// are always finished before. While it is paused, new events are kept.
#[derive(Clone)]
pub struct SessionControl {
    sender: Sender<Box<Event>>,
    cancel_requested: Arc<AtomicBool>,
    state: Arc<Mutex<ControlState>>,
}

impl Debug for SessionControl {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionControl").finish_non_exhaustive()
    }
}

impl SessionControl {
    /// sender - The external event queue of the session.\
    /// cancel_requested - Checked by the session after each transition.
    pub(crate) fn new(
        sender: Sender<Box<Event>>,
        cancel_requested: Arc<AtomicBool>,
    ) -> SessionControl {
        SessionControl {
            sender,
            cancel_requested,
            state: Arc::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, ControlState> {
        self.state.lock().unwrap()
    }

    /// Returns false if the session has ended.
    pub fn send_event(&self, event: Event) -> bool {
        self.sender.send(Box::new(event)).is_ok()
    }

    /// Cancels the session after the current transition. Events in the queue are not handled.\
    /// Returns false if the session has ended.
    pub fn cancel(&self) -> bool {
        self.cancel_requested.store(true, Ordering::Relaxed);
        self.send_event(Event::new_simple(EVENT_CANCEL_SESSION))
    }

    /// The session possibly waits for an event, so it has to check its state again.
    fn wake_up(&self) {
        self.send_event(Event::new_simple(EVENT_WAKE_UP));
    }

    /// Pauses the session after the current event. Steps that are not used yet are removed.\
    /// owner - Any number, see [release](SessionControl::release).\
    /// Returns false if the session was already paused.
    pub fn pause(&self, owner: u64) -> bool {
        let mut state = self.state();
        state.steps = 0;
        let was_running = state.pause_owners.is_empty();
        state.pause_owners.insert(owner);
        was_running
    }

    /// Continues the session, independent of who has paused it.\
    /// Returns false if the session was not paused.
    pub fn resume(&self) -> bool {
        let was_paused = !std::mem::take(&mut self.state().pause_owners).is_empty();
        if was_paused {
            self.wake_up();
        }
        was_paused
    }

    /// Continues the session if it was paused by this owner only.\
    /// Returns false if the session was not paused or if it's still paused.
    pub fn release(&self, owner: u64) -> bool {
        let continued = {
            let mut state = self.state();
            state.pause_owners.remove(&owner) && state.pause_owners.is_empty()
        };
        if continued {
            self.wake_up();
        }
        continued
    }

    /// Permits a paused session to handle one event. If there is none, the next one is handled.\
    /// Returns false if the session is not paused.
    pub fn step(&self) -> bool {
        {
            let mut state = self.state();
            if state.pause_owners.is_empty() {
                return false;
            }
            state.steps = state.steps.saturating_add(1);
        }
        self.wake_up();
        true
    }

    /// Evaluates an expression between two events, also if the session is paused.\
    /// The callback is always called, with an error if the session ends before.
    pub fn evaluate(&self, expression: String, callback: EvaluationCallback) {
        self.state().evaluations.push_back(Evaluation {
            expression,
            callback: Some(callback),
        });
        self.wake_up();
    }

    /// Has to be called after the end of the session. Evaluations that are still open get an error.
    pub fn close(&self) {
        // The callbacks must not be called while the state is locked.
        let evaluations = std::mem::take(&mut self.state().evaluations);
        drop(evaluations);
    }

    /// To be called by the session.
    pub(crate) fn next_evaluation(&self) -> Option<Evaluation> {
        self.state().evaluations.pop_front()
    }

    /// Has to be called by the session before each event. Returns false if the event has to wait.
    pub(crate) fn permit_event(&self) -> bool {
        let mut state = self.state();
        if state.pause_owners.is_empty() {
            true
        } else if state.steps > 0 {
            state.steps -= 1;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;
    use crate::datamodel::{create_data_arc, Data};

    #[test]
    fn steps_are_only_valid_for_the_current_pause() {
        let (sender, _receiver) = channel();
        let control = SessionControl::new(sender, Arc::default());
        assert!(control.permit_event());
        assert!(!control.step());
        assert!(control.pause(1));
        assert!(!control.permit_event());
        assert!(control.step() && control.step());
        assert!(control.permit_event() && control.permit_event() && !control.permit_event());
        control.step();
        assert!(!control.pause(1));
        assert!(!control.permit_event());
        control.step();
        assert!(control.resume() && !control.resume());
        control.pause(1);
        assert!(!control.permit_event());
    }

    #[test]
    fn session_is_paused_until_all_owners_released_it() {
        let (sender, _receiver) = channel();
        let control = SessionControl::new(sender, Arc::default());
        control.pause(1);
        control.pause(2);
        assert!(!control.release(3) && !control.release(1) && !control.permit_event());
        assert!(control.release(2) && control.permit_event());
        assert!(!control.release(2));
    }

    #[test]
    fn each_evaluation_gets_a_result() {
        let (sender, _receiver) = channel();
        let control = SessionControl::new(sender, Arc::default());
        let (results, received) = channel();
        for expression in ["a", "b"] {
            let results = results.clone();
            let callback = move |r: Result<DataArc, String>| {
                results.send(r.map(|d| d.to_string())).unwrap();
            };
            control.evaluate(expression.to_string(), Box::new(callback));
        }
        let evaluation = control.next_evaluation().unwrap();
        assert_eq!(evaluation.expression, "a");
        evaluation.finish(Ok(create_data_arc(Data::Integer(1))));
        assert_eq!(received.try_recv().unwrap(), Ok("1".to_string()));
        control.close();
        assert!(received.try_recv().unwrap().is_err());
    }
}
