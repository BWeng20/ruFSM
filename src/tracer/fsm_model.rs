//! Serializable description of an FSM, to be used by programs to show it.

use serde::{Deserialize, Serialize};

use crate::datamodel::Data;
use crate::fsm::{Fsm, HistoryType, Invoke, State, StateId, Transition, TransitionType};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsmModel {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub datamodel: String,
    /// Names of the initial states.
    pub initial: Vec<String>,
    /// The top-level states in document order.
    pub states: Vec<StateModel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StateKind {
    State,
    Parallel,
    Final,
    ShallowHistory,
    DeepHistory,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateModel {
    /// The id in the SCXML document. Generated if there is none.
    pub name: String,
    pub kind: StateKind,
    /// Names of the initial states. Empty if there are no child states or if all are entered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial: Vec<String>,
    /// The child states in document order, followed by the history states.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<StateModel>,
    /// In document order. The position is the "index" in the traces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<TransitionModel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invokes: Vec<InvokeModel>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionModel {
    /// The event descriptors, empty for eventless transitions.
    pub events: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    /// Names of the target states, empty if no state is left.
    pub targets: Vec<String>,
    pub internal: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvokeModel {
    /// Not set if the id is generated for each invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The file or the expression to get it. Not set if the FSM is part of the document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

fn to_text(data: &Data) -> Option<String> {
    Some(data).filter(|d| !d.is_empty()).map(Data::to_string)
}

impl FsmModel {
    pub fn new(fsm: &Fsm) -> FsmModel {
        let root = fsm.get_state_by_id(fsm.pseudo_root);
        FsmModel {
            name: fsm.name.clone(),
            file: fsm.file.clone(),
            datamodel: fsm.datamodel.clone(),
            initial: Self::initial_names(fsm, root),
            states: Self::child_models(fsm, root),
        }
    }

    fn names(fsm: &Fsm, ids: &[StateId]) -> Vec<String> {
        ids.iter()
            .map(|id| fsm.get_state_by_id(*id).name.clone())
            .collect()
    }

    fn initial_names(fsm: &Fsm, state: &State) -> Vec<String> {
        if state.initial == 0 || state.is_parallel {
            Vec::new()
        } else {
            Self::names(fsm, &fsm.get_transition_by_id(state.initial).target)
        }
    }

    fn child_models(fsm: &Fsm, state: &State) -> Vec<StateModel> {
        state
            .states
            .iter()
            .chain(state.history.iterator())
            .map(|id| Self::state_model(fsm, fsm.get_state_by_id(*id)))
            .collect()
    }

    fn state_model(fsm: &Fsm, state: &State) -> StateModel {
        let kind = match state.history_type {
            HistoryType::Shallow => StateKind::ShallowHistory,
            HistoryType::Deep => StateKind::DeepHistory,
            HistoryType::None if state.is_parallel => StateKind::Parallel,
            HistoryType::None if state.is_final => StateKind::Final,
            HistoryType::None => StateKind::State,
        };
        StateModel {
            name: state.name.clone(),
            kind,
            initial: Self::initial_names(fsm, state),
            states: Self::child_models(fsm, state),
            transitions: state
                .transitions
                .iterator()
                .map(|id| Self::transition_model(fsm, fsm.get_transition_by_id(*id)))
                .collect(),
            invokes: state.invoke.iterator().map(Self::invoke_model).collect(),
        }
    }

    fn transition_model(fsm: &Fsm, transition: &Transition) -> TransitionModel {
        TransitionModel {
            events: transition.events.clone(),
            condition: to_text(&transition.cond),
            targets: Self::names(fsm, &transition.target),
            internal: transition.transition_type == TransitionType::Internal,
        }
    }

    fn invoke_model(invoke: &Invoke) -> InvokeModel {
        InvokeModel {
            id: Some(invoke.invoke_id.clone()).filter(|id| !id.is_empty()),
            source: to_text(&invoke.src).or_else(|| to_text(&invoke.src_expr)),
        }
    }
}
