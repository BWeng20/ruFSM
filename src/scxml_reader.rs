//! Implements a SAX Parser for SCXML documents according to the W3C recommendation.
//! See [W3C:SCXML Overview](/doc/W3C_SCXML_2024_07_13/index.html#overview).

#![allow(clippy::doc_overindented_list_items)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::{env, mem, str, string::String};

use quick_xml::escape::{unescape, EscapeError};
use quick_xml::events::attributes::Attributes;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{Namespace, NamespaceResolver, QName, ResolveResult};
use quick_xml::{NsReader, Reader};
use url::Url;

use crate::access_limits::AccessLimits;
#[cfg(feature = "Debug_Reader")]
use crate::common::debug;
use crate::common::ArgOption;
use crate::common::{info, monotonic_time};
use crate::datamodel::{create_data_arc, Data, SourceCode};
use crate::executable_content::{
    get_opt_executable_content_as, get_safe_executable_content_as, parse_duration_to_milliseconds,
    Assign, Cancel, ExecutableContent, Expression, ForEach, If, Log, Raise, SendParameters,
};
use crate::fsm::push_param;
#[cfg(feature = "Debug_Reader")]
use crate::fsm::vec_to_string;
use crate::fsm::CommonContent;
use crate::fsm::{
    map_history_type, BindingType, DoneData, ExecutableContentId, Fsm, HistoryType, Invoke,
    Parameter, State, StateId, Transition, TransitionId, TransitionType,
};
use crate::source_file::{name_of_file, SourceFile};

pub type AttributeMap = HashMap<String, String>;
pub type XReader<'a> = NsReader<&'a [u8]>;

static DOC_ID_COUNTER: AtomicU32 = AtomicU32::new(1);
static SOURCE_ID_COUNTER: AtomicUsize = AtomicUsize::new(1);

pub static INCLUDE_PATH_ARGUMENT_OPTION: ArgOption = ArgOption {
    name: "includePaths",
    with_value: true,
    required: false,
};

pub fn include_path_from_arguments(
    named_arguments: &HashMap<&'static str, String>,
) -> Vec<PathBuf> {
    let mut include_paths = Vec::new();
    match named_arguments.get(INCLUDE_PATH_ARGUMENT_OPTION.name) {
        None => {}
        Some(paths) => {
            for pa in env::split_paths(&paths) {
                include_paths.push(pa.to_owned());
            }
        }
    }
    include_paths
}

/// *W3C says*:
/// The top-level wrapper element, which carries version information. The actual state machine consists of its children.
/// Note that only one of the children is active at any one time. See 3.11 Legal State Configurations and Specifications for details.\
/// *Attributes:*
/// + __initial__ A legal state specification. See 3.11 Legal State Configurations and Specifications for details. If not specified, the default initial state is the first child state in document order.
/// + __name__ Any valid NMTOKEN. The name of this state machine. It is for purely informational purposes.
/// + __xmlns__ The value MUST be '<http://www.w3.org/2005/07/scxml>'.
/// + __version__ Decimal, The value MUST be "1.0".
/// + __datamodel__ NMTOKEN, platform-specific, "null", "ecmascript", "xpath" or other platform-defined values.
/// + __binding__ "early" or "late", default is "early". See 5.3.3 Data Binding for details.
///
/// *Children:*
/// + __state__ A compound or atomic state. Occurs zero or more times. See 3.3 \<state\> for details.
/// + __parallel__  A parallel state. Occurs zero or more times. See 3.4 \<parallel\> for details.
/// + __final__  A top-level final state in the state machine. Occurs zero or more times. The SCXML processor must terminate processing when the state machine reaches this state. See 3.7 \<final\> for details.
/// + __datamodel__  Defines part or all of the data model. Occurs 0 or 1 times. See 5.2 \<datamodel\>
/// + __script__ Provides scripting capability. Occurs 0 or 1 times. 5.8 \<script\>
pub const TAG_SCXML: &str = "scxml";
pub const ATTR_NAME: &str = "name";
pub const ATTR_BINDING: &str = "binding";

pub const ATTR_DATAMODEL: &str = "datamodel";

pub const TAG_DATAMODEL: &str = "datamodel";
pub const TAG_DATA: &str = "data";
pub const TAG_VERSION: &str = "version";
pub const TAG_INITIAL: &str = "initial";
pub const ATTR_ID: &str = "id";

/// *W3C says*:
/// Holds the representation of a state.
///
/// *Attributes*:
/// + __id__  valid id as defined in [XML Schema].The identifier for this state. See 3.14 IDs for details.
/// + __initial__ The id of the default initial state (or states) for this state. MUST NOT be specified in conjunction with the \<initial\> element. MUST NOT occur in atomic states.
///
/// *Children*:
/// + __onentry__ Optional element holding executable content to be run upon entering this state. Occurs 0 or more times.
/// + __onexit__ Optional element holding executable content to be run when exiting this state. Occurs 0 or more times.
/// + __transition__ Defines an outgoing transition from this state. Occurs 0 or more times.
/// + __initial__ In states that have substates, an optional child which identifies the default initial state.
///   Any transition which takes the parent state as its target will result in the state machine also taking the transition
///   contained inside the \<initial\> element.
/// + __state__ Defines a sequential substate of the parent state. Occurs 0 or more times.
/// + __parallel__ Defines a parallel substate. Occurs 0 or more times.
/// + __final__  Defines a final substate. Occurs 0 or more times.
/// + __history__ A child pseudo-state which records the descendant state(s) that the parent state was in the last time the system transitioned from the parent.
///   May occur 0 or more times.
/// + __datamodel__ Defines part or all of the data model. Occurs 0 or 1 times.
/// + __invoke__ Invokes an external service. Occurs 0 or more times.
///
/// \[__Definition__: An atomic state is a \<state> that has no \<state>, \<parallel> or \<final> children.]\
/// \[__Definition__: A compound state is a \<state> that has \<state>, \<parallel>, or \<final> children
/// (or a combination of these).]\
/// \[__Definition__: The default initial state(s) of a compound state are those specified by the 'initial' attribute or
/// \<initial\> element, if either is present. Otherwise it is the state's first child state in document order. ]\
/// In a conformant SCXML document, a compound state may specify either an "initial" attribute or an \<initial\> element, but not both.
/// See 3.6 \<initial\> for a discussion of the difference between the two notations.
///
pub const TAG_STATE: &str = "state";
pub const ATTR_INITIAL: &str = "initial";
pub const TAG_HISTORY: &str = "history";
pub const TAG_PARALLEL: &str = "parallel";
pub const TAG_FINAL: &str = "final";
pub const TAG_TRANSITION: &str = "transition";
pub const ATTR_COND: &str = "cond";
pub const TAG_EVENT: &str = "event";
pub const TAG_TYPE: &str = "type";
pub const TAG_ON_ENTRY: &str = "onentry";
pub const TAG_ON_EXIT: &str = "onexit";
pub const TAG_INVOKE: &str = "invoke";
pub const ATTR_SRCEXPR: &str = "srcexpr";
pub const ATTR_AUTOFORWARD: &str = "autoforward";

pub const TAG_FINALIZE: &str = "finalize";
pub const TAG_DONEDATA: &str = "donedata";

pub const TAG_INCLUDE: &str = "include";
pub const TAG_HREF: &str = "href";
pub const ATTR_PARSE: &str = "parse";
pub const ATTR_XPOINTER: &str = "xpointer";

/// Executable content
pub const TAG_RAISE: &str = "raise";

/// *W3C says*:
/// __\<send\>__ is used to send events and data to external systems, including external SCXML Interpreters, or to raise events in the current SCXML session.
///
/// *Attributes*:
/// + __event__      A string indicating the name of message being generated. Must not occur with 'eventexpr'. If the type is *http:\/\/www\.w3.org/TR/scxml/#SCXMLEventProcessor*, either
///                  this attribute or 'eventexpr' must be present.
/// + __eventexpr__  A dynamic alternative to 'event'. If this attribute is present, the SCXML Processor must evaluate it when the parent \<send\> element is evaluated and treat
///                  the result as if it had been entered as the value of 'event'.
///                  If the type is "*http:\/\/www\.w3.org/TR/scxml/#SCXMLEventProcessor*", either this attribute or 'event' must be present. Must not occur with 'event'.
/// + __target__     A valid target URI. The unique identifier of the message target that the platform should send the event to. Must not occur with 'targetexpr'.
///                  See \[6.2.4 The Target of Send](/doc/W3C_SCXML_2024_07_13/index.html#SendTargets) for details.
///                  See \[SCXMLEventProcessor](/doc/W3C_SCXML_2024_07_13/index.html#SCXMLEventProcessor) for details about predefined targets.
/// + __targetexpr__ An expression evaluating to a valid target URI A dynamic alternative to 'target'. If this attribute is present, the SCXML Processor must evaluate it when the parent \<send\> element is evaluated and treat the result as if it
///                  had been entered as the value of 'target'. Must not occur with 'target'.
/// + __type__       The URI that identifies the transport mechanism for the message. Must not occur with 'typeexpr'.
///                  See \[6.2.5 The Type of Send](/doc/W3C_SCXML_2024_07_13/index.html#SendTypes).
/// + __typeexpr__   A dynamic alternative to 'type'. If this attribute is present, the SCXML Processor must evaluate it when the parent \<send\> element is evaluated and treat the result as if it had been
///                  entered as the value of 'type'. Must not occur with 'type'.
/// + __id__         Any valid token A string literal to be used as the identifier for this instance of \<send\>. Must not occur with 'idlocation'.
/// + __idlocation__ Any location expression evaluating to a data model location in which a system-generated id can be stored. See below for details. Must not occur with 'id'.
/// + __delay__      A time designation as defined in CSS2 format (RegExp: "\\d*(\\.\\d+)?(ms|s|m|h|d))").
///                  Indicates how long the processor should wait before dispatching the message.
///                  Must not occur with 'delayexpr' or when the attribute 'target' has the value "_internal".
/// + __delayexpr__  A value expression which returns a time designation as defined in CSS2 format. A dynamic alternative to 'delay'. If this attribute is present, the SCXML
///                  Processor must evaluate it when the parent \<send\> element is evaluated and treat the result as if it had been entered as the value of 'delay'.
///                  Must not occur with 'delay' or when the attribute 'target' has the value "_internal".
/// + __namelist__   A space-separated list of one or more data model locations to be included as attribute/value pairs with the message. (The name of the location is the attribute
///                  and the value stored at the location is the value.).
///                  Must not be specified in conjunction with \<content\> element.
///
/// *Children*
/// + __param__ The SCXML Processor must evaluate this element when the parent \<send\> element is evaluated and pass the resulting data to the external service when the message
///             is delivered. Occurs 0 or more times.
/// + __content__ The SCXML Processor must evaluate this element when the parent \<send\> element is evaluated and pass the resulting data to the external service when the message
///             is delivered. Occurs 0 or 1 times.
///
/// A conformant SCXML document must specify exactly one of 'event', 'eventexpr' and \<content\>.
/// A conformant document must not specify "namelist" or \<param\> with \<content\>.\
/// The SCXML Processor must include all attributes and values provided by \<param\> or 'namelist'
/// even if duplicates occur.\
/// If 'idlocation' is present, the SCXML Processor must generate an id when the parent \<send\>
/// element is evaluated and store it in this location. See \[3.14 IDs](/doc/W3C_SCXML_2024_07_13/index.html#IDs) for details.\
/// If a delay is specified via 'delay' or 'delayexpr', the SCXML Processor must interpret the
/// character string as a time interval. It must dispatch the message only when the delay interval
/// elapses. (Note that the evaluation of the send tag will return immediately.)\
/// The Processor must evaluate all arguments to \<send\> when the \<send\> element is evaluated, and
/// not when the message is actually dispatched. If the evaluation of \<send\>'s arguments produces an error,
/// the Processor must discard the message without attempting to deliver it. If the SCXML session terminates
/// before the delay interval has elapsed, the SCXML Processor must discard the message without attempting
/// to deliver it.
pub const TAG_SEND: &str = "send";

pub const ATTR_EVENT: &str = "event";
pub const ATTR_EVENTEXPR: &str = "eventexpr";
pub const ATTR_TARGET: &str = "target";
pub const ATTR_TARGETEXPR: &str = "targetexpr";
pub const TARGET_INTERNAL: &str = "_internal";
pub const ATTR_TYPE: &str = "type";
pub const ATTR_TYPEEXPR: &str = "typeexpr";
pub const ATTR_IDLOCATION: &str = "idlocation";
pub const ATTR_DELAY: &str = "delay";
pub const ATTR_DELAYEXPR: &str = "delayexpr";
pub const ATTR_NAMELIST: &str = "namelist";
pub const TAG_PARAM: &str = "param";
pub const TAG_CONTENT: &str = "content";

pub const TAG_LOG: &str = "log";
pub const TAG_SCRIPT: &str = "script";
pub const ATTR_SRC: &str = "src";
pub const TAG_ASSIGN: &str = "assign";
pub const ATTR_LOCATION: &str = "location";

pub const TAG_IF: &str = "if";
pub const TAG_FOR_EACH: &str = "foreach";
pub const ATTR_ARRAY: &str = "array";
pub const ATTR_ITEM: &str = "item";
pub const ATTR_INDEX: &str = "index";

pub const TAG_CANCEL: &str = "cancel";
pub const ATTR_SENDIDEXPR: &str = "sendidexpr";
pub const ATTR_SENDID: &str = "sendid";

pub const TAG_ELSE: &str = "else";
pub const TAG_ELSEIF: &str = "elseif";

pub const ATTR_LABEL: &str = "label";
pub const ATTR_EXPR: &str = "expr";

pub const NS_SCXML: &str = "http://www.w3.org/2005/07/scxml";
pub const NS_XINCLUDE: &str = "http://www.w3.org/2001/XInclude";

/// Result of reader operations, errors are reported as text.
type R<T = ()> = Result<T, String>;

struct ReaderStackItem {
    current_state: StateId,
    current_transition: TransitionId,
    current_tag: String,
    /// The tag with its namespace prefix, as written in the document.
    qualified_tag: String,
}

impl ReaderStackItem {
    pub fn new(o: &ReaderStackItem) -> ReaderStackItem {
        ReaderStackItem {
            current_state: o.current_state,
            current_transition: o.current_transition,
            current_tag: o.current_tag.clone(),
            qualified_tag: o.qualified_tag.clone(),
        }
    }
}

struct ReaderState {
    // True if reader in inside an scxml element
    in_scxml: bool,
    id_count: i32,
    /// Relative paths start here. None if the source is unknown.
    file: Option<SourceFile>,
    /// True if relative paths can also start at the working directory.
    search_working_directory: bool,
    content: String,

    // The resulting fsm
    fsm: Box<Fsm>,

    current: ReaderStackItem,
    stack: Vec<ReaderStackItem>,
    executable_content_stack: Vec<(ExecutableContentId, &'static str)>,
    current_executable_content: ExecutableContentId,
    include_paths: Vec<PathBuf>,
    access_limits: AccessLimits,
}

impl ReaderState {
    pub fn new() -> ReaderState {
        ReaderState {
            in_scxml: false,
            id_count: 0,
            stack: vec![],
            executable_content_stack: vec![],
            current_executable_content: 0,
            current: ReaderStackItem {
                current_state: 0,
                current_transition: 0,
                current_tag: "".to_string(),
                qualified_tag: "".to_string(),
            },
            fsm: Box::new(Fsm::new()),
            file: None,
            search_working_directory: false,
            content: "".to_string(),
            include_paths: Vec::new(),
            access_limits: AccessLimits::unlimited(),
        }
    }

    /// Process a XML file.
    /// For technical reasons (to handle user content) the file is read in a temporary buffer.
    fn process_file(&mut self, file: SourceFile) -> Result<&str, String> {
        self.content = file.read()?;
        self.file = Some(file);
        self.process()
    }

    /// Returns the FSM after all content was processed.
    fn finish(self) -> Box<Fsm> {
        let mut fsm = self.fsm;
        fsm.source_file = self.file;
        fsm
    }

    /// Process all events from current content
    fn process(&mut self) -> Result<&str, String> {
        #[cfg(feature = "Debug_Reader")]

        debug!(">>> Reading {:?}", self.file);

        // XML: All line breaks are read as "\n".
        if self.content.contains('\r') {
            self.content = self.content.replace("\r\n", "\n").replace('\r', "\n");
        }

        // @TODO: reader needs a mutable reference to "content", for processing user content we need a read-only-ref.
        // How we can share instead of "clone"?
        let ct = self.content.clone();
        let mut reader = XReader::from_str(ct.as_str());
        reader.config_mut().trim_text(true);

        loop {
            match reader.read_event() {
                Err(e) => {
                    #[cfg(feature = "Debug_Reader")]

                    debug!("<<< {:?}", self.file);
                    return Err(format!(
                        "Error at position {}: {:?}",
                        reader.buffer_position(),
                        e
                    ));
                }
                Ok(Event::Eof) => break,
                Ok(Event::Start(e)) if Self::is_foreign(&reader, &e) => {
                    #[cfg(feature = "Debug_Reader")]
                    debug!("Ignored foreign element {}", e.name().as_ref());
                    Self::read_to_end(&mut reader, e.name())?;
                }
                Ok(Event::Empty(e)) if Self::is_foreign(&reader, &e) => {
                    #[cfg(feature = "Debug_Reader")]
                    debug!("Ignored foreign element {}", e.name().as_ref());
                }
                Ok(Event::Start(e)) => {
                    self.start_element(&mut reader, &e, true)?;
                }
                Ok(Event::End(e)) => {
                    self.end_element(e.local_name().as_ref())?;
                }
                Ok(Event::Empty(e)) => {
                    // Element without content.
                    self.start_element(&mut reader, &e, false)?;
                    self.end_element(e.local_name().as_ref())?;
                }
                // Text between the elements is ignored, but illegal references are errors.
                Ok(Event::GeneralRef(e)) => {
                    unescape(&format!("&{};", &*e)).map_err(|err| {
                        format!("Error at position {}: {:?}", reader.buffer_position(), err)
                    })?;
                }
                Ok(Event::Comment(_e)) => {
                    #[cfg(feature = "Debug_Reader")]
                    debug!("Comment :{}", &*_e)
                }

                // Ignore other
                Ok(_e) => {
                    #[cfg(feature = "Debug_Reader")]
                    debug!("Ignored SAX Event {:?}", _e)
                }
            }
        }
        #[cfg(feature = "Debug_Reader")]

        debug!("<<< {:?}", self.file);
        if self.fsm.pseudo_root == 0 {
            return Err(format!("Missing <{}> element", TAG_SCXML));
        }
        Ok("ok")
    }

    fn push(&mut self, tag: &str, qualified_tag: &str) {
        self.stack.push(ReaderStackItem::new(&self.current));
        self.current.current_tag = tag.to_string();
        self.current.qualified_tag = qualified_tag.to_string();
    }

    fn pop(&mut self) {
        if let Some(p) = self.stack.pop() {
            self.current = p;
        }
    }

    fn generate_name(&mut self) -> String {
        self.id_count += 1;
        format!("__id{}", self.id_count)
    }

    fn create_source(&mut self, src: &str) -> Data {
        Data::Source(SourceCode::new(
            src,
            SOURCE_ID_COUNTER.fetch_add(1, Ordering::Relaxed),
        ))
    }

    fn create_source_moved(&mut self, src: String) -> Data {
        Data::Source(SourceCode::new_move(
            src,
            SOURCE_ID_COUNTER.fetch_add(1, Ordering::Relaxed),
        ))
    }

    fn parse_location_expressions(&mut self, location_expr: &str, targets: &mut Vec<String>) {
        location_expr.split_ascii_whitespace().for_each(|location| {
            targets.push(location.to_string());
        });
    }

    fn parse_state_specification(&mut self, target_name: &str, targets: &mut Vec<StateId>) {
        target_name
            .split_ascii_whitespace()
            .for_each(|target| targets.push(self.get_or_create_state(target, false)));
    }

    fn parse_boolean(&mut self, value: &Option<&String>, default: bool) -> bool {
        match value {
            Some(val) => val.eq_ignore_ascii_case("true"),
            None => default,
        }
    }

    fn get_state_by_id_mut(&mut self, id: StateId) -> &mut State {
        self.fsm.get_state_by_id_mut(id)
    }

    fn get_current_state(&mut self) -> R<&mut State> {
        let id = self.current.current_state;
        if id == 0 {
            return Err("Internal error: Current State is unknown".to_string());
        }
        Ok(self.get_state_by_id_mut(id))
    }

    fn get_current_transition(&mut self) -> R<&mut Transition> {
        let id = self.current.current_transition;
        if id == 0 {
            return Err("Internal error: Current Transition is unknown".to_string());
        }
        Ok(self.fsm.get_transition_by_id_mut(id))
    }

    /// Starts a new block of executable content.\
    /// A stack is used to handle nested executable content.
    /// This stack works independent of the main element stack, but should be
    /// considered as synchronized with it.
    /// # Arguments
    /// * `stack` - If true, the current block is put on stack,
    ///             continued after the matching [get_executable_content](Self::get_executable_content).
    ///             If false, the current stack is discarded.
    /// * `tag`   - Tag for which this block was started. Used to mark the block for later clean-up.
    fn start_executable_content_block(
        &mut self,
        stack: bool,
        tag: &'static str,
    ) -> ExecutableContentId {
        if stack {
            #[cfg(feature = "Debug_Reader")]

            debug!(
                " push executable content block #{} {}",
                self.current_executable_content, tag
            );
            self.executable_content_stack
                .push((self.current_executable_content, tag));
        } else {
            self.executable_content_stack.clear();
        }
        self.current_executable_content =
            (self.fsm.executableContent.len() + 1) as ExecutableContentId;
        #[cfg(feature = "Debug_Reader")]
        debug!(
            " start executable content block #{}",
            self.current_executable_content
        );
        self.fsm.executableContent.push(Vec::new());
        self.current_executable_content
    }

    /// Get the last entry for the current content block.
    fn get_last_executable_content_entry_for_block(
        &mut self,
        ec_id: ExecutableContentId,
    ) -> Option<&mut dyn ExecutableContent> {
        let v = self.fsm.executableContent.get_mut((ec_id - 1) as usize);
        match v {
            Some(vc) => vc.last_mut().map(|e| e.as_mut()),
            None => None,
        }
    }

    /// Ends the current executable content block and returns the old block id.\
    /// The current id is reset to 0 or popped from stack if the stack is not empty.
    /// See [start_executable_content](Self::start_executable_content).
    fn end_executable_content_block(&mut self, tag: &'static str) -> R<ExecutableContentId> {
        if self.current_executable_content == 0 {
            Err("Try to get executable content in unsupported document part.".to_string())
        } else {
            let ec_id = self.current_executable_content;
            #[cfg(feature = "Debug_Reader")]
            debug!(" end executable content block #{}", ec_id);
            match self.executable_content_stack.pop() {
                Some((oec_id, oec_tag)) => {
                    self.current_executable_content = oec_id;
                    #[cfg(feature = "Debug_Reader")]
                    debug!(" pop executable content block #{} {}", oec_id, oec_tag);
                    if (!tag.is_empty()) && tag.ne(oec_tag) {
                        self.end_executable_content_block(tag)?;
                    }
                }
                None => {
                    self.current_executable_content = 0;
                }
            };
            // Ids start with 1, so the id of the last block is equal to the number of blocks.
            Ok(if self.fsm.executableContent.len() >= (ec_id as usize) {
                ec_id
            } else {
                0
            })
        }
    }

    /// Adds content to the current executable content block.
    fn add_executable_content(&mut self, ec: Box<dyn ExecutableContent>) -> R {
        if self.current_executable_content == 0 {
            return Err("Try to add executable content to unsupported document part.".to_string());
        } else {
            #[cfg(feature = "Debug_Reader")]

            debug!(
                "Adding Executable Content '{}' to #{}",
                ec.get_type(),
                self.current_executable_content
            );
            self.fsm
                .executableContent
                .get_mut((self.current_executable_content - 1) as usize)
                .ok_or_else(|| "Internal Error: executable content block not found".to_string())?
                .push(ec);
        }
        Ok(())
    }

    fn get_parent_tag(&self) -> &str {
        let mut r = "";
        if !self.stack.is_empty() {
            r = self.stack.last().as_ref().unwrap().current_tag.as_str();
        }
        r
    }

    pub fn verify_parent_tag(&self, name: &str, allowed_parents: &[&str]) -> R<&str> {
        let parent_tag = self.get_parent_tag();
        if !allowed_parents.contains(&parent_tag) {
            let mut allowed_parents_s = "".to_string();
            let len = allowed_parents.len();
            for (i, ai) in allowed_parents.iter().enumerate() {
                allowed_parents_s += format!(
                    "{}<{}>",
                    if i > 0 {
                        if i < (len - 1) {
                            ", "
                        } else {
                            " or "
                        }
                    } else {
                        ""
                    },
                    ai
                )
                .as_str();
            }
            return Err(format!(
                "<{}> inside <{}>. Only allowed inside {}",
                name, parent_tag, allowed_parents_s
            ));
        }
        Ok(parent_tag)
    }

    fn get_or_create_state(&mut self, name: &str, parallel: bool) -> StateId {
        let m = self.fsm.statesNames.get(name).cloned();
        match m {
            None => {
                let mut s = State::new(name);
                s.id = (self.fsm.states.len() + 1) as StateId;
                s.is_parallel = parallel;
                let sid = s.id;
                self.fsm.statesNames.insert(s.name.clone(), s.id); // s.id, s);
                self.fsm.states.push(s);
                sid
            }
            Some(id) => {
                if parallel {
                    self.fsm
                        .states
                        .get_mut((id - 1) as usize)
                        .unwrap()
                        .is_parallel = true;
                }
                id
            }
        }
    }

    fn get_or_create_state_with_attributes(
        &mut self,
        attr: &AttributeMap,
        parallel: bool,
        parent: StateId,
    ) -> StateId {
        let sname = match attr.get(ATTR_ID) {
            None => self.generate_name(),
            Some(id) => id.clone(),
        };
        let id = self.get_or_create_state(&sname, parallel);

        let initial;
        match attr.get(ATTR_INITIAL) {
            None => initial = 0,
            Some(id_refs) => {
                // Create initial-transition with the initial states
                let mut t = Transition::new();
                t.doc_id = DOC_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
                t.transition_type = TransitionType::Internal;
                t.source = id;
                initial = t.id;
                self.parse_state_specification(id_refs, &mut t.target);
                #[cfg(feature = "Debug_Reader")]

                debug!(
                    " {}#{}.initial = {} -> {}",
                    sname,
                    id,
                    initial,
                    vec_to_string(&t.target)
                );
                self.fsm.transitions.insert(t.id, t);
            }
        }

        let state = self.get_state_by_id_mut(id);
        if initial != 0 {
            state.initial = initial;
        }
        state.doc_id = DOC_ID_COUNTER.fetch_add(1, Ordering::Relaxed);

        if parent != 0 {
            state.parent = parent;
            let parent_state = self.get_state_by_id_mut(parent);
            #[cfg(feature = "Debug_Reader")]

            debug!(
                " state #{} {}{} parent {}",
                id,
                if parallel { "(parallel) " } else { "" },
                sname,
                parent_state.name
            );
            if !parent_state.states.contains(&id) {
                parent_state.states.push(id);
            }
        } else {
            #[cfg(feature = "Debug_Reader")]

            debug!(
                " state #{} {}{} no parent",
                id,
                if parallel { "(parallel) " } else { "" },
                sname
            );
        }

        id
    }

    fn get_required_attr<'a>(tag: &str, attribute: &str, attr: &'a AttributeMap) -> R<&'a String> {
        attr.get(attribute)
            .ok_or_else(|| format!("<{}> requires attribute {}", tag, attribute))
    }

    /// True if the path starts with a drive letter, like "C:/test.scxml". It would be a valid URL
    /// with the scheme "c".
    fn has_drive_letter(path: &str) -> bool {
        matches!(path.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
    }

    /// Reads from a URL or a path. Returns the content and, if it wasn't loaded from the web, the file.\
    /// Fails if the access is not allowed.\
    /// The current file isn't changed, as relative paths start at the file that contains them.
    fn read_from_url(&self, url_s: &str) -> Result<(String, Option<SourceFile>), String> {
        match Self::get_web_address(url_s) {
            Err(path) => self.read_from_path(&path),
            #[cfg(target_arch = "wasm32")]
            Ok(_) => Err(format!("Can't load {}, there is no web access", url_s)),
            #[cfg(not(target_arch = "wasm32"))]
            Ok(url) => {
                #[cfg(feature = "Debug_Reader")]
                debug!("read from URL {}", url);
                self.access_limits.load(&url).map(|content| (content, None))
            }
        }
    }

    /// Returns the path as error if it's not an address in the web.
    fn get_web_address(url_s: &str) -> Result<Url, String> {
        if Self::has_drive_letter(url_s) {
            return Err(url_s.to_string());
        }
        match Url::parse(url_s) {
            Ok(url) if url.scheme() == "file" => Err(url.path().to_string()),
            Ok(url) => Ok(url),
            Err(_e) => {
                #[cfg(feature = "Debug_Reader")]
                debug!(
                    "{} is not a URI ({}). Try loading as relative path...",
                    url_s, _e
                );
                Err(url_s.to_string())
            }
        }
    }

    fn read_from_path(&self, path: &str) -> Result<(String, Option<SourceFile>), String> {
        let file = self.get_resolved_path(path)?;
        Ok((file.read()?, Some(file)))
    }

    /// A new "parallel" element started
    fn start_parallel(&mut self, attr: &AttributeMap) -> R<StateId> {
        self.verify_parent_tag(TAG_PARALLEL, &[TAG_SCXML, TAG_STATE, TAG_PARALLEL])?;
        let state_id =
            self.get_or_create_state_with_attributes(attr, true, self.current.current_state);
        self.current.current_state = state_id;
        Ok(state_id)
    }

    /// A new "final" element started
    fn start_final(&mut self, attr: &AttributeMap) -> R<StateId> {
        self.verify_parent_tag(TAG_FINAL, &[TAG_SCXML, TAG_STATE])?;
        let state_id =
            self.get_or_create_state_with_attributes(attr, false, self.current.current_state);

        self.fsm.get_state_by_id_mut(state_id).is_final = true;
        self.current.current_state = state_id;
        Ok(state_id)
    }

    /// A new "donedata" element started
    fn start_donedata(&mut self) -> R {
        self.verify_parent_tag(TAG_DONEDATA, &[TAG_FINAL])?;
        self.get_current_state()?.donedata = Some(DoneData::new());
        Ok(())
    }

    /// A new "history" element started
    fn start_history(&mut self, attr: &AttributeMap) -> R<StateId> {
        self.verify_parent_tag(TAG_HISTORY, &[TAG_STATE, TAG_PARALLEL])?;
        // Don't add history-states to "states" (parent = 0)
        let state_id = self.get_or_create_state_with_attributes(attr, false, 0);
        if self.current.current_state > 0 {
            let parent_state = self.get_current_state()?;
            parent_state.history.push(state_id);
        }
        let hstate = self.fsm.get_state_by_id_mut(state_id);
        // Assign parent manually, as we didn't gave get_or_create_state_with_attributes the parent.
        hstate.parent = self.current.current_state;

        match attr.get(TAG_TYPE) {
            None => hstate.history_type = HistoryType::Shallow,
            Some(type_name) => hstate.history_type = map_history_type(type_name),
        }
        self.current.current_state = state_id;
        Ok(state_id)
    }

    // A new "state" element started
    fn start_state(&mut self, attr: &AttributeMap) -> R<StateId> {
        self.verify_parent_tag(TAG_STATE, &[TAG_SCXML, TAG_STATE, TAG_PARALLEL])?;
        let sid = self.get_or_create_state_with_attributes(attr, false, self.current.current_state);
        self.current.current_state = sid;
        Ok(sid)
    }

    // A "datamodel" element started (node, not attribute)
    fn start_datamodel(&mut self) -> R {
        self.verify_parent_tag(TAG_DATAMODEL, &[TAG_SCXML, TAG_STATE, TAG_PARALLEL])?;
        Ok(())
    }

    fn start_data(&mut self, attr: &AttributeMap, reader: &mut XReader, has_content: bool) -> R {
        self.verify_parent_tag(TAG_DATA, &[TAG_DATAMODEL])?;

        let id = Self::get_required_attr(TAG_DATA, ATTR_ID, attr)?;
        let src = attr.get(ATTR_SRC);

        let expr = attr.get(ATTR_EXPR);

        let content = if has_content {
            self.read_content(reader)?
        } else {
            String::new()
        };

        // W3C:
        // In a conformant SCXML document, a \<data}> element may have either a 'src' or an 'expr' attribute,
        // but must not have both. Furthermore, if either attribute is present, the element must not have any children.
        // Thus 'src', 'expr' and children are mutually exclusive in the <data> element.

        // Only "expr" is an expression. The interpretation of text depends on the datamodel.
        let mut is_text = true;
        let data_value = if let Some(src_value) = src {
            if !(expr.is_none() && content.is_empty()) {
                return Err(format!(
                    "{} shall have only {}, {} or children, but not some combination of it.",
                    TAG_DATA, ATTR_SRC, ATTR_EXPR
                ));
            }

            // W3C:
            // Gives the location from which the data object should be fetched.
            // If the 'src' attribute is present, the Platform must fetch the specified object
            // at the time specified by the 'binding' attribute of \<scxml\> and must assign it as
            // the value of the data element

            match self.read_from_url(src_value) {
                Ok((source, _)) => {
                    #[cfg(feature = "Debug_Reader")]

                    debug!("src='{}':\n{}", src_value, source);
                    source
                }
                Err(e) => {
                    return Err(format!("Can't read data source '{}'. {}", src_value, e));
                }
            }
        } else if let Some(expr_value) = expr {
            if !content.is_empty() {
                return Err(format!(
                    "{} shall have only {}, {} or children, but not some combination of it.",
                    TAG_DATA, ATTR_SRC, ATTR_EXPR
                ));
            }
            is_text = false;
            expr_value.clone()
        } else {
            content
        };
        let src = if is_text {
            Data::Source(SourceCode::new_text(
                data_value,
                SOURCE_ID_COUNTER.fetch_add(1, Ordering::Relaxed),
            ))
        } else {
            self.create_source_moved(data_value)
        };
        self.get_current_state()?
            .data
            .insert(id.to_string(), create_data_arc(src));
        Ok(())
    }

    /// A "initial" element started (the element, not the attribute)
    fn start_initial(&mut self) -> R {
        self.verify_parent_tag(TAG_INITIAL, &[TAG_STATE, TAG_PARALLEL])?;
        if self.get_current_state()?.initial > 0 {
            return Err(format!(
                "<{}> must not be specified if {}-attribute was given",
                TAG_INITIAL, ATTR_INITIAL
            ));
        }
        Ok(())
    }

    fn start_invoke(&mut self, attr: &AttributeMap) -> R {
        let _parent_tag = self
            .verify_parent_tag(TAG_INVOKE, &[TAG_STATE, TAG_PARALLEL])?
            .to_string();
        let mut invoke = Invoke::new();
        invoke.doc_id = DOC_ID_COUNTER.fetch_add(1, Ordering::Relaxed);

        if let Some(type_opt) = attr.get(ATTR_TYPE) {
            invoke.type_name = self.create_source(type_opt.as_str());
        }
        if let Some(typeexpr) = attr.get(ATTR_TYPEEXPR) {
            invoke.type_expr = self.create_source(typeexpr.as_str());
        }

        // W3c: Must not occur with the 'srcexpr' attribute or the <content> element.
        if let Some(src) = attr.get(ATTR_SRC) {
            invoke.src = self.create_source(src);
        }
        if let Some(srcexpr) = attr.get(ATTR_SRCEXPR) {
            invoke.src_expr = self.create_source(srcexpr.as_str());
        }

        // TODO--
        if let Some(id) = attr.get(ATTR_ID) {
            invoke.invoke_id.clone_from(id);
        }

        invoke
            .parent_state_name
            .clone_from(&self.get_current_state()?.name);

        if let Some(idlocation) = attr.get(ATTR_IDLOCATION) {
            invoke.external_id_location.clone_from(idlocation);
        }

        if let Some(name_list) = attr.get(ATTR_NAMELIST) {
            self.parse_location_expressions(name_list, &mut invoke.name_list);
        }
        invoke.autoforward = self.parse_boolean(&attr.get(ATTR_AUTOFORWARD), false);

        self.get_current_state()?.invoke.push(invoke);
        Ok(())
    }

    fn start_finalize(&mut self, _attr: &AttributeMap) -> R {
        let _parent_tag = self
            .verify_parent_tag(TAG_FINALIZE, &[TAG_INVOKE])?
            .to_string();
        self.start_executable_content_block(false, TAG_FINALIZE);
        Ok(())
    }

    fn end_finalize(&mut self) -> R {
        let ec_id = self.end_executable_content_block(TAG_FINALIZE)?;
        self.get_current_state()?.invoke.last_mut().finalize = ec_id;
        Ok(())
    }

    fn map_transition_type(ts: &String) -> R<TransitionType> {
        match ts.to_lowercase().as_str() {
            "internal" => Ok(TransitionType::Internal),
            "external" | "" => Ok(TransitionType::External),
            _ => Err(format!("Unknown transition type '{}'", ts)),
        }
    }

    fn start_transition(&mut self, attr: &AttributeMap) -> R {
        let parent_tag = self
            .verify_parent_tag(
                TAG_TRANSITION,
                &[TAG_HISTORY, TAG_INITIAL, TAG_STATE, TAG_PARALLEL],
            )?
            .to_string();

        let mut t = Transition::new();
        t.doc_id = DOC_ID_COUNTER.fetch_add(1, Ordering::Relaxed);

        // Start script.
        self.start_executable_content_block(false, TAG_TRANSITION);

        if let Some(event) = attr.get(TAG_EVENT) {
            t.events = event
                .split_whitespace()
                .map(|s| {
                    // Strip redundant "." and ".*" suffix
                    let mut rt = s;
                    let mut do_it = true;
                    while do_it {
                        do_it = false;
                        match rt.strip_suffix(".*") {
                            None => {}
                            Some(r) => {
                                do_it = true;
                                rt = r
                            }
                        }
                        match rt.strip_suffix(".") {
                            None => {}
                            Some(r) => {
                                do_it = true;
                                rt = r
                            }
                        }
                    }
                    rt.to_string()
                })
                .collect();
            t.wildcard = t.events.contains(&"*".to_string());
        }

        if let Some(cond) = attr.get(ATTR_COND) {
            t.cond = self.create_source(cond.as_str());
        }

        let target = attr.get(ATTR_TARGET);
        match target {
            None => (),
            Some(target_name) => {
                self.parse_state_specification(target_name, &mut t.target);
            }
        }

        if let Some(trans_type) = attr.get(TAG_TYPE) {
            t.transition_type = Self::map_transition_type(trans_type)?
        }

        let state = self.get_current_state()?;

        if parent_tag.eq(TAG_INITIAL) {
            if state.initial > 0 {
                return Err(
                    "<initial> must not be specified if initial-attribute was given".to_string(),
                );
            }
            #[cfg(feature = "Debug_Reader")]

            debug!(" {}#{}.initial = {}", state.name, state.id, t.id);
            state.initial = t.id;
        } else {
            state.transitions.push(t.id);
        }
        t.source = state.id;
        self.current.current_transition = t.id;
        self.fsm.transitions.insert(t.id, t);
        Ok(())
    }

    fn end_transition(&mut self) -> R {
        let ec_id = self.end_executable_content_block(TAG_TRANSITION)?;
        let trans = self.get_current_transition()?;
        // Assign the collected content to the transition.
        trans.content = ec_id;
        Ok(())
    }

    fn start_script(&mut self, attr: &AttributeMap, reader: &mut XReader, has_content: bool) -> R {
        let at_root = self.get_parent_tag().eq(TAG_SCXML);

        if !at_root {
            self.verify_parent_tag(
                TAG_SCRIPT,
                &[
                    TAG_SCXML,
                    TAG_TRANSITION,
                    TAG_ON_EXIT,
                    TAG_ON_ENTRY,
                    TAG_IF,
                    TAG_FOR_EACH,
                    TAG_FINALIZE,
                ],
            )?;
        };

        if at_root {
            self.start_executable_content_block(false, TAG_SCRIPT);
        }

        let mut s = Expression::new();

        if let Some(file_src) = attr.get(ATTR_SRC) {
            // W3C:
            // If the script can not be downloaded within a platform-specific timeout interval,
            // the document is considered non-conformant, and the platform must reject it.
            match self.read_from_url(file_src) {
                Ok((source, _)) => {
                    #[cfg(feature = "Debug_Reader")]
                    debug!("src='{}':\n{}", file_src, source);
                    s.content = self.create_source_moved(source);
                }
                Err(e) => {
                    return Err(format!("Can't read script '{}'. {}", file_src, e));
                }
            }
        }

        let script_text = if has_content {
            self.read_content(reader)?
        } else {
            String::new()
        };

        let src = script_text.trim();

        if !src.is_empty() {
            if !s.content.is_empty() {
                return Err("<script> with 'src' attribute shall not have content.".to_string());
            }
            s.content = self.create_source_moved(src.to_string());
        }

        self.add_executable_content(Box::new(s))?;
        if at_root {
            self.fsm.script = self.end_executable_content_block(TAG_SCRIPT)?;
        }
        Ok(())
    }

    fn start_for_each(&mut self, attr: &AttributeMap) -> R {
        self.verify_parent_tag(
            TAG_FOR_EACH,
            &[
                TAG_ON_ENTRY,
                TAG_ON_EXIT,
                TAG_TRANSITION,
                TAG_FOR_EACH,
                TAG_IF,
                TAG_FINALIZE,
            ],
        )?;

        let ec_id = self.current_executable_content;
        let mut fe = ForEach::new();
        fe.array = self.create_source(Self::get_required_attr(TAG_FOR_EACH, ATTR_ARRAY, attr)?);
        fe.item
            .clone_from(Self::get_required_attr(TAG_FOR_EACH, ATTR_ITEM, attr)?);
        if let Some(index) = attr.get(ATTR_INDEX) {
            fe.index.clone_from(index);
        }
        self.add_executable_content(Box::new(fe))?;
        let content_id = self.start_executable_content_block(true, TAG_FOR_EACH);

        let ec_opt = self.get_last_executable_content_entry_for_block(ec_id);
        match get_opt_executable_content_as::<ForEach>(ec_opt) {
            Some(fe) => {
                fe.content = content_id;
            }
            None => {
                return Err(format!(
                    "Internal Error: Executable Content missing in start_for_each in block #{}",
                    ec_id
                ));
            }
        }
        Ok(())
    }

    fn end_for_each(&mut self) -> R {
        self.end_executable_content_block(TAG_FOR_EACH)?;
        Ok(())
    }

    fn start_cancel(&mut self, attr: &AttributeMap) -> R {
        self.verify_parent_tag(
            TAG_CANCEL,
            &[
                TAG_TRANSITION,
                TAG_ON_EXIT,
                TAG_ON_ENTRY,
                TAG_IF,
                TAG_FOR_EACH,
            ],
        )?;

        let sendid = attr.get(ATTR_SENDID);
        let sendidexpr = attr.get(ATTR_SENDIDEXPR);

        let mut cancel = Cancel::new();

        if let Some(sendid_value) = sendid {
            if sendidexpr.is_some() {
                return Err(format!(
                    "{}: attributes {} and {} must not occur both",
                    TAG_CANCEL, ATTR_SENDID, ATTR_SENDIDEXPR
                ));
            }
            cancel.send_id.clone_from(sendid_value);
        } else if let Some(sendidexpr_value) = sendidexpr {
            cancel.send_id_expr = self.create_source(sendidexpr_value);
        } else {
            return Err(format!(
                "{}: attribute {} or {} must be given",
                TAG_CANCEL, ATTR_SENDID, ATTR_SENDIDEXPR
            ));
        }
        self.add_executable_content(Box::new(cancel))?;
        Ok(())
    }

    fn start_on_entry(&mut self, _attr: &AttributeMap) -> R {
        self.verify_parent_tag(TAG_ON_ENTRY, &[TAG_STATE, TAG_PARALLEL, TAG_FINAL])?;
        self.start_executable_content_block(false, TAG_ON_ENTRY);
        Ok(())
    }

    fn end_on_entry(&mut self) -> R {
        let ec_id = self.end_executable_content_block(TAG_ON_ENTRY)?;
        let state = self.get_current_state()?;
        // Add the collected content to on-entry.
        state.onentry.push(ec_id);
        Ok(())
    }

    fn start_on_exit(&mut self, _attr: &AttributeMap) -> R {
        self.verify_parent_tag(TAG_ON_EXIT, &[TAG_STATE, TAG_PARALLEL, TAG_FINAL])?;
        self.start_executable_content_block(false, TAG_ON_EXIT);
        Ok(())
    }

    fn end_on_exit(&mut self) -> R {
        let ec_id = self.end_executable_content_block(TAG_ON_EXIT)?;
        let state = self.get_current_state()?;
        // Add the collected content to the on-exit.
        state.onexit.push(ec_id);
        Ok(())
    }

    fn start_if(&mut self, attr: &AttributeMap) -> R {
        self.verify_parent_tag(
            TAG_IF,
            &[
                TAG_ON_ENTRY,
                TAG_ON_EXIT,
                TAG_TRANSITION,
                TAG_FOR_EACH,
                TAG_IF,
                TAG_FINALIZE,
            ],
        )?;

        let ec_if = If::new(self.create_source(Self::get_required_attr(TAG_IF, ATTR_COND, attr)?));
        self.add_executable_content(Box::new(ec_if))?;
        let parent_content_id = self.current_executable_content;

        self.start_executable_content_block(true, TAG_IF);
        let if_cid = self.current_executable_content;

        let if_ec = self.get_last_executable_content_entry_for_block(parent_content_id);
        match get_opt_executable_content_as::<If>(if_ec) {
            Some(evc_if) => {
                evc_if.content = if_cid;
            }
            None => {
                return Err(format!(
                    "Internal Error: Executable Content missing in start_if in block #{}",
                    parent_content_id
                ));
            }
        }
        Ok(())
    }

    fn end_if(&mut self) -> R {
        let _content_id = self.end_executable_content_block(TAG_IF)?;
        Ok(())
    }

    fn start_else_if(&mut self, attr: &AttributeMap) -> R {
        self.verify_parent_tag(TAG_ELSEIF, &[TAG_IF])?;

        // Close parent <if> content block
        self.end_executable_content_block(TAG_IF)?;

        let mut if_id = self.current_executable_content;

        // Start new "else" block - will contain only one "if", replacing current "if" stack element.
        self.start_executable_content_block(true, TAG_IF);
        let else_id = self.current_executable_content;

        // Add new "if"
        let else_if =
            If::new(self.create_source(Self::get_required_attr(TAG_IF, ATTR_COND, attr)?));
        self.add_executable_content(Box::new(else_if))?;

        let else_if_content_id = self.start_executable_content_block(true, TAG_ELSEIF);

        // Put together
        let else_if_ec = self.get_last_executable_content_entry_for_block(else_id);
        match get_opt_executable_content_as::<If>(else_if_ec) {
            Some(evc_if) => {
                evc_if.content = else_if_content_id;
            }
            None => {
                return Err(format!(
                    "Internal Error: Executable Content missing in start_else_if in block #{}",
                    else_id
                ));
            }
        }

        while if_id > 0 {
            // Find matching "if" level for the new "else if"
            let if_ec = self.get_last_executable_content_entry_for_block(if_id);
            match get_opt_executable_content_as::<If>(if_ec) {
                Some(evc_if) => {
                    if evc_if.else_content > 0 {
                        // Some higher "if". Go inside else-block.
                        if_id = evc_if.else_content;
                    } else {
                        // Match, set "else-block".
                        if_id = 0;
                        evc_if.else_content = else_id;
                    }
                }
                None => {
                    return Err(
                        "Internal Error: Executable Content missing in start_else_if".to_string(),
                    );
                }
            }
        }
        Ok(())
    }

    fn start_else(&mut self, _attr: &AttributeMap) -> R {
        self.verify_parent_tag(TAG_ELSE, &[TAG_IF])?;

        // Close parent <if> content block
        self.end_executable_content_block(TAG_IF)?;

        let mut if_id = self.current_executable_content;

        // Start new "else" block, replacing "If" block.
        let else_id = self.start_executable_content_block(true, TAG_IF);

        // Put together. Set deepest else
        while if_id > 0 {
            let if_ec = self.get_last_executable_content_entry_for_block(if_id);
            match get_opt_executable_content_as::<If>(if_ec) {
                Some(evc_if) => {
                    if evc_if.else_content > 0 {
                        if_id = evc_if.else_content;
                    } else {
                        if_id = 0;
                        evc_if.else_content = else_id;
                    }
                }
                None => {
                    return Err(
                        "Internal Error: Executable Content missing in start_else".to_string()
                    );
                }
            }
        }
        Ok(())
    }

    fn start_send(&mut self, attr: &AttributeMap) -> R {
        self.verify_parent_tag(
            TAG_SEND,
            &[
                TAG_TRANSITION,
                TAG_ON_EXIT,
                TAG_ON_ENTRY,
                TAG_IF,
                TAG_FOR_EACH,
            ],
        )?;

        let mut send_params = SendParameters::new();

        let event = attr.get(ATTR_EVENT);
        let eventexpr = attr.get(ATTR_EVENTEXPR);

        if let Some(event_value) = event {
            if eventexpr.is_some() {
                return Err(format!(
                    "{}: attributes {} and {} must not occur both",
                    TAG_SEND, ATTR_EVENT, ATTR_EVENTEXPR
                ));
            }
            send_params.event = self.create_source(event_value);
        } else if let Some(eventexpr_value) = eventexpr {
            send_params.event_expr = self.create_source(eventexpr_value);
        }

        let target = attr.get(ATTR_TARGET);
        let targetexpr = attr.get(ATTR_TARGETEXPR);
        if let Some(target_val) = target {
            if targetexpr.is_some() {
                return Err(format!(
                    "{}: attributes {} and {} must not occur both",
                    TAG_SEND, ATTR_TARGET, ATTR_TARGETEXPR
                ));
            }
            send_params.target = self.create_source(target_val);
        } else if let Some(targetexpr_value) = targetexpr {
            send_params.target_expr = self.create_source(targetexpr_value);
        }

        let type_attr = attr.get(ATTR_TYPE);
        let typeexpr = attr.get(ATTR_TYPEEXPR);
        if let Some(type_attr_value) = type_attr {
            if typeexpr.is_some() {
                return Err(format!(
                    "{}: attributes {} and {} must not occur both",
                    TAG_SEND, ATTR_TYPE, ATTR_TYPEEXPR
                ));
            }
            send_params.type_value = self.create_source(type_attr_value);
        } else if let Some(typeexpr_value) = typeexpr {
            send_params.type_expr = self.create_source(typeexpr_value);
        }

        let id = attr.get(ATTR_ID);
        let idlocation = attr.get(ATTR_IDLOCATION);
        if let Some(id_value) = id {
            if idlocation.is_some() {
                return Err(format!(
                    "{}: attributes {} and {} must not occur both",
                    TAG_SEND, ATTR_ID, ATTR_IDLOCATION
                ));
            }
            send_params.name.clone_from(id_value);
        } else if let Some(idlocation_value) = idlocation {
            send_params.name_location.clone_from(idlocation_value);
        }

        let delay_attr = attr.get(ATTR_DELAY);
        let delay_expr_attr = attr.get(ATTR_DELAYEXPR);

        if let Some(delay_expr_attr_value) = delay_expr_attr {
            if delay_attr.is_some() {
                return Err(format!(
                    "{}: attributes {} and {} must not occur both",
                    TAG_SEND, ATTR_DELAY, ATTR_DELAYEXPR
                ));
            }
            send_params.delay_expr = self.create_source(delay_expr_attr_value);
        } else if let Some(delay_value) = delay_attr {
            if !delay_value.is_empty() && type_attr.is_some_and(|t| t.eq(TARGET_INTERNAL)) {
                return Err(format!(
                    "{}: {} with {} {} is not possible",
                    TAG_SEND,
                    ATTR_DELAY,
                    ATTR_TARGET,
                    type_attr.map_or("", |t| t.as_str())
                ));
            }
            let delayms = parse_duration_to_milliseconds(delay_value);
            if delayms < 0 {
                return Err(format!(
                    "{}: {} with illegal value '{}'",
                    TAG_SEND, ATTR_DELAY, delay_value
                ));
            } else {
                send_params.delay_ms = delayms as u64;
            }
        }

        if let Some(name_list_value) = attr.get(ATTR_NAMELIST) {
            self.parse_location_expressions(name_list_value, &mut send_params.name_list);
        }
        send_params
            .parent_state_name
            .clone_from(&self.get_current_state()?.name);
        self.add_executable_content(Box::new(send_params))?;
        Ok(())
    }

    /// Checks if an element belongs to some other namespace than SCXML or XInclude, for example
    /// data of a graphical editor. Such elements are ignored with their content.\
    /// Elements without a prefix or with an undeclared prefix are handled as SCXML.
    fn is_foreign(reader: &XReader, e: &BytesStart) -> bool {
        let name = e.name();
        name.prefix().is_some()
            && matches!(
                reader.resolver().resolve_element(name).0,
                ResolveResult::Bound(Namespace(ns)) if ns != NS_SCXML && ns != NS_XINCLUDE
            )
    }

    /// Skips the content of an element, including the end-tag. Returns the range of the content.
    fn read_to_end(reader: &mut XReader, name: QName) -> R<Range<u64>> {
        reader.read_to_end(name).map_err(|e| {
            // The details are only available as source.
            let details = e.source().map(|s| format!(": {}", s)).unwrap_or_default();
            format!("XML invalid. {}{}", e, details)
        })
    }

    /// Reads the content of the current element until its end-tag is encountered.\
    /// Text is decoded. Content that contains elements is returned as XML, see "normalize_xml".
    fn read_content(&mut self, reader: &mut XReader) -> R<String> {
        let namespaces = reader.resolver().clone();
        // Scripts often contain "&&", see "decode_text".
        reader.config_mut().allow_dangling_amp = true;
        let span = Self::read_to_end(reader, QName(&self.current.qualified_tag));
        reader.config_mut().allow_dangling_amp = false;
        let span = span?;
        let raw = self.content[(span.start as usize)..(span.end as usize)].trim();
        let content = match decode_text(raw) {
            Some(text) => text.trim().to_string(),
            None => normalize_xml(raw, &namespaces),
        };
        #[cfg(feature = "Debug_Reader")]
        debug!(
            "{} content {} - {}: {}",
            self.current.current_tag, span.start, span.end, content
        );
        // Remove element from stack
        self.pop();

        Ok(content)
    }

    fn start_content(&mut self, attr: &AttributeMap, reader: &mut XReader, has_content: bool) -> R {
        self.verify_parent_tag(TAG_CONTENT, &[TAG_SEND, TAG_INVOKE, TAG_DONEDATA])?;

        let parent_tag = self.get_parent_tag().to_string();
        let expr = attr.get(ATTR_EXPR);

        let content = if has_content {
            Some(self.read_content(reader)?)
        } else {
            None
        };

        // W3C:
        // A conformant SCXML document must not specify both the 'expr' attribute and child content.
        if expr.is_some() && content.is_some() {
            return Err(format!(
                "{} shall have only {} or children, but not both.",
                TAG_CONTENT, ATTR_EXPR
            ));
        }

        let content_data = match content {
            Some(src) => Data::String(src),
            None => Data::None(),
        };

        match parent_tag.as_str() {
            TAG_DONEDATA => {
                let state = self.get_current_state()?;
                match state.donedata.as_mut() {
                    Some(dd) => {
                        dd.content = Some(CommonContent {
                            content: content_data,
                            content_expr: expr.map(|x| x.to_string()),
                        });
                    }
                    None => {
                        return Err("Internal Error: donedata-Option not initialized".to_string())
                    }
                }
            }
            TAG_INVOKE => {
                let state = self.get_current_state()?;
                let invoke = state.invoke.last_mut();
                invoke.content = Some(CommonContent {
                    content: content_data,
                    content_expr: expr.map(|x| x.to_string()),
                });
            }
            TAG_SEND => {
                let ec_id = self.current_executable_content;
                let ec = self.get_last_executable_content_entry_for_block(ec_id);
                if let Some(ec) = ec {
                    let send = get_safe_executable_content_as::<SendParameters>(ec);
                    if expr.is_some() || !content_data.is_empty() {
                        send.content = Some(CommonContent {
                            content_expr: Option::map(expr, |v| v.clone()),
                            content: content_data,
                        });
                    }
                }
            }
            _ => {
                return Err(format!(
                    "Internal Error: invalid parent-tag <{}> in start_content",
                    parent_tag
                ))
            }
        }
        Ok(())
    }

    fn start_param(&mut self, attr: &AttributeMap) -> R {
        self.verify_parent_tag(TAG_PARAM, &[TAG_SEND, TAG_INVOKE, TAG_DONEDATA])?;

        let parent_tag = self.get_parent_tag().to_string();

        let mut param = Parameter::new();

        param
            .name
            .clone_from(Self::get_required_attr(TAG_PARAM, ATTR_NAME, attr)?);
        let expr = attr.get(ATTR_EXPR);
        if let Some(expr_value) = expr {
            param.expr.clone_from(expr_value);
        }
        let location = attr.get(ATTR_LOCATION);
        if let Some(location_value) = location {
            if expr.is_some() {
                return Err(format!(
                    "{} shall have only {} or {}, but not both.",
                    TAG_PARAM, ATTR_LOCATION, ATTR_EXPR
                ));
            }
            param.location = location_value.to_string();
        }

        match parent_tag.as_str() {
            TAG_SEND => {
                let ec_id = self.current_executable_content;
                let ec = self.get_last_executable_content_entry_for_block(ec_id);
                let send = get_safe_executable_content_as::<SendParameters>(
                    ec.ok_or_else(|| "Internal Error: <param> without <send>".to_string())?,
                );
                push_param(&mut send.params, param);
            }
            TAG_INVOKE => {
                let state = self.get_current_state()?;
                push_param(&mut state.invoke.last_mut().params, param);
            }
            TAG_DONEDATA => {
                let state = self.get_current_state()?;
                match state.donedata.as_mut() {
                    Some(dd) => {
                        push_param(&mut dd.params, param);
                    }
                    None => {
                        return Err("Internal Error: donedata-Option not initialized".to_string())
                    }
                }
            }
            _ => {
                return Err(format!(
                    "Internal Error: invalid parent-tag <{}> in start_param",
                    parent_tag
                ))
            }
        }
        Ok(())
    }

    fn start_log(&mut self, attr: &AttributeMap) -> R {
        self.verify_parent_tag(
            TAG_LOG,
            &[
                TAG_TRANSITION,
                TAG_ON_EXIT,
                TAG_ON_ENTRY,
                TAG_IF,
                TAG_FOR_EACH,
                TAG_FINALIZE,
            ],
        )?;
        let label = attr.get(ATTR_LABEL);
        let expr = attr.get(ATTR_EXPR);
        // Both attributes are optional.
        if label.is_some() || expr.is_some() {
            let expression = self.create_source(expr.map_or("", |expr| expr.as_str()));
            self.add_executable_content(Box::new(Log::new(&label, expression)))?;
        }
        Ok(())
    }

    fn start_assign(&mut self, attr: &AttributeMap, reader: &mut XReader, has_content: bool) -> R {
        self.verify_parent_tag(
            TAG_ASSIGN,
            &[
                TAG_TRANSITION,
                TAG_ON_EXIT,
                TAG_ON_ENTRY,
                TAG_IF,
                TAG_FOR_EACH,
                TAG_FINALIZE,
            ],
        )?;

        let mut assign = Assign::new();
        assign.location =
            self.create_source(Self::get_required_attr(TAG_ASSIGN, ATTR_LOCATION, attr)?);

        let expr = attr.get(ATTR_EXPR);
        if let Some(expr_value) = expr {
            assign.expr = self.create_source(expr_value);
        }

        let assign_text = if has_content {
            format!(
                "\"{}\"",
                self.read_content(reader)?
                    .replace("\"", "\\\"")
                    .replace("\n", " ")
            )
        } else {
            String::new()
        };

        let assign_src = assign_text.trim();

        if !assign_src.is_empty() {
            if !assign.expr.is_empty() {
                return Err("<assign> with 'expr' attribute shall not have content.".to_string());
            }
            assign.expr = self.create_source_moved(assign_src.to_string());
        }

        self.add_executable_content(Box::new(assign))?;
        Ok(())
    }

    fn start_raise(&mut self, attr: &AttributeMap) -> R {
        self.verify_parent_tag(
            TAG_RAISE,
            &[
                TAG_TRANSITION,
                TAG_ON_EXIT,
                TAG_ON_ENTRY,
                TAG_IF,
                TAG_FOR_EACH,
            ],
        )?;

        let mut raise = Raise::new();
        raise
            .event
            .clone_from(Self::get_required_attr(TAG_RAISE, ATTR_EVENT, attr)?);

        self.add_executable_content(Box::new(raise))?;
        Ok(())
    }

    fn start_scxml(&mut self, attr: &AttributeMap) -> R {
        if self.in_scxml {
            return Err(format!("Only one <{}> allowed", TAG_SCXML));
        }
        self.in_scxml = true;
        match attr.get(ATTR_NAME) {
            Some(n) => {
                self.fsm.name.clone_from(n);
            }
            None => {
                // Keeps the name of the file, if known.
            }
        }
        if let Some(datamodel) = attr.get(ATTR_DATAMODEL) {
            #[cfg(feature = "Debug_Reader")]
            debug!(" scxml.datamodel = {}", datamodel);
            self.fsm.datamodel = datamodel.to_string();
        }

        if let Some(binding) = attr.get(ATTR_BINDING) {
            match BindingType::from_str(binding) {
                Ok(t) => {
                    self.fsm.binding = t;
                }
                Err(_e) => return Err(format!("{}: unsupported value {}", ATTR_BINDING, binding)),
            }
        }
        let version = attr.get(TAG_VERSION);
        if let Some(version_value) = version {
            self.fsm.version.clone_from(version_value);
            #[cfg(feature = "Debug_Reader")]
            debug!(" scxml.version = {}", version_value);
        }
        self.fsm.pseudo_root = self.get_or_create_state_with_attributes(attr, false, 0);
        self.current.current_state = self.fsm.pseudo_root;
        Ok(())
    }

    fn end_scxml(&mut self) -> R {
        self.set_default_initial(self.fsm.pseudo_root);
        // All states are declared now, also the ones of included files.
        self.fsm.check_state_references()
    }

    fn set_default_initial(&mut self, id: StateId) {
        let state = self.get_state_by_id_mut(id);
        if state.initial == 0 {
            //  W3C: If not specified, the default initial state is the first child state in document order.
            match state.states.first() {
                None => {
                    // No states at all
                }
                Some(first_state) => {
                    let mut t = Transition::new();
                    state.initial = t.id;
                    // Same as for the attribute. Otherwise the root is entered like a state.
                    t.transition_type = TransitionType::Internal;
                    t.source = state.id;
                    t.target.push(*first_state);
                    self.fsm.transitions.insert(t.id, t);
                }
            }
        }
    }

    fn end_state(&mut self) -> R {
        //  W3C: If not specified, the default initial state is the first child state in document order.
        self.set_default_initial(self.current.current_state);
        Ok(())
    }

    fn start_element(&mut self, reader: &mut XReader, e: &BytesStart, has_content: bool) -> R {
        let n = e.local_name();
        let name = n.as_ref();
        self.push(name, e.name().as_ref());

        #[cfg(feature = "Debug_Reader")]
        debug!("Start Element {}", name);

        let attr = &decode_attributes(&mut e.attributes())?;

        match name {
            TAG_INCLUDE => {
                self.include(attr)?;
            }
            TAG_SCXML => {
                self.start_scxml(attr)?;
            }
            TAG_DATAMODEL => {
                self.start_datamodel()?;
            }
            TAG_DATA => {
                self.start_data(attr, reader, has_content)?;
            }
            TAG_STATE => {
                self.start_state(attr)?;
            }
            TAG_PARALLEL => {
                self.start_parallel(attr)?;
            }
            TAG_FINAL => {
                self.start_final(attr)?;
            }
            TAG_DONEDATA => {
                self.start_donedata()?;
            }
            TAG_HISTORY => {
                self.start_history(attr)?;
            }
            TAG_INITIAL => {
                self.start_initial()?;
            }
            TAG_INVOKE => {
                self.start_invoke(attr)?;
            }
            TAG_TRANSITION => {
                self.start_transition(attr)?;
            }
            TAG_FINALIZE => {
                self.start_finalize(attr)?;
            }
            TAG_ON_ENTRY => {
                self.start_on_entry(attr)?;
            }
            TAG_ON_EXIT => {
                self.start_on_exit(attr)?;
            }
            TAG_SCRIPT => {
                self.start_script(attr, reader, has_content)?;
            }
            TAG_RAISE => {
                self.start_raise(attr)?;
            }
            TAG_SEND => {
                self.start_send(attr)?;
            }
            TAG_PARAM => {
                self.start_param(attr)?;
            }
            TAG_CONTENT => {
                self.start_content(attr, reader, has_content)?;
            }
            TAG_LOG => {
                self.start_log(attr)?;
            }
            TAG_ASSIGN => {
                self.start_assign(attr, reader, has_content)?;
            }
            TAG_FOR_EACH => {
                self.start_for_each(attr)?;
            }
            TAG_CANCEL => {
                self.start_cancel(attr)?;
            }
            TAG_IF => {
                self.start_if(attr)?;
            }
            TAG_ELSE => {
                self.start_else(attr)?;
            }
            TAG_ELSEIF => {
                self.start_else_if(attr)?;
            }
            _ => {
                #[cfg(feature = "Debug_Reader")]
                debug!("Ignored tag {}", name)
            }
        }
        Ok(())
    }

    /// Try to resolve the file name relative to the current file or include paths.
    /// Searches the path relative to the current file, then relative to the include paths, both
    /// without leading slashes. At last, it's used as absolute path.
    fn get_resolved_path(&self, path: &str) -> Result<SourceFile, String> {
        self.access_limits.resolve(
            path,
            self.file.as_ref(),
            self.search_working_directory,
            &self.include_paths,
        )
    }

    /// Handle a XInclude include element.
    /// See https://www.w3.org/TR/xinclude/
    /// Only parse="text" and "href" with a relative path are supported, also no "xpointer" etc.
    fn include(&mut self, attr: &AttributeMap) -> R {
        let href = Self::get_required_attr(TAG_INCLUDE, TAG_HREF, attr)?;
        if attr.get(ATTR_PARSE).is_none_or(|p| p.ne("text")) {
            return Err(format!(
                "{}: only {}='text' is supported",
                TAG_INCLUDE, ATTR_PARSE
            ));
        }
        let xpointer = attr.get(ATTR_XPOINTER);
        if xpointer.is_some() {
            return Err(format!(
                "{}: {} is not supported",
                TAG_INCLUDE, ATTR_XPOINTER
            ));
        }

        // remove "include" from parent-stack as long as we read the content.
        self.pop();

        match self.get_resolved_path(href.as_str()) {
            Ok(src) => {
                let org_file = mem::take(&mut self.file);
                let org_content = mem::take(&mut self.content);
                let name = src.to_string();
                if let Err(e) = self.process_file(src) {
                    return Err(format!("Failed to read {:?}. {}", name, e));
                }
                self.file = org_file;
                self.content = org_content;
            }
            Err(err) => {
                return Err(format!("Can resolve path {}: {}", href, err));
            }
        }

        self.push(TAG_INCLUDE, TAG_INCLUDE);
        Ok(())
    }

    /// Called from SAX handler if some end-tag was read.
    fn end_element(&mut self, name: &str) -> R {
        if !self.current.current_tag.eq(name) {
            return Err(format!(
                "Illegal end-tag {:?}, expected {:?}",
                &name, &self.current.current_tag
            ));
        }
        #[cfg(feature = "Debug_Reader")]

        debug!("End Element {}", name);
        match name {
            TAG_SCXML => {
                self.end_scxml()?;
            }
            TAG_IF => {
                self.end_if()?;
            }
            TAG_TRANSITION => {
                self.end_transition()?;
            }
            TAG_ON_EXIT => {
                self.end_on_exit()?;
            }
            TAG_ON_ENTRY => {
                self.end_on_entry()?;
            }
            TAG_FOR_EACH => {
                self.end_for_each()?;
            }
            TAG_FINALIZE => {
                self.end_finalize()?;
            }
            TAG_STATE => {
                self.end_state()?;
            }
            _ => {}
        }
        self.pop();
        Ok(())
    }
}

/**
 * Decodes attributes into a hash-map
 */
fn decode_attributes(attr: &mut Attributes) -> R<AttributeMap> {
    attr.map(|attr_result| match attr_result {
        Ok(a) => {
            let value = decode_attribute_value(&a.value)
                .map_err(|err| format!("unable to read attribute value {:?}, {:?}", &a, err))?;
            Ok((a.key.as_ref().to_string(), value))
        }
        Err(err) => Err(format!(
            "unable to read key in DefaultSettings, err = {:?}",
            err
        )),
    })
    .collect()
}

/// Writes XML in a uniform way, as javaFSM does: without comments, with double quotes and with the declarations of
/// all prefixes that are used. Returns malformed content unmodified.\
/// outer - The namespaces at the start of the content.
fn normalize_xml(raw: &str, outer: &NamespaceResolver) -> String {
    try_normalize_xml(raw, outer).unwrap_or_else(|| raw.to_string())
}

fn try_normalize_xml(raw: &str, outer: &NamespaceResolver) -> Option<String> {
    let mut reader = Reader::from_str(raw);
    reader.config_mut().allow_dangling_amp = true;
    let mut xml = String::with_capacity(raw.len());
    // The declared prefixes of the open elements.
    let mut prefixes: Vec<Vec<String>> = Vec::new();
    // True if the last start-tag is not closed.
    let mut is_open = false;
    loop {
        let event = reader.read_event().ok()?;
        if is_open && !matches!(event, Event::End(_)) {
            xml.push('>');
            is_open = false;
        }
        match event {
            Event::Start(e) => {
                let declared = append_start_tag(&mut xml, &e, &prefixes, outer)?;
                prefixes.push(declared);
                is_open = true;
            }
            Event::Empty(e) => {
                append_start_tag(&mut xml, &e, &prefixes, outer)?;
                xml.push_str("/>");
            }
            Event::End(e) => {
                prefixes.pop()?;
                if is_open {
                    xml.push_str("/>");
                } else {
                    xml.push_str(&format!("</{}>", e.name().as_ref()));
                }
                is_open = false;
            }
            Event::Text(t) => append_escaped(&mut xml, &t, false),
            Event::CData(t) => append_escaped(&mut xml, &t, false),
            // See "decode_text"
            Event::GeneralRef(r) => {
                let reference = format!("&{};", &*r);
                let text = unescape(&reference).unwrap_or(Cow::Borrowed(&reference));
                append_escaped(&mut xml, &text, false);
            }
            Event::Eof => return Some(xml.trim().to_string()),
            // Comments etc.
            _ => {}
        }
    }
}

/// Appends the start-tag without the closing bracket. Returns the prefixes that are declared by it.
fn append_start_tag(
    xml: &mut String,
    e: &BytesStart,
    open: &[Vec<String>],
    outer: &NamespaceResolver,
) -> Option<Vec<String>> {
    let mut declared: Vec<String> = Vec::new();
    let mut attributes: Vec<(String, String)> = Vec::new();
    xml.push('<');
    xml.push_str(e.name().as_ref());
    for attribute in e.attributes() {
        let attribute = attribute.ok()?;
        let name: &str = attribute.key.as_ref();
        let value = decode_attribute_value(&attribute.value).ok()?;
        if name == "xmlns" || name.starts_with("xmlns:") {
            declared.push(name.trim_start_matches("xmlns").replace(':', ""));
            append_attribute(xml, name, &value);
        } else {
            attributes.push((name.to_string(), value));
        }
    }

    // Declares a prefix that was declared outside the content. It would be illegal XML otherwise.
    let mut declare_missing = |xml: &mut String, name: &str| {
        let Some(prefix) = QName(name).prefix() else {
            return;
        };
        let name: &str = prefix.as_ref();
        if name == "xml"
            || declared
                .iter()
                .chain(open.iter().flatten())
                .any(|p| p == name)
        {
            return;
        }
        if let ResolveResult::Bound(Namespace(ns)) = outer.resolve_prefix(Some(prefix), true) {
            // The resolver doesn't decode the references.
            let ns = decode_attribute_value(ns).unwrap_or_else(|_| ns.to_string());
            append_attribute(xml, &format!("xmlns:{}", name), &ns);
            declared.push(name.to_string());
        }
    };
    declare_missing(xml, e.name().as_ref());
    for (name, value) in &attributes {
        declare_missing(xml, name);
        append_attribute(xml, name, value);
    }
    Some(declared)
}

fn append_attribute(xml: &mut String, name: &str, value: &str) {
    xml.push_str(&format!(" {}=\"", name));
    append_escaped(xml, value, true);
    xml.push('"');
}

fn append_escaped(xml: &mut String, text: &str, is_attribute: bool) {
    for c in text.chars() {
        match c {
            '&' => xml.push_str("&amp;"),
            '<' => xml.push_str("&lt;"),
            '"' if is_attribute => xml.push_str("&quot;"),
            // Would be converted to spaces in attributes.
            '\n' | '\t' if is_attribute => xml.push_str(&format!("&#{};", c as u32)),
            '\r' => xml.push_str("&#13;"),
            '>' if !is_attribute && xml.ends_with("]]") => xml.push_str("&gt;"),
            _ => xml.push(c),
        }
    }
}

/// Decodes the value of an attribute. As defined by XML, line breaks and tabs are read as spaces if they are
/// not written as reference.
fn decode_attribute_value(raw: &str) -> Result<String, EscapeError> {
    let value = raw.replace(['\n', '\r', '\t'], " ");
    unescape(&value).map(|value| value.to_string())
}

/// Decodes XML text: references are replaced, CDATA sections are unwrapped and comments removed.\
/// Returns None if the content contains elements or is not well-formed. As scripts often contain
/// "&&", a "&" without a reference is accepted.
fn decode_text(raw: &str) -> Option<String> {
    let mut reader = Reader::from_str(raw);
    reader.config_mut().allow_dangling_amp = true;
    let mut text = String::with_capacity(raw.len());
    loop {
        match reader.read_event() {
            Ok(Event::Text(t)) => text.push_str(&t),
            // In well-formed XML other references are illegal. They are not modified, for example
            // "& b;" in the script "a && b;".
            Ok(Event::GeneralRef(r)) => {
                let reference = format!("&{};", &*r);
                text.push_str(&unescape(&reference).unwrap_or(Cow::Borrowed(&reference)));
            }
            Ok(Event::CData(t)) => text.push_str(&t),
            Ok(Event::Comment(_) | Event::PI(_)) => {}
            Ok(Event::Eof) => return Some(text),
            _ => return None,
        }
    }
}

/// Read and parse the FSM from an XML file
pub fn parse_from_xml_file(file: &Path, include_paths: &[PathBuf]) -> Result<Box<Fsm>, String> {
    parse_from_source_file(SourceFile::Local(file.to_path_buf()), include_paths)
}

/// Read and parse the FSM from an XML file, that is possibly part of a package.
pub fn parse_from_source_file(
    file: SourceFile,
    include_paths: &[PathBuf],
) -> Result<Box<Fsm>, String> {
    parse_with_limits(file, include_paths, &AccessLimits::unlimited())
}

/// Read and parse the FSM from an XML file. The file itself is not checked.
pub(crate) fn parse_with_limits(
    file: SourceFile,
    include_paths: &[PathBuf],
    access_limits: &AccessLimits,
) -> Result<Box<Fsm>, String> {
    let mut rs = ReaderState::new();
    rs.include_paths = Vec::from(include_paths);
    rs.access_limits = access_limits.clone();
    rs.fsm.name = name_of_file(&file.to_string()).to_string();
    rs.process_file(file)?;
    Ok(rs.finish())
}

/// Read and parse the FSM from a URL
pub fn parse_from_url(uri: String, include_paths: &[PathBuf]) -> Result<Box<Fsm>, String> {
    parse_from_url_in_file(&uri, None, include_paths, &AccessLimits::unlimited())
}

/// Read and parse the FSM from a URL. Relative paths start at the file that contains the URL.
fn parse_from_url_in_file(
    uri: &str,
    containing_file: Option<&SourceFile>,
    include_paths: &[PathBuf],
    access_limits: &AccessLimits,
) -> Result<Box<Fsm>, String> {
    let start = monotonic_time();
    let mut rs = ReaderState::new();
    rs.include_paths = Vec::from(include_paths);
    rs.access_limits = access_limits.clone();
    rs.file = containing_file.cloned();
    rs.search_working_directory = true;
    let (source, file) = rs.read_from_url(uri)?;
    rs.search_working_directory = false;
    rs.content = source;
    rs.fsm.name = name_of_file(uri).to_string();
    rs.file = file;
    rs.process()?;
    let end = monotonic_time();
    info!(
        "'{}' (XML) loaded in {}ms",
        rs.fsm.name,
        end.as_millis() - start.as_millis()
    );
    Ok(rs.finish())
}

/// Read and parse the FSM of a new session.\
/// containing_file - The file of the FSM that starts the session.
pub(crate) fn parse_for_session(
    uri: &str,
    containing_file: Option<&SourceFile>,
    include_paths: &[PathBuf],
    access_limits: &AccessLimits,
) -> Result<Box<Fsm>, String> {
    if is_direct_path(uri, containing_file, include_paths, access_limits) {
        let file = SourceFile::Local(PathBuf::from(uri));
        parse_with_limits(file, include_paths, access_limits)
    } else {
        parse_from_url_in_file(uri, containing_file, include_paths, access_limits)
    }
}

fn is_direct_path(
    uri: &str,
    containing_file: Option<&SourceFile>,
    include_paths: &[PathBuf],
    access_limits: &AccessLimits,
) -> bool {
    let path = Path::new(uri);
    (containing_file.is_none() || path.has_root()) && access_limits.is_usable(path, include_paths)
}

/// Finds the file of an invoked FSM. Returns None if it has to be loaded from the web.
pub(crate) fn find_file(
    uri: &str,
    containing_file: Option<&SourceFile>,
    include_paths: &[PathBuf],
    access_limits: &AccessLimits,
) -> Result<Option<SourceFile>, String> {
    if is_direct_path(uri, containing_file, include_paths, access_limits) {
        return Ok(Some(SourceFile::Local(PathBuf::from(uri))));
    }
    match ReaderState::get_web_address(uri) {
        Ok(_) => Ok(None),
        Err(path) => access_limits
            .resolve(&path, containing_file, true, include_paths)
            .map(Some),
    }
}

/// Reads the FSM from an XML String
pub fn parse_from_xml(xml: String) -> Result<Box<Fsm>, String> {
    parse_from_xml_with_includes(xml, &[])
}

/// Reads the FSM from an XML String
pub fn parse_from_xml_with_includes(
    xml: String,
    include_paths: &[PathBuf],
) -> Result<Box<Fsm>, String> {
    parse_content(xml, None, include_paths, &AccessLimits::unlimited())
}

/// Reads the FSM from an XML String that is part of some file.
pub(crate) fn parse_content(
    xml: String,
    containing_file: Option<&SourceFile>,
    include_paths: &[PathBuf],
    access_limits: &AccessLimits,
) -> Result<Box<Fsm>, String> {
    let mut rs = ReaderState::new();
    rs.include_paths = Vec::from(include_paths);
    rs.access_limits = access_limits.clone();
    rs.file = containing_file.cloned();
    rs.search_working_directory = true;
    rs.content = xml;
    rs.process()?;
    Ok(rs.finish())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::actions::ActionWrapper;
    use crate::common::debug;
    use crate::fsm::FinishMode;
    use crate::fsm_executor::FsmExecutor;
    use crate::test::run_test_manual;
    #[cfg(feature = "Trace")]
    use crate::tracer::TraceMode;

    /// The document has to reach state "pass".
    fn assert_passes(xml: String) {
        let fsm = crate::scxml_reader::parse_from_xml(xml.clone()).unwrap();
        assert!(
            run_test_manual(
                "scxml_reader",
                &HashMap::new(),
                fsm,
                &Vec::new(),
                #[cfg(feature = "Trace")]
                TraceMode::NONE,
                5000,
                &vec!["pass".to_string()],
            ),
            "{}",
            xml
        );
    }

    /// The root element is no state, so it must never be part of the configuration.
    #[test]
    fn root_is_not_entered() {
        for initial in ["", "initial='s'"] {
            let xml = format!(
                "<scxml datamodel='null' {}><state id='s'><transition target='pass'/></state>\
                 <final id='pass'/></scxml>",
                initial
            );
            let mut session = FsmExecutor::new_without_io_processor()
                .execute_with_data_from_xml(
                    &xml,
                    ActionWrapper::new(),
                    &[],
                    None,
                    &String::new(),
                    FinishMode::KEEP,
                    #[cfg(feature = "Trace")]
                    TraceMode::NONE,
                )
                .unwrap();
            session.thread.take().unwrap().join().unwrap();
            let global = session.global_data.lock().unwrap();
            let configuration = global.final_configuration.clone().unwrap();
            assert_eq!(configuration, ["pass"], "{}", xml);
        }
    }

    /// Runs the content in "onentry" with all available datamodels. After that, "condition" has to
    /// be true for event "e".
    fn assert_text(content: &str, condition: &str) {
        for datamodel in [
            #[cfg(feature = "RfsmExpressionModel")]
            "rfsm-expression",
            #[cfg(feature = "ECMAScriptModel")]
            "ecmascript",
        ] {
            assert_passes(format!(
                r#"<scxml datamodel="{}">
                  <datamodel>
                    <data id="v" expr="1"/><data id="d">'a &lt; b'</data>
                    <data id="c"><![CDATA['a < b &lt;']]></data>
                  </datamodel>
                  <state id="s0"><onentry>{}<raise event="e"/></onentry>
                    <transition event="e" cond="{}" target="pass"/>
                    <transition event="*" target="fail"/>
                  </state>
                  <final id="pass"/><final id="fail"/></scxml>"#,
                datamodel, content, condition
            ));
        }
    }

    #[test]
    fn text_of_elements_is_decoded() {
        assert_text("", "d == 'a &lt; b'");
        assert_text("", "c == 'a &lt; b &amp;lt;'");
        for (text, value) in [
            ("v = 'a &lt; b'", "a &lt; b"),
            ("v = &quot;&#97; &gt; &#x62; &apos;&quot;", "a > b '"),
            ("<![CDATA[v = 'a < b']]>", "a &lt; b"),
            // References inside CDATA are normal text
            ("<![CDATA[v = 'a &lt; b']]>", "a &amp;lt; b"),
            // Decoded only once
            ("v = 'a &amp;lt; b'", "a &amp;lt; b"),
            ("\n v = <![CDATA['<a>']]> <!-- comment --> \n", "&lt;a>"),
        ] {
            assert_text(
                &format!("<script>{}</script>", text),
                &format!("v == &quot;{}&quot;", value),
            );
        }
        assert_text(
            "<assign location='v'>a &lt; &quot;b&quot;</assign>",
            "v == 'a &lt; &quot;b&quot;'",
        );
        for (text, value) in [
            ("a &lt; b &amp; c", "a &lt; b &amp; c"),
            ("<![CDATA[a < b]]>", "a &lt; b"),
            // Content with elements is XML and has to be unchanged.
            ("<a>x &amp; y</a>", "&lt;a>x &amp;amp; y&lt;/a>"),
        ] {
            assert_text(
                &format!(
                    "<send event='e' target='#_internal'><content>{}</content></send>",
                    text
                ),
                &format!("_event.data == '{}'", value),
            );
        }
    }

    /// The names of the elements can have a namespace prefix, also if they contain text.
    #[test]
    fn elements_can_have_a_prefix() {
        let document = "<scxml datamodel='DATAMODEL'>
            <datamodel><data id='v'>'a'</data><data id='w'/><data id='x'/></datamodel>
            <script>w = v + '&lt;'</script>
            <state id='s0'>
              <onentry>
                <assign location='x'>a &lt; b</assign>
                <send event='e'><content>text</content></send>
              </onentry>
              <transition event='e' cond=\"w + x == 'a&lt;a &lt; b' &amp;&amp; _event.data == 'text'\" target='s1'/>
              <transition event='*' target='fail'/>
            </state>
            <state id='s1'>
              <invoke type='scxml'><content>
                <scxml datamodel='DATAMODEL'><script>v = 1</script><final id='f'>
                  <donedata><content>done</content></donedata></final></scxml>
              </content></invoke>
              <transition event='done.invoke' cond=\"_event.data == 'done'\" target='pass'/>
              <transition event='*' target='fail'/>
            </state>
            <final id='pass'/><final id='fail'/></scxml>";
        for datamodel in [
            #[cfg(feature = "RfsmExpressionModel")]
            "rfsm-expression",
            #[cfg(feature = "ECMAScriptModel")]
            "ecmascript",
        ] {
            let document = document.replace("DATAMODEL", datamodel);
            assert_passes(document.clone());
            // All elements
            assert_passes(
                document
                    .replace("</", "\u{0}")
                    .replace('<', "<s:")
                    .replace('\u{0}', "</s:"),
            );
            // Only some of the elements
            assert_passes(document.replace("script>", "s:script>"));
        }
    }

    /// Elements of other namespaces are ignored with their content.
    #[test]
    fn foreign_elements_are_ignored() {
        let document = "<s:scxml datamodel='DATAMODEL'
              xmlns:s='http://www.w3.org/2005/07/scxml' xmlns:x='http://x.org'>
            <x:state id='x0'><s:state id='x1'/><state id='x2'/></x:state>
            <x:state id='x3'/>
            <x:include href='missing.xml'/>
            <x:script>illegal (</x:script>
            <s:state id='s0'>
              <y:final id='s1' xmlns:y='http://y.org'><y:final/><onentry/></y:final>
              <s:onentry>
                <x:raise event='foreign'/>
                <x:if cond='true'><s:raise event='foreign'/></x:if>
                <s:raise event='e'/>
              </s:onentry>
              <x:transition target='fail'/>
              <s:transition event='e' target='s1'><x:raise event='foreign'/></s:transition>
              <s:transition event='*' target='fail'/>
            </s:state>
            <!-- The prefix has another meaning inside this element only -->
            <other xmlns:s='http://x.org'><s:state id='s1'><s:transition target='fail'/></s:state>
            </other>
            <s:state id='s1' xmlns:x='http://www.w3.org/2005/07/scxml'>
              <x:transition target='pass'/>
            </s:state>
            <s:final id='pass'/><s:final id='fail'/></s:scxml>";
        for datamodel in [
            #[cfg(feature = "RfsmExpressionModel")]
            "rfsm-expression",
            #[cfg(feature = "ECMAScriptModel")]
            "ecmascript",
        ] {
            assert_passes(document.replace("DATAMODEL", datamodel));
        }

        // Without a namespace all elements are SCXML.
        assert_passes("<scxml><x:final id='pass'/></scxml>".to_string());

        for document in [
            "<x:scxml xmlns:x='http://x.org'><final id='pass'/></x:scxml>",
            "<scxml xmlns:x='http://x.org'><x:a><x:b></x:a><final id='pass'/></scxml>",
        ] {
            assert!(crate::scxml_reader::parse_from_xml(document.to_string()).is_err());
        }
    }

    /// The include element belongs to the namespace of XInclude.
    #[test]
    fn include_can_have_a_prefix() {
        let dir = std::env::temp_dir().join(format!("rufsm_prefix_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("part.xml"), "<final id='pass'/>").unwrap();
        let result = crate::scxml_reader::parse_from_xml_with_includes(
            "<scxml xmlns:xi='http://www.w3.org/2001/XInclude'>
               <xi:include href='part.xml' parse='text'/></scxml>"
                .to_string(),
            std::slice::from_ref(&dir),
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(result.unwrap().statesNames.contains_key("pass"));
    }

    #[test]
    fn invoked_content_can_be_escaped() {
        for content in [
            "<scxml><final id='f'/></scxml>",
            "<!-- comment --><scxml><final id='f'/></scxml>",
            "<![CDATA[<scxml><final id='f'/></scxml>]]>",
            "&lt;scxml>&lt;final id='f'/>&lt;/scxml>",
        ] {
            assert_passes(format!(
                "<scxml><state id='s0'><invoke type='scxml'><content>{}</content></invoke>
                   <transition event='done.invoke' target='pass'/>
                   <transition event='*' target='fail'/></state>
                 <final id='pass'/><final id='fail'/></scxml>",
                content
            ));
        }
    }

    /// A single "&" is illegal in XML, but was always accepted.
    #[test]
    #[cfg(feature = "ECMAScriptModel")]
    fn unescaped_ampersands_are_accepted() {
        for script in [
            "if (v && 2) v = 5;",
            "if (v && v &lt; 2) v = 5;",
            "if (v & 1) v = 5; var u = '&nope; &;'",
        ] {
            assert_passes(format!(
                "<scxml datamodel='ecmascript'><datamodel><data id='v' expr='1'/></datamodel>
                   <state id='s0'><onentry><script>{}</script></onentry>
                     <transition cond='v === 5' target='pass'/><transition target='fail'/></state>
                 <final id='pass'/><final id='fail'/></scxml>",
                script
            ));
        }
    }

    #[test]
    fn initial_attribute_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml initial='Main'><state id='Main' initial='A'>\
    <initial><transition></transition></initial></state></scxml>"
                .to_string(),
        );
        assert!(r.is_err(), "Shall result in error");
    }

    #[test]
    fn script_with_src_and_content_should_fail() {
        let r = crate::scxml_reader::parse_from_xml("<scxml initial='Main'><state id='Main'>\
    <initial><transition><script src='xml/example/script.js'>println();</script></transition></initial></state></scxml>".to_string());
        assert!(r.is_err(), "Shall result in error");
    }

    #[test]
    fn script_with_src_should_load_file() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml initial='Main'><state id='Main'>\
    <transition><script src='tests/data/script.js'></script></transition></state></scxml>"
                .to_string(),
        );
        assert!(r.is_ok());

        let fsm = r.unwrap();

        let mut b = false;
        for s in &fsm.states {
            debug!("State {}", s.name);
            for tid in s.transitions.iterator() {
                let tr = fsm.transitions.get(tid).unwrap();
                debug!(" Transition #{} content {}", tr.id, tr.content);
                if tr.content != 0 {
                    // Ids start with 1.
                    let content = &fsm.executableContent[(tr.content - 1) as usize];
                    debug!(" -> {:?}", content);
                    b = !content.is_empty();
                }
            }
        }
        assert!(b);
    }

    #[test]
    fn missing_scxml_element_should_fail() {
        for content in ["", "No SCXML", "<!-- comment -->"] {
            let r = crate::scxml_reader::parse_from_xml(content.to_string());
            assert!(r.is_err(), "'{}' was accepted", content);
        }
    }

    #[test]
    fn unknown_states_should_fail() {
        for (content, expected) in [
            (
                "<state id='a'><transition target='nowhere'/></state>",
                "Unknown state 'nowhere', used by state 'a'",
            ),
            (
                "<state id='a'><transition event='x' target='b nowhere'/></state><state id='b'/>",
                "Unknown state 'nowhere', used by state 'a'",
            ),
            (
                "<state id='a' initial='nowhere'><state id='b'/></state>",
                "Unknown state 'nowhere', used by state 'a'",
            ),
            (
                "<state id='a'><initial><transition target='nowhere'/></initial><state id='b'/></state>",
                "Unknown state 'nowhere', used by state 'a'",
            ),
            (
                "<state id='a'><history id='h'><transition target='nowhere'/></history>\
                 <state id='b'/></state>",
                "Unknown state 'nowhere', used by state 'h'",
            ),
            // Names are case-sensitive.
            (
                "<state id='a'><transition target='B'/></state><state id='b'/>",
                "Unknown state 'B', used by state 'a'",
            ),
            // All of them are reported.
            (
                "<state id='a'><transition event='x' target='n1'/><transition target='n2'/></state>\
                 <state id='b'><transition target='n1'/></state>",
                "Unknown state 'n1', used by state 'a', state 'b'. Unknown state 'n2', used by state 'a'",
            ),
        ] {
            let r = crate::scxml_reader::parse_from_xml(format!("<scxml>{}</scxml>", content));
            assert_eq!(r.err().as_deref(), Some(expected), "{}", content);
        }
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml initial='nowhere'><state id='a'/></scxml>".to_string(),
        );
        assert_eq!(
            r.err().as_deref(),
            Some("Unknown state 'nowhere', used by <scxml>")
        );
    }

    /// States can be used before they are declared, also if they are in different files.
    #[test]
    fn states_of_included_files_are_known() {
        let directory = std::env::temp_dir().join(format!("rufsm_include_{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("part.xml"),
            "<state id='b'><transition event='x' target='c'/></state>",
        )
        .unwrap();
        let parse = |last_state: &str| {
            crate::scxml_reader::parse_from_xml_with_includes(
                format!(
                    "<scxml initial='b'><state id='a'><transition event='x' target='b'/></state>\
                     <include href='part.xml' parse='text'/><final id='{}'/></scxml>",
                    last_state
                ),
                std::slice::from_ref(&directory),
            )
        };
        let complete = parse("c");
        let incomplete = parse("d");
        std::fs::remove_dir_all(&directory).unwrap();

        assert_eq!(complete.err(), None);
        assert_eq!(
            incomplete.err().as_deref(),
            Some("Unknown state 'c', used by state 'b'")
        );
    }

    /// Relative paths start at the file that contains them, regardless of files loaded before.
    #[test]
    fn relative_paths_start_at_the_containing_file() {
        let directory = std::env::temp_dir().join(format!("rufsm_relative_{}", std::process::id()));
        std::fs::create_dir_all(directory.join("sub")).unwrap();
        for (name, content) in [
            ("sub/a.txt", "1"),
            ("sub/a.js", "a = 1"),
            ("b.txt", "2"),
            ("b.js", "b = 2"),
            (
                // Included, so the paths start at "sub".
                "sub/part.xml",
                "<state id='part'><datamodel><data id='p1' src='../b.txt'/><data id='p2' src='a.txt'/>\
                 </datamodel><onentry><script src='a.js'/></onentry></state>",
            ),
            (
                "main.scxml",
                "<scxml><datamodel><data id='d1' src='sub/a.txt'/><data id='d2' src='b.txt'/></datamodel>\
                 <state id='s'><onentry><script src='sub/a.js'/><script src='b.js'/></onentry></state>\
                 <include href='sub/part.xml' parse='text'/>\
                 <state id='t'><onentry><script src='b.js'/></onentry></state></scxml>",
            ),
        ] {
            std::fs::write(directory.join(name), content).unwrap();
        }
        let file = directory.join("main.scxml");
        let from_file = crate::scxml_reader::parse_from_xml_file(&file, &[]);
        let from_url = crate::scxml_reader::parse_from_url(file.display().to_string(), &[]);
        std::fs::remove_dir_all(&directory).unwrap();

        assert_eq!(from_file.err(), None);
        assert_eq!(from_url.err(), None);
    }

    /// Absolute paths without drive letter.
    #[test]
    fn paths_with_root_are_absolute() {
        let file = std::env::current_dir()
            .unwrap()
            .join("tests/data/simple.scxml");
        // Without the drive on Windows.
        let path: std::path::PathBuf = file
            .components()
            .filter(|component| !matches!(component, std::path::Component::Prefix(_)))
            .collect();
        let path = path.display().to_string();
        for path in [path.clone(), format!("file://{}", path.replace('\\', "/"))] {
            let r = crate::scxml_reader::parse_from_url(path.clone(), &[]);
            assert_eq!(r.err(), None, "{}", path);
        }
        // Older lookups are still possible: relative to the current file or the include paths.
        for path in ["/tests/data/simple.scxml", "file:/tests/data/simple.scxml"] {
            let r = crate::scxml_reader::parse_from_url(path.to_string(), &[]);
            assert_eq!(r.err(), None, "{}", path);
        }
        let r = crate::scxml_reader::parse_from_url(
            "file:///simple.scxml".to_string(),
            &[std::path::PathBuf::from("tests/data")],
        );
        assert_eq!(r.err(), None);

        let r = crate::scxml_reader::parse_from_url(format!("{}.missing", path), &[]);
        let message = r.err().unwrap();
        assert!(message.starts_with("Can not resolve"), "{}", message);
        assert!(message.contains("simple.scxml.missing"), "{}", message);
    }

    #[test]
    fn drive_letters_are_detected() {
        for path in ["C:/a.scxml", "c:\\a.scxml", "D:a.scxml"] {
            assert!(super::ReaderState::has_drive_letter(path), "{}", path);
        }
        for path in [
            "http://localhost/a.scxml",
            "file:a.scxml",
            "file:///C:/a.scxml",
            "a.scxml",
            "a/b:c.scxml",
            "/a.scxml",
            "1:a.scxml",
            "C",
            "",
        ] {
            assert!(!super::ReaderState::has_drive_letter(path), "{}", path);
        }
    }

    /// Files can be loaded by absolute Windows paths.
    #[cfg(windows)]
    #[test]
    fn paths_with_drive_letter_are_no_urls() {
        let directory = std::env::temp_dir().join(format!("rufsm drive {}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let script = directory.join("script.js").display().to_string();
        std::fs::write(&script, "a = 1").unwrap();
        let document = directory.join("main.scxml").display().to_string();
        std::fs::write(
            &document,
            format!(
                "<scxml><script src='{}'/><datamodel><data id='d' src='{}'/></datamodel>\
                 <final id='f'/></scxml>",
                script,
                script.replace('\\', "/")
            ),
        )
        .unwrap();

        let results = [
            document.clone(),
            document.replace('\\', "/"),
            document.to_lowercase(),
        ]
        .map(|path| (crate::scxml_reader::parse_from_url(path.clone(), &[]), path));
        let missing = crate::scxml_reader::parse_from_url(document.replace("main", "other"), &[]);
        std::fs::remove_dir_all(&directory).unwrap();

        for (result, path) in results {
            let fsm = result.unwrap_or_else(|message| panic!("{}: {}", path, message));
            assert_ne!(fsm.script, 0);
        }
        let message = missing.err().unwrap();
        assert!(message.starts_with("Can not resolve"), "{}", message);
    }

    #[test]
    fn content_of_last_block_is_not_lost() {
        let fsm = crate::scxml_reader::parse_from_xml(
            "<scxml initial='A'><state id='A'>\
    <onentry><raise event='x'/></onentry>\
    <onexit><raise event='y'/></onexit>\
    <transition event='x' target='A'><raise event='z'/></transition></state></scxml>"
                .to_string(),
        )
        .unwrap();

        let content_len = |id: u32| {
            assert_ne!(id, 0, "Content was dropped");
            fsm.executableContent[(id - 1) as usize].len()
        };

        let state = fsm.states.iter().find(|s| s.name == "A").unwrap();
        assert_eq!(state.onentry.len(), 1);
        assert_eq!(content_len(state.onentry[0]), 1);
        assert_eq!(state.onexit.len(), 1);
        assert_eq!(content_len(state.onexit[0]), 1);

        let transition_id = state.transitions.iterator().next().unwrap();
        assert_eq!(content_len(fsm.transitions[transition_id].content), 1);
    }

    #[test]
    fn attributes_of_log_are_optional() {
        for (attributes, expected) in [
            ("", 0),
            ("label='l'", 1),
            ("expr='1'", 1),
            ("label='l' expr='1'", 1),
        ] {
            // The second element ensures that there is always some content.
            let fsm = crate::scxml_reader::parse_from_xml(format!(
                "<scxml><state id='A'><onentry><log {}/><raise event='x'/></onentry></state></scxml>",
                attributes
            ))
            .unwrap();
            let state = fsm.states.iter().find(|s| s.name == "A").unwrap();
            let content = &fsm.executableContent[(state.onentry[0] - 1) as usize];
            assert_eq!(content.len(), expected + 1, "{}", attributes);
        }
    }

    #[test]
    fn initial_attribute() {
        let _r = crate::scxml_reader::parse_from_xml(
            "<scxml initial='Main'><state id='Main' initial='A'></state></scxml>".to_string(),
        );
    }

    #[test]
    fn wrong_end_tag_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml initial='Main'><state id='Main' initial='A'></parallel></scxml>".to_string(),
        );
        assert!(r.is_err(), "Shall result in error");
    }

    #[test]
    fn wrong_parse_in_xinclude_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml><state><include href='xml/example/Test2Sub1.xml' parse='xml'/></state></scxml>"
                .to_string(),
        );
        assert!(r.is_err(), "Shall result in error");
    }

    #[test]
    fn none_parse_in_xinclude_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml><state><include href='xml/example/Test2Sub1.xml'/></state></scxml>".to_string(),
        );
        assert!(r.is_err(), "Shall result in error");
    }

    #[test]
    fn xpointer_in_xinclude_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml><state><include href='xml/example/Test2Sub1.xml' parse='text' xpointer='#123'/></state></scxml>"
                .to_string(),
        );
        assert!(r.is_err(), "Shall result in error");
    }

    #[test]
    fn xinclude_should_read() {
        let _r = crate::scxml_reader::parse_from_xml(
            "<scxml><state><include href='tests/data/include.scxml' parse='text'/></state></scxml>"
                .to_string(),
        );
    }

    #[test]
    fn wrong_transition_type_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml><state><transition type='bla'></transition></state></scxml>".to_string(),
        );
        assert!(r.is_err(), "Shall result in error");
    }

    #[test]
    fn transition_type_internal() {
        let _r = crate::scxml_reader::parse_from_xml(
            "<scxml><state><transition type='internal'></transition></state></scxml>".to_string(),
        );
    }

    #[test]
    fn transition_type_external() {
        let _r = crate::scxml_reader::parse_from_xml(
            "<scxml><state><transition type='external'></transition></state></scxml>".to_string(),
        );
    }

    #[test]
    fn assign_with_expr_and_content_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml><state><transition><assign location='x' expr='123'>123</assign></transition></state></scxml>"
                .to_string(),
        );
        assert!(r.is_err(), "Shall result in error");
    }

    #[test]
    fn assign_without_expr_and_content() {
        let _r = crate::scxml_reader::parse_from_xml(
            "<scxml><state><transition><assign location='x'>123</assign></transition></state></scxml>".to_string(),
        );
    }

    #[test]
    fn unsupported_binding_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml binding='bogus'><state id='a'/></scxml>".to_string(),
        );
        assert!(r.is_err(), "Shall result in error");
    }

    #[test]
    fn missing_required_attribute_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml><state id='a'><transition><raise/></transition></state></scxml>".to_string(),
        );
        let Err(e) = r else {
            panic!("Shall result in error");
        };
        assert!(e.contains("requires attribute"), "{}", e);
    }

    #[test]
    fn illegal_parent_tag_should_fail() {
        let r = crate::scxml_reader::parse_from_xml(
            "<scxml><state id='a'><datamodel><state id='b'/></datamodel></state></scxml>"
                .to_string(),
        );
        assert!(r.is_err(), "Shall result in error");
    }
}
