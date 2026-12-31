//! Per-agent tabs of the agent output frame (SPEC section 7): with two or more
//! agents running a role, each has its own tab plus one for the orchestrator.
//! The engine tags only such runs' events with an [`AgentSlot`], so a single
//! agent never gets tabs.

use std::sync::atomic::{AtomicU64, Ordering};

use patok_core::event::{AgentSlot, EngineEvent};
use patok_core::output::{Pane, event_lines};

/// The next tab group's id. A replaced group restarts line numbers, so the
/// mouse selection (T23.1) tells groups apart by this id rather than by
/// their slots.
static NEXT_GROUP_ID: AtomicU64 = AtomicU64::new(1);

/// A single tab holding one agent's output.
pub struct Tab {
    pub slot: AgentSlot,
    /// The provider slug; empty until the agent has started.
    pub provider: String,
    /// The configured model, if one exists.
    pub model: Option<String>,
    pub pane: Pane,
}

impl Tab {
    fn new(slot: AgentSlot) -> Self {
        Self {
            slot,
            provider: String::new(),
            model: None,
            pane: Pane::default(),
        }
    }

    /// `"{n} {name}"` or `"orchestrator"`. The name is the model's text after
    /// the last `/`, cut before its first `-` token starting with a digit and
    /// prefixed with the provider: `claude` + `sonnet` and `claude` +
    /// `claude-sonnet-5-5` both give `claude-sonnet`. Without a usable model
    /// it is the provider.
    pub fn label(&self) -> String {
        let AgentSlot::Agent(n) = self.slot else {
            return "orchestrator".to_string();
        };
        let short = self
            .model
            .as_deref()
            .and_then(|model| model.rsplit('/').next())
            .map(|model| {
                model
                    .split('-')
                    .take_while(|part| !part.starts_with(|c: char| c.is_ascii_digit()))
                    .collect::<Vec<_>>()
                    .join("-")
            })
            .unwrap_or_default();
        let name = if short.is_empty() {
            self.provider.clone()
        } else if short.starts_with(&self.provider) {
            short
        } else {
            format!("{}-{short}", self.provider)
        };
        format!("{n} {name}")
    }
}

/// The tabs of one multi-agent run. They stay on screen after the run ends,
/// until the next task or single-agent session replaces them.
pub struct AgentTabs {
    /// The group's unique id (T23.1): a new group is a different pane for
    /// the mouse selection, even with the same role and slots.
    pub(crate) id: u64,
    /// The agent type the group runs ("research", "reviewer", ...).
    role: String,
    /// Ordered by slot: the agents, then the orchestrator.
    pub tabs: Vec<Tab>,
    pub selected: AgentSlot,
    /// The user picked a tab, so the view no longer moves by itself.
    picked: bool,
    /// The run is over: the next agent start opens a new group.
    closed: bool,
}

impl AgentTabs {
    fn new(role: String) -> Self {
        Self {
            id: NEXT_GROUP_ID.fetch_add(1, Ordering::Relaxed),
            role,
            tabs: vec![Tab::new(AgentSlot::Orchestrator)],
            selected: AgentSlot::Agent(1),
            picked: false,
            closed: false,
        }
    }

    pub fn selected_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.slot == self.selected)
    }

    /// Selects a tab on the user's behalf.
    pub(crate) fn select(&mut self, slot: AgentSlot) {
        self.selected = slot;
        self.picked = true;
    }

    /// Moves the selection `delta` tabs, stopping at both ends.
    pub(crate) fn step(&mut self, delta: isize) {
        let current = self.tabs.iter().position(|t| t.slot == self.selected);
        let next = current
            .unwrap_or(0)
            .saturating_add_signed(delta)
            .min(self.tabs.len().saturating_sub(1));
        if let Some(tab) = self.tabs.get(next) {
            self.select(tab.slot);
        }
    }

    /// The slot's tab, created in slot order when missing. An existing tab
    /// keeps its output: a multipass reviewer starts once per pass.
    fn tab_mut(&mut self, slot: AgentSlot) -> &mut Tab {
        let index = match self.tabs.binary_search_by_key(&slot, |t| t.slot) {
            Ok(index) => index,
            Err(index) => {
                self.tabs.insert(index, Tab::new(slot));
                index
            }
        };
        &mut self.tabs[index]
    }
}

/// Folds one engine event into the tab state.
pub(crate) fn update_tabs(tabs: &mut Option<AgentTabs>, event: &EngineEvent) {
    match event {
        EngineEvent::TaskStarted { .. } | EngineEvent::AgentStarted { slot: None, .. } => {
            *tabs = None;
        }
        EngineEvent::AgentStarted {
            agent,
            provider,
            model,
            slot: Some(slot),
            ..
        } => {
            // An orchestrator starting again belongs to the group it closed.
            let fresh = tabs.as_ref().is_none_or(|group| {
                group.role != *agent || (group.closed && *slot != AgentSlot::Orchestrator)
            });
            if fresh {
                *tabs = Some(AgentTabs::new(agent.clone()));
            }
            if let Some(group) = tabs {
                let tab = group.tab_mut(*slot);
                tab.provider = provider.clone();
                tab.model = model.clone();
                if *slot == AgentSlot::Orchestrator && !group.picked {
                    group.selected = *slot;
                }
            }
        }
        _ => {}
    }

    let Some(group) = tabs else {
        return;
    };
    let slot = match event {
        EngineEvent::Agent { slot, .. }
        | EngineEvent::AgentStarted { slot, .. }
        | EngineEvent::AgentFinished { slot, .. } => *slot,
        _ => None,
    };
    for tab in &mut group.tabs {
        // A slot-less line (a notice, a task outcome) shows on every tab.
        if slot.is_none_or(|slot| slot == tab.slot) {
            let mut out = event_lines(event, tab.pane.is_open());
            // One agent per tab: stream live and unlabelled.
            out.slot = None;
            tab.pane.apply(out);
        }
    }
    if matches!(
        event,
        EngineEvent::PlanningChanged { planning: false }
            | EngineEvent::DiscoveryChanged { discovering: false }
            | EngineEvent::PhaseChanged { .. }
            | EngineEvent::AgentFinished {
                slot: Some(AgentSlot::Orchestrator),
                ..
            }
    ) {
        group.closed = true;
    }
}
