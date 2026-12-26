//! Event I/O processors Base.
//! For details about the concept see [W3C:The Event I/O Processors](doc/W3C_SCXML_2024_07_13/index.html#eventioprocessors).\
//! This module provides a trait to implement Event-I/O-Processors and contains some implementations.

use std::collections::HashMap;
use std::fmt::Debug;
use std::sync::mpsc::Sender;
use std::sync::Mutex;

#[cfg(feature = "Debug")]
use crate::common::debug;
use crate::datamodel::{Datamodel, GlobalDataArc, ToAny};
use crate::fsm::SessionId;
use crate::fsm::{Event, Fsm, EVENT_CANCEL_SESSION};

#[cfg(feature = "BasicHttpEventIOProcessor")]
pub mod http_event_io_processor;

pub mod scxml_event_io_processor;

pub const SYS_IO_PROCESSORS: &str = "_ioprocessors";

/// Holds the external queues of FSM, that are connected to an IO-Processor.
#[derive(Debug, Clone, Default)]
pub struct ExternalQueueContainer {
    /// The FSMs that are connected to this IO Processor. Key is the session-id.
    pub fsms: HashMap<SessionId, Sender<Box<Event>>>,
}

impl ExternalQueueContainer {
    pub fn new() -> ExternalQueueContainer {
        ExternalQueueContainer {
            fsms: HashMap::new(),
        }
    }

    pub fn shutdown(&mut self) {
        let cancel_event = Event::new_simple(EVENT_CANCEL_SESSION);
        #[allow(unused_variables)]
        for (id, sender) in &self.fsms {
            #[cfg(feature = "Debug")]
            debug!("Send cancel to fsm #{}", id);
            let _ = sender.send(cancel_event.get_copy());
        }
    }
}

/// Trait for Event I/O Processors. \
/// See [../../../doc/W3C_SCXML_2024_07_13/index.html#eventioprocessors].
/// As the I/O Processors hold session related data, an instance of this trait must be bound to one session,
/// but may share backends with other sessions, e.g. a http server.
pub trait EventIOProcessor: ToAny + Debug + Send {
    /// Returns the location of this session and processor.
    fn get_location(&self, id: SessionId) -> String;

    /// Returns the type names of this processor.
    fn get_types(&self) -> &[&str];

    fn get_external_queues(&mut self) -> &mut ExternalQueueContainer;

    fn add_fsm(&mut self, _fsm: &Fsm, datamodel: &mut dyn Datamodel) {
        let global = datamodel.global().lock().unwrap();
        self.get_external_queues()
            .fsms
            .insert(global.session_id, global.externalQueue.sender.clone());
    }

    fn get_copy(&self) -> Box<dyn EventIOProcessor>;

    /// Sets an option, see [set_global_options_from_arguments](crate::fsm_executor::FsmExecutor::set_global_options_from_arguments).\
    /// All options are offered to all processors, unknown options have to be ignored.\
    /// Returns an error message if the option is known, but the value is illegal.
    fn set_option(&mut self, _name: &str, _value: &str) -> Result<(), String> {
        Ok(())
    }

    /// Sends the event to the target.\
    /// If this fails, the processor has to put the matching error ("error.communication" or
    /// "error.execution") in the internal queue of the sending session and returns false.
    fn send(&mut self, global: &GlobalDataArc, target: &str, event: Event) -> bool;

    /// Returns true if "send" possibly has to wait, e.g. for the answer of a remote server.\
    /// In this case "send" is called for a copy of the processor (see [get_copy](EventIOProcessor::get_copy)),
    /// as other sessions can't use the processor while it is locked. Modifications of the processor
    /// by "send" are lost if they are not shared with the copy.
    fn is_send_blocking(&self) -> bool {
        false
    }

    fn shutdown(&mut self);
}

/// Sends an event by a processor that is shared with other sessions.\
/// Has to be used instead of a direct call of [send](EventIOProcessor::send), to ensure that only
/// the sending session has to wait.
pub fn send_by_shared_processor(
    processor: &Mutex<Box<dyn EventIOProcessor>>,
    global: &GlobalDataArc,
    target: &str,
    event: Event,
) -> bool {
    let mut guard = processor.lock().unwrap();
    if guard.is_send_blocking() {
        let mut copy = guard.get_copy();
        drop(guard);
        copy.send(global, target, event)
    } else {
        guard.send(global, target, event)
    }
}
