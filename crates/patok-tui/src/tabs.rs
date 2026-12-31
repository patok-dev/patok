//! Per-agent tabs of the agent output frame (SPEC section 7): with two or more
//! agents running a role, each has its own tab plus one for the orchestrator.
//! The engine tags only such runs' events with an [`AgentSlot`], so a single
//! agent never gets tabs.
//!
//! The orchestrator tab comes first and is selected by default; it is the main
//! output stream itself, so its `pane` is never fed -- the frame renders
//! `app.run.output` while it is selected. Member tabs hold only their own
//! agent's output plus the slot-less lines, and the view never moves by
//! itself (T29.1).

use std::sync::atomic::{AtomicU64, Ordering};

use patok_core::event::{AgentSlot, EngineEvent, SessionOutcome};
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
    /// The member's outcome once the engine reported it with
    /// [`EngineEvent::MemberFinished`]; `None` while the member runs. Never
    /// set on the orchestrator tab.
    pub outcome: Option<SessionOutcome>,
}

impl Tab {
    fn new(slot: AgentSlot, line_limit: usize) -> Self {
        Self {
            slot,
            provider: String::new(),
            model: None,
            pane: Pane::with_limit(line_limit),
            outcome: None,
        }
    }

    /// The tab's title: `"orchestrator"` for the orchestrator, otherwise the
    /// agent's name without a number. The name is the model's text after the
    /// last `/`, cut before its first `-` token starting with a digit and
    /// prefixed with the provider: `claude` + `sonnet` and `claude` +
    /// `claude-sonnet-5-5` both give `claude-sonnet`. Without a usable model
    /// it is the provider; while the provider is still empty it is `"agent"`.
    /// Identical agents keep identical names.
    pub fn label(&self) -> String {
        let AgentSlot::Agent(_) = self.slot else {
            return "orchestrator".to_string();
        };
        if self.provider.is_empty() {
            return "agent".to_string();
        }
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
        if short.is_empty() {
            self.provider.clone()
        } else if short.starts_with(&self.provider) {
            short
        } else {
            format!("{}-{short}", self.provider)
        }
    }

    /// The tab's title: the label plus a space and a static status symbol
    /// (T29.2, SPEC section 7) -- `●` while the member runs, `✓` once the
    /// engine reported it done, `✘` for failed, cancelled or a blank result.
    /// The orchestrator tab carries no symbol. The symbol depends only on
    /// [`EngineEvent::MemberFinished`], never on `AgentFinished`, so a
    /// multipass reviewer's symbol cannot flip between its passes.
    pub fn title(&self) -> String {
        let label = self.label();
        if self.slot == AgentSlot::Orchestrator {
            return label;
        }
        let symbol = match self.outcome {
            None => '●',
            Some(SessionOutcome::Done | SessionOutcome::Finished) => '✓',
            Some(SessionOutcome::Failed | SessionOutcome::Cancelled) => '✘',
        };
        format!("{label} {symbol}")
    }
}

/// The tabs of one multi-agent run. They stay on screen after the run ends,
/// until the next task or single-agent session replaces them.
pub struct AgentTabs {
    /// The group's unique id (T23.1): a new group is a different pane for
    /// the mouse selection, even with the same role and slots.
    pub id: u64,
    /// The agent type the group runs ("research", "reviewer", ...); empty
    /// for a group the replay fallback created before any `AgentStarted`
    /// survived in the recent events.
    role: String,
    /// The orchestrator first, then the members by index.
    pub tabs: Vec<Tab>,
    /// The selected tab; the orchestrator unless the user picked another.
    pub selected: AgentSlot,
    /// The run is over: the next member start opens a new group.
    closed: bool,
    /// The line limit every tab pane keeps (T31.1); new tabs take it from
    /// here, and `set_line_limit` updates the existing panes live.
    line_limit: usize,
}

impl AgentTabs {
    fn new(role: String, line_limit: usize) -> Self {
        Self {
            id: NEXT_GROUP_ID.fetch_add(1, Ordering::Relaxed),
            role,
            tabs: vec![Tab::new(AgentSlot::Orchestrator, line_limit)],
            selected: AgentSlot::Orchestrator,
            closed: false,
            line_limit,
        }
    }

    /// Sets the line limit of every tab pane, trimming each pane's oldest
    /// lines at once when the new limit is lower (T31.1).
    pub fn set_line_limit(&mut self, limit: usize) {
        self.line_limit = limit;
        for tab in &mut self.tabs {
            tab.pane.set_limit(limit);
        }
    }

    pub fn selected_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.slot == self.selected)
    }

    /// The selected tab when it is a member's (T29.1). The orchestrator tab
    /// is the main stream itself, not a pane of its own, so it gives `None`.
    pub fn member_tab(&self) -> Option<&Tab> {
        self.selected_tab()
            .filter(|tab| tab.slot != AgentSlot::Orchestrator)
    }

    /// Selects a tab on the user's behalf.
    pub(crate) fn select(&mut self, slot: AgentSlot) {
        self.selected = slot;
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

    /// The slot's tab, created in display order (the orchestrator first, then
    /// the members by index) when missing. An existing tab keeps its output: a
    /// multipass reviewer starts once per pass.
    fn tab_mut(&mut self, slot: AgentSlot) -> &mut Tab {
        let index = match self
            .tabs
            .binary_search_by_key(&sort_key(slot), |t| sort_key(t.slot))
        {
            Ok(index) => index,
            Err(index) => {
                self.tabs.insert(index, Tab::new(slot, self.line_limit));
                index
            }
        };
        &mut self.tabs[index]
    }
}

/// The display-order key of a slot: the orchestrator first, then the members
/// by index. Local to the tabs; [`AgentSlot`]'s own `Ord` is unchanged.
fn sort_key(slot: AgentSlot) -> u32 {
    match slot {
        AgentSlot::Orchestrator => 0,
        AgentSlot::Agent(n) => n,
    }
}

/// Folds one engine event into the tab state; `line_limit` is the line
/// limit new tab panes keep (T31.1), the main pane's current limit.
pub(crate) fn update_tabs(tabs: &mut Option<AgentTabs>, event: &EngineEvent, line_limit: usize) {
    // T29.3: the waiting line is a main-stream status line; it never
    // reaches a member tab, so the event folds into nothing here.
    if matches!(event, EngineEvent::AwaitingMembers { .. }) {
        return;
    }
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
            // A group the replay fallback created has no role yet, so its
            // first AgentStarted fills the role in instead of replacing it.
            let fresh = tabs.as_ref().is_none_or(|group| {
                (!group.role.is_empty() && group.role != *agent)
                    || (group.closed && *slot != AgentSlot::Orchestrator)
            });
            if fresh {
                *tabs = Some(AgentTabs::new(agent.clone(), line_limit));
            }
            if let Some(group) = tabs {
                if group.role.is_empty() {
                    group.role = agent.clone();
                }
                let tab = group.tab_mut(*slot);
                tab.provider = provider.clone();
                tab.model = model.clone();
            }
        }
        // Replay fallback (T29.1): the recent-event ring may have dropped a
        // member's AgentStarted, and its output no longer reaches the main
        // stream, so a member-slot agent event recreates a missing group
        // (with an empty role) and a missing tab. The next AgentStarted
        // fills the role and the tab's provider in; an existing tab is
        // left untouched. A newly added tab has no outcome yet, so it
        // reopens a closed group (R29.4); an existing tab does not, so late
        // output from a finished member keeps the group closed. A replayed
        // MemberFinished for a member without a tab creates that tab with
        // its outcome (R29.4, below).
        EngineEvent::Agent {
            slot: Some(slot @ AgentSlot::Agent(_)),
            ..
        } => {
            if tabs.is_none() {
                *tabs = Some(AgentTabs::new(String::new(), line_limit));
            }
            if let Some(group) = tabs.as_mut() {
                if !group.tabs.iter().any(|tab| tab.slot == *slot) {
                    group.closed = false;
                }
                group.tab_mut(*slot);
            }
        }
        EngineEvent::MemberFinished { member, outcome } => {
            if let Some(group) = tabs.as_mut() {
                // A replayed MemberFinished whose member's own events fell
                // out of the ring creates the missing tab with its outcome
                // (R29.4); the tab already carries an outcome, so it does
                // not reopen the group.
                group.tab_mut(AgentSlot::Agent(*member)).outcome = Some(*outcome);
                // Every member tab has reported: the fan-out is over, and
                // the next member start opens a fresh group -- also after a
                // fan-out in which all agents failed.
                let all_reported = group
                    .tabs
                    .iter()
                    .filter(|tab| tab.slot != AgentSlot::Orchestrator)
                    .all(|tab| tab.outcome.is_some());
                if all_reported {
                    group.closed = true;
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
        // The orchestrator tab is the main stream itself; its pane is never
        // fed. A member tab receives its own events and the slot-less lines.
        if tab.slot == AgentSlot::Orchestrator {
            continue;
        }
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
