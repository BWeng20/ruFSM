//! Module to read the binary ruFsm format.

use std::collections::HashMap;
use std::io::Read;

#[cfg(feature = "Debug_Serializer")]
use crate::common::debug;
use crate::common::{info, monotonic_time};
use crate::datamodel::{Data, DataArc};
use crate::executable_content;
use crate::executable_content::{
    Assign, Cancel, ExecutableContent, Expression, ForEach, If, Log, Raise, SendParameters,
};
use crate::fsm::{
    BindingType, CommonContent, DocumentId, DoneData, ExecutableContentId, Fsm, HistoryType,
    Invoke, Parameter, State, StateId, Transition, TransitionId, TransitionType,
};
use crate::serializer::default_protocol_definitions::{
    FSM_PROTOCOL_FLAG_DATA, FSM_PROTOCOL_FLAG_DONE_DATA, FSM_PROTOCOL_FLAG_HISTORY,
    FSM_PROTOCOL_FLAG_HISTORY_TYPE_MASK, FSM_PROTOCOL_FLAG_INVOKE, FSM_PROTOCOL_FLAG_IS_FINAL,
    FSM_PROTOCOL_FLAG_IS_PARALLEL, FSM_PROTOCOL_FLAG_ON_ENTRY, FSM_PROTOCOL_FLAG_ON_EXIT,
    FSM_PROTOCOL_FLAG_STATES, FSM_SERIALIZER_VERSION,
};
use crate::serializer::protocol_reader::ProtocolReader;

pub struct FsmReader<'a, R>
where
    R: Read + 'a,
{
    reader: Box<dyn ProtocolReader<R> + 'a>,
    pub doc_id_2_id: HashMap<DocumentId, StateId>,
}

impl<'a, R> FsmReader<'a, R>
where
    R: Read + 'a,
{
    pub fn new(reader: Box<dyn ProtocolReader<R> + 'a>) -> FsmReader<'a, R> {
        FsmReader {
            reader,
            doc_id_2_id: HashMap::new(),
        }
    }

    pub fn read(&mut self) -> Result<Box<Fsm>, String> {
        let start = monotonic_time();
        let mut fsm = Fsm::new();
        let version = self.reader.read_string();
        if version.as_str() == FSM_SERIALIZER_VERSION {
            fsm.name = self.reader.read_string();
            fsm.datamodel = self.reader.read_string();
            let binding = self.reader.read_u8();
            self.verify_no_error()?;
            fsm.binding = match binding {
                1 | 2 => BindingType::from_ordinal(binding),
                _ => return Err(format!("Unknown binding {}", binding)),
            };

            let states_len = self.reader.read_usize();
            info!("states: {}", states_len);
            for _idx in 0..states_len {
                let mut state = State::new("");
                self.read_state(&mut state);
                self.verify_no_error()?;
                fsm.states.push(state);
            }

            let transitions_len = self.reader.read_usize();
            for _idx in 0..transitions_len {
                let transition = self.read_transition();
                self.verify_no_error()?;
                fsm.transitions.insert(transition.id, transition);
            }

            let executable_content_len = self.reader.read_usize();
            for _idx in 0..executable_content_len {
                let content_len = self.reader.read_usize();
                let mut content = Vec::new();
                for _idx2 in 0..content_len {
                    content.push(self.read_executable_content()?);
                }
                fsm.executableContent.push(content);
            }

            fsm.pseudo_root = self.read_state_id_by_doc_id();
            fsm.script = self.read_executable_content_id();
            self.verify_no_error()?;

            // The ids are given in the order of the references, but are used as index.
            fsm.states.sort_by_key(|state| (state.id == 0, state.id));
            fsm.check_state_references()?;
            for (idx, state) in fsm.states.iter().enumerate() {
                if state.id as usize != idx + 1 {
                    return Err(format!("State '{}' has an illegal id", state.name));
                }
            }
            if self.doc_id_2_id.len() != fsm.states.len() {
                return Err("Unknown states are used".to_string());
            }

            let end = monotonic_time();
            info!(
                "'{}' (RFSM) loaded in {}ms",
                fsm.name,
                end.as_millis() - start.as_millis()
            );

            Ok(Box::new(fsm))
        } else if self.reader.has_error() {
            Err("Can't read".to_string())
        } else {
            Err(format!(
                "Version mismatch: '{}' is not '{}' as expected",
                version, FSM_SERIALIZER_VERSION
            ))
        }
    }

    fn verify_no_error(&self) -> Result<(), String> {
        if self.reader.has_error() {
            Err("The content is illegal or incomplete".to_string())
        } else {
            Ok(())
        }
    }

    pub fn close(&mut self) {
        self.reader.close();
    }

    pub fn read_state_id_by_doc_id(&mut self) -> StateId {
        let doc_id = self.read_doc_id();
        self.get_id_for_doc_id(doc_id)
    }

    pub fn read_doc_id(&mut self) -> DocumentId {
        self.reader.read_uint() as DocumentId
    }

    pub fn read_transition_id(&mut self) -> TransitionId {
        self.reader.read_uint() as TransitionId
    }

    pub fn read_executable_content_id(&mut self) -> ExecutableContentId {
        self.reader.read_uint() as ExecutableContentId
    }

    pub fn read_data_map(&mut self, value: &mut HashMap<String, DataArc>) {
        value.clear();
        let len = self.reader.read_usize();
        for _i in 0..len {
            let key = self.reader.read_string();
            value.insert(key, self.reader.read_data_arc());
        }
    }

    pub fn read_common_content(&mut self, value: &mut CommonContent) {
        value.content = self.reader.read_data();
        value.content_expr = self.reader.read_option_string();
    }

    pub fn read_parameter(&mut self, value: &mut Parameter) {
        value.name = self.reader.read_string();
        value.expr = self.reader.read_string();
        value.location = self.reader.read_string();
    }

    pub fn read_done_data(&mut self, value: &mut DoneData) {
        if self.reader.read_boolean() {
            let mut c = CommonContent::new();
            self.read_common_content(&mut c);
            let _ = value.content.insert(c);
        } else {
            value.content = None;
        }
        self.read_parameters(&mut value.params);
    }

    pub fn read_parameters(&mut self, parameters: &mut Option<Vec<Parameter>>) {
        let param_len = self.reader.read_usize();
        if param_len == 0 {
            parameters.take();
        } else {
            let mut pvec = Vec::new();
            for _pi in 0..param_len {
                let mut param = Parameter::new();
                self.read_parameter(&mut param);
                pvec.push(param);
            }
            let _ = parameters.insert(pvec);
        }
    }

    pub fn read_string_list(&mut self) -> Vec<String> {
        let len = self.reader.read_usize();
        let mut pv = Vec::new();
        for _idx in 0..len {
            pv.push(self.reader.read_string());
        }
        pv
    }

    pub fn read_invoke(&mut self, invoke: &mut Invoke) {
        invoke.invoke_id = self.reader.read_string();
        if invoke.invoke_id.is_empty() {
            invoke.parent_state_name = self.reader.read_string();
        }
        invoke.doc_id = self.read_doc_id();
        invoke.src_expr = self.reader.read_data();
        invoke.src = self.reader.read_data();
        invoke.type_expr = self.reader.read_data();
        invoke.type_name = self.reader.read_data();
        invoke.external_id_location = self.reader.read_string();
        invoke.autoforward = self.reader.read_boolean();
        invoke.finalize = self.read_executable_content_id();

        if self.reader.read_boolean() {
            let mut cc = CommonContent::new();
            self.read_common_content(&mut cc);
            invoke.content = Some(cc);
        } else {
            invoke.content = None;
        }
        self.read_parameters(&mut invoke.params);
        invoke.name_list = self.read_string_list();
    }

    pub fn read_transition(&mut self) -> Transition {
        #[cfg(feature = "Debug_Serializer")]
        debug!(">>Transition");

        let mut transition = Transition::new();

        transition.id = self.read_transition_id();
        transition.doc_id = self.read_doc_id();
        transition.source = self.read_state_id_by_doc_id();

        let target_len = self.reader.read_usize();
        for _idx in 0..target_len {
            transition.target.push(self.read_state_id_by_doc_id())
        }

        let events_len = self.reader.read_usize();
        for _idx in 0..events_len {
            transition.events.push(self.reader.read_string())
        }

        let flags = self.reader.read_u8();

        transition.transition_type = TransitionType::from_ordinal(flags & 1);
        transition.wildcard = (flags & 2) != 0;

        transition.cond = if (flags & 4) != 0 {
            self.reader.read_data()
        } else {
            Data::Null()
        };
        transition.content = if (flags & 8) != 0 {
            self.read_executable_content_id()
        } else {
            0
        };

        #[cfg(feature = "Debug_Serializer")]
        debug!("<<Transition");

        transition
    }

    pub fn get_id_for_doc_id(&mut self, doc_id: DocumentId) -> StateId {
        if doc_id == 0 {
            return 0;
        }
        match self.doc_id_2_id.get(&doc_id) {
            None => {
                let id = (self.doc_id_2_id.len() + 1) as StateId;
                self.doc_id_2_id.insert(doc_id, id);
                id
            }
            Some(id) => *id,
        }
    }

    pub fn read_state(&mut self, state: &mut State) {
        #[cfg(feature = "Debug_Serializer")]
        debug!(">>State");

        state.doc_id = self.read_doc_id();
        state.id = self.get_id_for_doc_id(state.doc_id);
        state.name = self.reader.read_string();

        info!("State {} {}", state.id, state.name);

        let flags = self.reader.read_u16();

        state.history_type =
            HistoryType::from_ordinal((flags & FSM_PROTOCOL_FLAG_HISTORY_TYPE_MASK) as u8);
        state.is_parallel = (flags & FSM_PROTOCOL_FLAG_IS_PARALLEL) != 0;
        state.is_final = (flags & FSM_PROTOCOL_FLAG_IS_FINAL) != 0;

        if (flags & FSM_PROTOCOL_FLAG_STATES) != 0 {
            state.initial = self.read_transition_id();
            let states_len = self.reader.read_usize();
            for _si in 0..states_len {
                state.states.push(self.read_state_id_by_doc_id());
            }
        }

        if (flags & FSM_PROTOCOL_FLAG_ON_ENTRY) != 0 {
            let onentry_len = self.reader.read_usize();
            for _si in 0..onentry_len {
                state.onentry.push(self.read_executable_content_id());
            }
        }
        if (flags & FSM_PROTOCOL_FLAG_ON_EXIT) != 0 {
            let onexit_len = self.reader.read_usize();
            for _si in 0..onexit_len {
                state.onexit.push(self.read_executable_content_id());
            }
        }

        let transition_len = self.reader.read_usize();
        for _ti in 0..transition_len {
            state.transitions.push(self.read_transition_id());
        }

        if (flags & FSM_PROTOCOL_FLAG_INVOKE) != 0 {
            let invoke_len = self.reader.read_usize();
            for _ii in 0..invoke_len {
                let mut invoke = Invoke::new();
                self.read_invoke(&mut invoke);
                state.invoke.push(invoke);
            }
        }

        if (flags & FSM_PROTOCOL_FLAG_HISTORY) != 0 {
            let history_len = self.reader.read_usize();
            for _hi in 0..history_len {
                state.history.push(self.read_state_id_by_doc_id());
            }
        }

        if (flags & FSM_PROTOCOL_FLAG_DATA) != 0 {
            self.read_data_map(&mut state.data);
        }

        state.parent = self.read_state_id_by_doc_id();

        if (flags & FSM_PROTOCOL_FLAG_DONE_DATA) != 0 {
            let mut donedata = DoneData::new();
            self.read_done_data(&mut donedata);
            let _ = state.donedata.insert(donedata);
        } else {
            state.donedata = None;
        }

        #[cfg(feature = "Debug_Serializer")]
        debug!("<<State");
    }

    pub fn read_executable_content(&mut self) -> Result<Box<dyn ExecutableContent>, String> {
        let ec_type = self.reader.read_u8();
        self.verify_no_error()?;

        let content = match ec_type {
            executable_content::TYPE_IF => self.read_executable_content_if(),
            executable_content::TYPE_EXPRESSION => self.read_executable_content_expression(),
            executable_content::TYPE_LOG => self.read_executable_content_log(),
            executable_content::TYPE_FOREACH => self.read_executable_content_for_each(),
            executable_content::TYPE_SEND => self.read_executable_content_send(),
            executable_content::TYPE_RAISE => self.read_executable_content_raise(),
            executable_content::TYPE_CANCEL => self.read_executable_content_cancel(),
            executable_content::TYPE_ASSIGN => self.read_executable_content_assign(),
            _ => return Err(format!("Unknown executable content {}", ec_type)),
        };
        self.verify_no_error()?;
        Ok(content)
    }

    pub fn read_executable_content_if(&mut self) -> Box<dyn ExecutableContent> {
        let condition = self.reader.read_data();
        let mut ec = If::new(condition);

        ec.content = self.read_executable_content_id();
        ec.else_content = self.read_executable_content_id();
        Box::new(ec)
    }

    pub fn read_executable_content_expression(&mut self) -> Box<dyn ExecutableContent> {
        let mut ec = Expression::new();
        ec.content = self.reader.read_data();
        Box::new(ec)
    }

    pub fn read_executable_content_log(&mut self) -> Box<dyn ExecutableContent> {
        let label = self.reader.read_string();
        let expression = self.reader.read_data();
        Box::new(Log::new(&Some(&label), expression))
    }

    pub fn read_executable_content_for_each(&mut self) -> Box<dyn ExecutableContent> {
        let mut ec = ForEach::new();

        ec.content = self.read_executable_content_id();
        ec.index = self.reader.read_string();
        ec.array = self.reader.read_data();
        ec.item = self.reader.read_string();

        Box::new(ec)
    }

    pub fn read_executable_content_send(&mut self) -> Box<dyn ExecutableContent> {
        let mut ec = SendParameters::new();

        ec.name = self.reader.read_string();
        ec.target = self.reader.read_data();
        ec.target_expr = self.reader.read_data();

        let content_flag = self.reader.read_boolean();
        if content_flag {
            let mut c = CommonContent::new();
            self.read_common_content(&mut c);
            let _ = ec.content.insert(c);
        }
        ec.name_list = self.read_string_list();
        ec.name_location = self.reader.read_string();
        self.read_parameters(&mut ec.params);

        ec.event = self.reader.read_data();
        ec.event_expr = self.reader.read_data();

        ec.type_value = self.reader.read_data();
        ec.type_expr = self.reader.read_data();

        ec.delay_ms = self.reader.read_uint();
        ec.delay_expr = self.reader.read_data();

        Box::new(ec)
    }

    pub fn read_executable_content_raise(&mut self) -> Box<dyn ExecutableContent> {
        let mut ec = Raise::new();
        ec.event = self.reader.read_string();
        Box::new(ec)
    }

    pub fn read_executable_content_cancel(&mut self) -> Box<dyn ExecutableContent> {
        let mut ec = Cancel::new();
        ec.send_id = self.reader.read_string();
        ec.send_id_expr = self.reader.read_data();
        Box::new(ec)
    }

    pub fn read_executable_content_assign(&mut self) -> Box<dyn ExecutableContent> {
        let mut ec = Assign::new();
        ec.expr = self.reader.read_data();
        ec.location = self.reader.read_data();
        Box::new(ec)
    }
}

#[cfg(test)]
mod tests {
    use crate::scxml_reader;
    use crate::serializer::default_protocol_reader::DefaultProtocolReader;
    use crate::serializer::default_protocol_writer::DefaultProtocolWriter;
    use crate::serializer::fsm_writer::FsmWriter;

    use super::*;

    pub const FSM_SRC: &str = r###"
<?xml version="1.0" encoding="UTF-8"?>
<!-- A Simple FSM that wait for some event -->
<scxml xmlns="http://www.w3.org/2005/07/scxml" initial="s0" version="1.0" datamodel="ecmascript">
 <state id="s0">
  <transition event="go" target="s1"/>
 </state>
 <state id="s1">
  <transition event="go" target="s2"/>
 </state>
 <state id="s2">
  <transition event="go" target="end"/>
 </state>
 <final id="end">
  <onentry>
    <log expr="'Finished!!!'"/>
  </onentry>
 </final>
</scxml>"###;

    struct TestEnvironment {
        fsm: Box<Fsm>,
        buffer: Vec<u8>,
    }

    fn setup_from(xml: &str) -> TestEnvironment {
        let fsm = scxml_reader::parse_from_xml(xml.to_string()).unwrap();
        let mut writer: FsmWriter<Vec<u8>> =
            FsmWriter::new(Box::new(DefaultProtocolWriter::new(Vec::new())));
        writer.write(&fsm);
        writer.close();

        let buffer = writer.get_writer();

        TestEnvironment {
            fsm,
            buffer: buffer.clone(),
        }
    }

    fn setup() -> TestEnvironment {
        setup_from(FSM_SRC)
    }

    /// States are referenced before they are read.
    #[test]
    fn nested_states_keep_their_ids() {
        let environment = setup_from(
            r###"<scxml initial="b2" datamodel="ecmascript">
              <state id="a"><transition event="go" target="c"/></state>
              <state id="b" initial="b2">
                <state id="b1"/>
                <state id="b2"><transition event="go" target="a"/></state>
              </state>
              <final id="c"/>
            </scxml>"###,
        );
        let r = Box::new(DefaultProtocolReader::new(&environment.buffer[..]));
        let fsm = FsmReader::new(r).read().unwrap();

        let describe = |fsm: &Fsm| {
            let name = |id: &StateId| match id {
                0 => "".to_string(),
                _ => fsm.get_state_by_id(*id).name.clone(),
            };
            let mut states: Vec<String> = fsm
                .states
                .iter()
                .map(|state| {
                    assert_eq!(fsm.get_state_by_id(state.id).name, state.name);
                    let targets: Vec<String> = state
                        .transitions
                        .iterator()
                        .chain([state.initial].iter().filter(|id| **id != 0))
                        .flat_map(|id| fsm.transitions.get(id).unwrap().target.iter().map(name))
                        .collect();
                    let children: Vec<String> = state.states.iter().map(name).collect();
                    format!(
                        "{} in {}: {:?} {:?}",
                        state.name,
                        name(&state.parent),
                        children,
                        targets
                    )
                })
                .collect();
            states.sort();
            states
        };
        assert_eq!(describe(&fsm), describe(&environment.fsm));
    }

    #[test]
    fn incomplete_files_should_fail() {
        let environment = setup();
        for len in 0..environment.buffer.len() {
            let r = Box::new(DefaultProtocolReader::new(&environment.buffer[..len]));
            assert!(FsmReader::new(r).read().is_err(), "{} bytes", len);
        }
    }

    /// Older versions of the SCXML reader accepted unknown states.
    #[test]
    fn unknown_states_should_fail() {
        let mut fsm = scxml_reader::parse_from_xml(FSM_SRC.to_string()).unwrap();
        fsm.states.last_mut().unwrap().doc_id = 0;
        let name = fsm.states.last().unwrap().name.clone();
        let mut writer: FsmWriter<Vec<u8>> =
            FsmWriter::new(Box::new(DefaultProtocolWriter::new(Vec::new())));
        writer.write(&fsm);
        writer.close();

        let r = Box::new(DefaultProtocolReader::new(&writer.get_writer()[..]));
        let message = FsmReader::new(r).read().err().unwrap();
        assert!(
            message.contains(&format!("Unknown state '{}'", name)),
            "{}",
            message
        );
    }

    /// The datamodel needs to distinguish text and expressions.
    #[test]
    fn shall_keep_type_of_data() {
        let env = setup_from(
            "<scxml><datamodel><data id='t'>a text</data><data id='e' expr='1'/></datamodel>
               <final id='f'/></scxml>",
        );
        let r = Box::new(DefaultProtocolReader::new(&env.buffer[..]));
        let fsm = FsmReader::new(r).read().unwrap();
        for fsm in [&env.fsm, &fsm] {
            let data = &fsm.get_state_by_id(fsm.pseudo_root).data;
            for (id, text, is_text) in [("t", "a text", true), ("e", "1", false)] {
                match &*data[id].lock().unwrap() {
                    Data::Source(source) => {
                        assert_eq!(source.as_str(), text);
                        assert_eq!(source.is_text, is_text);
                    }
                    other => panic!("Unexpected data {:?}", other),
                }
            }
        }
    }

    #[test]
    fn shall_read_fsm<'a>() {
        let env = setup();
        let r = Box::new(DefaultProtocolReader::new(&env.buffer[..]));
        let mut fsm_reader = FsmReader::new(r);
        let result = fsm_reader.read();

        assert!(result.is_ok());

        assert!(env.fsm.compare_to(result.unwrap().as_ref()))
    }
}
