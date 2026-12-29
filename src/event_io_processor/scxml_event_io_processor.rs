//! Implementation of the SCXML I/O Event Processor.\
//! I/O Processor implementation for type "<http://www.w3.org/TR/scxml/#SCXMLEventProcessor>" (or short-cut "scxml").
//! See [W3C:SCXML - SCXML Event I/O Processor](/doc/W3C_SCXML_2024_07_13/index.html#/#SCXMLEventProcessor).

use std::fmt::Debug;
#[cfg(feature = "WebSocketEventIOProcessor")]
use std::sync::Arc;

#[cfg(feature = "Debug")]
use crate::common::debug;
use crate::common::error;
use crate::datamodel::{GlobalDataArc, GlobalDataLock, SCXML_EVENT_PROCESSOR};
#[cfg(feature = "WebSocketEventIOProcessor")]
use crate::event_io_processor::remote_events::{
    RemoteAddress, RemoteEndpoint, RemoteServer, RemoteTarget,
};
use crate::event_io_processor::EventIOProcessor;
#[cfg(feature = "WebSocketEventIOProcessor")]
use crate::fsm::is_platform_signal;
use crate::fsm::{Event, EventType, SessionId, EVENT_CANCEL_SESSION};

/// SCXML Processors specific target:\
/// If the target is the special term '#_internal', the Processor must add the event to the internal event queue of the sending session.
pub const SCXML_TARGET_INTERNAL: &str = "#_internal";

/// SCXML Processors specific target:\
/// If the target is the special term '#_scxml_sessionid', where sessionid is the id of an SCXML session that is accessible to the Processor,
/// the Processor must add the event to the external queue of that session. The set of SCXML sessions that are accessible to a given SCXML Processor is platform-dependent.
pub const SCXML_TARGET_SESSION_ID_PREFIX: &str = "#_scxml_";

/// SCXML Processors specific target:\
/// If the target is the special term '#_parent', the Processor must add the event to the external event queue of the SCXML session that
/// invoked the sending session, if there is one.
pub const SCXML_TARGET_PARENT: &str = "#_parent";

/// SCXML Processors specific target:\
/// If the target is the special term '#_invokeid', where invokeid is the invokeid of an SCXML session that the sending session has created by &lt;invoke\>,
/// the Processor must add the event to the external queue of that session.\
/// This value is prefix of the other SCXML targets and need special care.
pub const SCXML_TARGET_INVOKE_ID_PREFIX: &str = "#_";

/// Shortcut for SCXML I/O Processors type
pub const SCXML_EVENT_PROCESSOR_SHORT_TYPE: &str = "scxml";

#[derive(Debug, Default)]
pub struct ScxmlEventIOProcessor {
    pub location: String,
    /// Used for the sessions of other programs.
    #[cfg(feature = "WebSocketEventIOProcessor")]
    endpoint: Option<Arc<dyn RemoteEndpoint>>,
}

impl ScxmlEventIOProcessor {
    pub fn new() -> ScxmlEventIOProcessor {
        #[cfg(feature = "Debug")]
        debug!("Scxml Event Processor starting");

        ScxmlEventIOProcessor {
            location: SCXML_TARGET_SESSION_ID_PREFIX.to_string(),
            #[cfg(feature = "WebSocketEventIOProcessor")]
            endpoint: None,
        }
    }

    /// Creates a processor that exchanges events also with other programs.
    #[cfg(feature = "WebSocketEventIOProcessor")]
    pub(crate) fn new_with_endpoint(endpoint: Arc<dyn RemoteEndpoint>) -> ScxmlEventIOProcessor {
        let mut processor = Self::new();
        processor.endpoint = Some(endpoint);
        processor
    }

    /// Sends an event to an address like "ws://127.0.0.1:5600/light".
    #[cfg(feature = "WebSocketEventIOProcessor")]
    fn send_to_address(
        &mut self,
        endpoint: &dyn RemoteEndpoint,
        global: &GlobalDataArc,
        global_lock: &mut GlobalDataLock,
        target: &str,
        event: Event,
    ) -> bool {
        let address = RemoteAddress::parse(target).and_then(|address| {
            if is_platform_signal(&event.name) {
                Err(format!("The event '{}' is reserved", event.name))
            } else {
                Ok(address)
            }
        });
        let address = match address {
            Ok(address) => address,
            Err(message) => {
                error!("Can't send event. {}", message);
                global_lock
                    .enqueue_internal(Event::error_execution(&event.sendid, &event.invoke_id));
                return false;
            }
        };
        let result = if endpoint.is_local(&address) {
            let session = match (&address.target, &global_lock.executor) {
                (RemoteTarget::Session { session, .. }, _) => Ok(*session),
                (RemoteTarget::Name(name), Some(executor)) => {
                    let state = executor.state.lock().unwrap();
                    state.session_by_name(name)
                }
                (_, None) => Err("Executor not available".to_string()),
            };
            match session {
                // In contrast to "#_scxml_sessionid", all runs can be reached.
                Ok(session) => return self.send_to_session(global_lock, session, event, true),
                Err(message) => Err(message),
            }
        } else {
            #[cfg(feature = "Trace_Event")]
            global_lock
                .tracer
                .event_remote_sent(global_lock.session_id, target, &event);
            #[cfg(feature = "xml")]
            let check_server = |server: &RemoteServer| match &global_lock.executor {
                Some(executor) => executor
                    .access_limits()
                    .check_event_target(&server.to_string()),
                None => Ok(()),
            };
            #[cfg(not(feature = "xml"))]
            let check_server = |_: &RemoteServer| Ok(());
            endpoint.send(&address, &event, global, &check_server)
        };
        result
            .map_err(|message| {
                error!("Can't send to '{}'. {}", target, message);
                global_lock.enqueue_internal(Event::error_communication(&event));
            })
            .is_ok()
    }

    /// all_runs - If false, only sessions of the same run are accessible.
    fn send_to_session(
        &mut self,
        global_data_lock: &mut GlobalDataLock,
        session_id: SessionId,
        event: Event,
        all_runs: bool,
    ) -> bool {
        match &global_data_lock.executor {
            None => {
                panic!("Executor not available");
            }
            Some(executor) => {
                #[cfg(feature = "Debug")]
                debug!("Send '{}' to Session #{}", event, session_id);
                #[cfg(feature = "Trace_Event")]
                {
                    let from_session_id = global_data_lock.session_id;
                    global_data_lock.tracer.event_external_sent(
                        from_session_id,
                        session_id,
                        &event,
                    );
                }
                // W3C: The set of SCXML sessions that are accessible to a given SCXML Processor is
                // platform-dependent.
                if !all_runs && !executor.is_accessible(session_id) {
                    error!("Can't send to session {} of another run", session_id);
                    global_data_lock.enqueue_internal(Event::error_communication(&event));
                    return false;
                }
                match executor.send_to_session(session_id, event.clone()) {
                    Ok(_) => {
                        // TODO
                        true
                    }
                    Err(_) if event.name == EVENT_CANCEL_SESSION => {
                        // The session finished before it could be cancelled, that's no error.
                        #[cfg(feature = "Debug")]
                        debug!("Session #{} is already finished", session_id);
                        true
                    }
                    Err(error) => {
                        error!("Can't send to session {}. {}", session_id, error);
                        global_data_lock.enqueue_internal(Event::error_communication(&event));
                        false
                    }
                }
            }
        }
    }
}

const TYPES: &[&str] = &[SCXML_EVENT_PROCESSOR, SCXML_EVENT_PROCESSOR_SHORT_TYPE];

impl EventIOProcessor for ScxmlEventIOProcessor {
    fn get_location(&self, id: SessionId) -> String {
        #[cfg(feature = "WebSocketEventIOProcessor")]
        if let Some(endpoint) = &self.endpoint {
            return endpoint.location(id);
        }
        format!("{}{}", self.location, id)
    }

    /// Returns the type of this processor.
    fn get_types(&self) -> &[&str] {
        TYPES
    }

    fn get_copy(&self) -> Box<dyn EventIOProcessor> {
        let b = ScxmlEventIOProcessor {
            location: self.location.clone(),
            #[cfg(feature = "WebSocketEventIOProcessor")]
            endpoint: self.endpoint.clone(),
        };
        Box::new(b)
    }

    /// W3C: (only the relevant parts)\
    /// Generated Events: <ul>
    /// <li>The 'origin' field of the event raised in the receiving session must match the value of the
    /// 'location' field inside the entry for the SCXML Event I/O Processor in the _ioprocessors
    ///  system variable in the sending session.</li>
    /// <li>The 'origintype' field of the event raised in the receiving session must have the value "scxml".</li>
    /// </ul>
    /// SCXML Processors must support the following special targets for &lt;send\>:<ul>
    /// <li>#_internal. If the target is the special term '#_internal', the Processor must add the event to the internal event queue of the sending session.</li>
    /// <li>#_scxml_sessionid. If the target is the special term '#_scxml_sessionid', where sessionid is the id of an SCXML session that is accessible to the Processor, the Processor must add the event to the external queue of that session. The set of SCXML sessions that are accessible to a given SCXML Processor is platform-dependent.</li>
    /// <li>#_parent. If the target is the special term '#_parent', the Processor must add the event to the external event queue of the SCXML session that invoked the sending session, if there is one. See 6.4 &lt;invoke\> for details.</li>
    /// <li>#_invokeid. If the target is the special term '#_invokeid', where invokeid is the invokeid of an SCXML session that the sending session has created by &lt;invoke\>, the Processor must add the event to the external queue of that session. See 6.4 &lt;invoke\> for details.</li>
    /// <li>If neither the 'target' nor the 'targetexpr' attribute is specified, the SCXML Processor must add the event to the external event queue of the sending session.</li>
    /// </ul>
    fn send(&mut self, global: &GlobalDataArc, target: &str, mut event: Event) -> bool {
        let mut global_lock = global.lock().unwrap();
        event.origin_type = Some(SCXML_EVENT_PROCESSOR.to_string());
        if event.origin.is_none() {
            event.origin = Some(self.get_location(global_lock.session_id).to_string());
        }
        // For SCXMLEventProcessor: Target is an SCXML session.

        #[cfg(feature = "WebSocketEventIOProcessor")]
        if RemoteAddress::is_remote(target) {
            if let Some(endpoint) = self.endpoint.clone() {
                return self.send_to_address(&*endpoint, global, &mut global_lock, target, event);
            }
        }

        match target {
            "" => {
                global_lock.externalQueue.enqueue(Box::new(event));
                true
            }
            SCXML_TARGET_INTERNAL => {
                event.etype = EventType::internal;
                global_lock.enqueue_internal(event);
                true
            }
            SCXML_TARGET_PARENT => match global_lock.parent_session_id {
                Some(sid) => self.send_to_session(&mut global_lock, sid, event, false),
                None => {
                    error!("Send target '{}': Session has no parent.", target);
                    global_lock.enqueue_internal(Event::error_communication(&event));
                    false
                }
            },
            _ => {
                // W3C: If the sending SCXML session specifies a session that does not exist or is inaccessible,
                //      the SCXML Processor must place the error "error.communication" on the internal event queue of the sending session.
                if target.starts_with(SCXML_TARGET_SESSION_ID_PREFIX) {
                    match target.get(SCXML_TARGET_SESSION_ID_PREFIX.len()..) {
                        None => {
                            error!("Send target '{}' has wrong format.", target);
                            global_lock.enqueue_internal(Event::error_communication(&event));
                            false
                        }
                        Some(session_id_s) => match session_id_s.parse::<SessionId>() {
                            Ok(session_id) => {
                                self.send_to_session(&mut global_lock, session_id, event, false)
                            }
                            Err(_err) => {
                                error!("Send target '{}' has wrong format.", target);
                                global_lock.enqueue_internal(Event::error_communication(&event));
                                false
                            }
                        },
                    }
                } else if target.starts_with(SCXML_TARGET_INVOKE_ID_PREFIX) {
                    match target.get(SCXML_TARGET_INVOKE_ID_PREFIX.len()..) {
                        None => {
                            error!("Send target '{}' has wrong format.", target);
                            global_lock.enqueue_internal(Event::error_communication(&event));
                            false
                        }
                        Some(invokeid) => {
                            let session_id = match global_lock.child_sessions.get(invokeid) {
                                None => {
                                    error!(
                                        "InvokeId '{}' of target '{}' is not available.",
                                        invokeid, target
                                    );
                                    global_lock
                                        .enqueue_internal(Event::error_communication(&event));
                                    return false;
                                }
                                Some(session) => session.session_id,
                            };
                            self.send_to_session(&mut global_lock, session_id, event, false)
                        }
                    }
                } else {
                    // W3C says:
                    // If the value ... is not supported or invalid, the Processor MUST place the
                    // error error.execution on the internal event queue.
                    global_lock
                        .enqueue_internal(Event::error_execution(&event.sendid, &event.invoke_id));
                    false
                }
            }
        }
    }

    /// Closes the connections to other programs.
    fn shutdown(&mut self) {
        #[cfg(feature = "Debug")]
        debug!("Scxml Event IO Processor shutdown...");
        #[cfg(feature = "WebSocketEventIOProcessor")]
        if let Some(endpoint) = &self.endpoint {
            endpoint.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::datamodel::create_global_data_arc;
    use crate::fsm_executor::FsmExecutor;
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

    #[test]
    fn unknown_session_is_reported_except_for_cancel() {
        let global = create_global_data_arc(
            #[cfg(feature = "Trace")]
            TraceMode::NONE,
        );
        let executor = FsmExecutor::new_without_io_processor();
        assert!(executor
            .send_to_session(4711000, Event::new_simple("x"))
            .is_err());
        global.lock().unwrap().executor = Some(Box::new(executor));

        let mut processor = ScxmlEventIOProcessor::new();
        let target = processor.get_location(4711000);

        // An invoked session can finish at any time, so it's legal to cancel a finished session.
        assert!(processor.send(&global, &target, Event::new_simple(EVENT_CANCEL_SESSION)));
        assert!(global.lock().unwrap().internalQueue.isEmpty());

        assert!(!processor.send(&global, &target, Event::new_simple("x")));
        let mut guard = global.lock().unwrap();
        assert_eq!(guard.internalQueue.dequeue().name, "error.communication");
        assert!(guard.internalQueue.isEmpty());
    }
}
