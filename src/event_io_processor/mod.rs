//! Event I/O processors Base.
//! For details about the concept see [W3C:The Event I/O Processors](doc/W3C_SCXML_2024_07_13/index.html#eventioprocessors).\
//! This module provides a trait to implement Event-I/O-Processors and contains some implementations.

use std::fmt::Debug;
use std::sync::Mutex;

use crate::datamodel::{GlobalDataArc, ToAny};
use crate::fsm::{Event, SessionId};

#[cfg(feature = "BasicHttpEventIOProcessor")]
pub mod http_event_io_processor;

#[cfg(all(feature = "WebSocketEventIOProcessor", not(target_arch = "wasm32")))]
mod domain_socket;
#[cfg(feature = "WebSocketEventIOProcessor")]
pub mod host_connections;
#[cfg(feature = "WebSocketEventIOProcessor")]
pub(crate) mod remote_events;
#[cfg(all(feature = "WebSocketEventIOProcessor", not(target_arch = "wasm32")))]
pub mod websocket;

pub mod scxml_event_io_processor;

pub const SYS_IO_PROCESSORS: &str = "_ioprocessors";

/// Trait for Event I/O Processors. \
/// See [../../../doc/W3C_SCXML_2024_07_13/index.html#eventioprocessors].
/// As the I/O Processors hold session related data, an instance of this trait must be bound to one session,
/// but may share backends with other sessions, e.g. a http server.
pub trait EventIOProcessor: ToAny + Debug + Send {
    /// Returns the location of this session and processor.
    fn get_location(&self, id: SessionId) -> String;

    /// Returns the type names of this processor.
    fn get_types(&self) -> &[&str];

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
