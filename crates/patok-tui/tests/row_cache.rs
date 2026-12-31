//! D33.1 end to end: an app that draws after every step (a warm row cache)
//! renders identically to an app that replays the same events and key
//! presses but draws only at checkpoints (a cache that syncs across whole
//! bursts of appends, streaming growth, eviction, resizes and tab switches).

mod support;

use std::collections::BTreeMap;

use crossterm::event::KeyCode;
use patok_config::SettingValue;
use patok_core::event::{AgentEvent, AgentSlot, EngineEvent, SessionOutcome};
use patok_core::settings::ApplyTiming;
use patok_tui::{App, FrameFocus};
use support::{draw_buffer_of, press};

const TASKS: &str = "## Group 1\n- [ ] T1.1: scaffold the workspace\n";

/// Both apps share one script; the warm one draws after every step, the cold
/// one only at checkpoints.
struct Rig {
    warm: App,
    cold: App,
    width: u16,
    height: u16,
}

/// The fixture app: a small `output_line_limit` so eviction happens within
/// the script.
fn app() -> App {
    let settings = BTreeMap::from([("output_line_limit".to_string(), SettingValue::Uint(4))]);
    support::app(TASKS, "", settings, None)
}

impl Rig {
    fn new() -> Self {
        Self {
            warm: app(),
            cold: app(),
            width: 80,
            height: 24,
        }
    }

    fn event(&mut self, event: EngineEvent) {
        self.warm.apply(event.clone());
        self.cold.apply(event);
        self.draw_warm();
    }

    fn key(&mut self, code: KeyCode) {
        // The tab keys belong to the focused output frame.
        self.warm.focus = FrameFocus::Output;
        self.cold.focus = FrameFocus::Output;
        press(&mut self.warm, code);
        press(&mut self.cold, code);
        self.draw_warm();
    }

    fn scroll(&mut self, scroll: usize) {
        // Set directly: the scroll keys clamp against the last render's
        // max_scroll, which the cold app has not refreshed since its last
        // checkpoint.
        self.warm.scroll = scroll;
        self.cold.scroll = scroll;
        self.draw_warm();
    }

    fn resize(&mut self, width: u16, height: u16) {
        self.width = width;
        self.height = height;
        self.draw_warm();
    }

    fn draw_warm(&self) {
        draw_buffer_of(&self.warm, self.width, self.height);
    }

    /// Both apps draw once at the current size and must agree, buffer and
    /// max_scroll alike.
    fn checkpoint(&mut self) {
        let warm = draw_buffer_of(&self.warm, self.width, self.height);
        let cold = draw_buffer_of(&self.cold, self.width, self.height);
        assert_eq!(warm, cold, "warm and cold buffers differ");
        assert_eq!(
            self.warm.layout.max_scroll.get(),
            self.cold.layout.max_scroll.get(),
            "warm and cold max_scroll differ"
        );
    }
}

fn started(agent: &str, slot: AgentSlot) -> EngineEvent {
    EngineEvent::AgentStarted {
        agent: agent.into(),
        provider: "claude".into(),
        model: None,
        prompt: String::new(),
        slot: Some(slot),
    }
}

fn delta(text: &str, slot: AgentSlot) -> EngineEvent {
    EngineEvent::Agent {
        event: AgentEvent::TextDelta { text: text.into() },
        slot: Some(slot),
    }
}

/// One unslotted agent delta, streaming onto the main pane's open line (and
/// folding into every member tab).
fn main_delta(text: &str) -> EngineEvent {
    EngineEvent::Agent {
        event: AgentEvent::TextDelta { text: text.into() },
        slot: None,
    }
}

fn text_line(text: &str, slot: AgentSlot) -> EngineEvent {
    EngineEvent::Agent {
        event: AgentEvent::Text { text: text.into() },
        slot: Some(slot),
    }
}

fn thinking(text: &str, slot: AgentSlot) -> EngineEvent {
    EngineEvent::Agent {
        event: AgentEvent::Thinking { text: text.into() },
        slot: Some(slot),
    }
}

fn member_finished(member: u32) -> EngineEvent {
    EngineEvent::MemberFinished {
        member,
        outcome: SessionOutcome::Finished,
    }
}

fn limit_changed(limit: u64) -> EngineEvent {
    EngineEvent::ConfigChanged {
        field: "output_line_limit".into(),
        value: SettingValue::Uint(limit),
        timing: ApplyTiming::Immediate,
    }
}

/// D33.1: the warm and the cold cache draw the same frames across streaming,
/// eviction, a live limit change, scrolling, resizing, tab switching and a
/// fan-out that replaces the tab group.
#[test]
fn warm_and_cold_caches_render_identically() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    let mut rig = Rig::new();

    // Two slotted agents open a tab group; the orchestrator tab is selected
    // and shows the main stream.
    rig.event(EngineEvent::DiscoveryChanged { discovering: true });
    rig.event(started("research", one));
    rig.event(started("research", two));
    rig.checkpoint();

    // Stream deltas into both member tabs and complete lines onto the main
    // stream, thinking markdown included.
    rig.event(delta("alpha ", one));
    rig.event(delta("beta ", two));
    rig.event(delta("gamma", one));
    rig.event(text_line("a complete line", one));
    rig.event(thinking(
        "# Head\n- item one\n- item two\n```\nlet x = 1;\n```",
        two,
    ));
    rig.event(text_line("orchestrator line", AgentSlot::Orchestrator));
    rig.checkpoint();

    // Streaming growth across a checkpoint on the main pane: the warm app
    // cached the open line while it was one row and recounted it as it grew,
    // while the cold app first caches it already grown. A cache that missed
    // the growth would diverge here.
    rig.event(main_delta("ab"));
    rig.event(main_delta(&"c".repeat(200)));
    rig.checkpoint();
    rig.event(main_delta(&"d".repeat(200)));
    rig.event(text_line("closed by a push", AgentSlot::Orchestrator));
    rig.checkpoint();

    // More output than the limit of 4: eviction on the main pane and tabs.
    for i in 0..8 {
        rig.event(text_line(
            &format!("main line {i}"),
            AgentSlot::Orchestrator,
        ));
        rig.event(text_line(&format!("member line {i}"), one));
    }
    rig.checkpoint();

    // Scrolling: at the follow position, partway up and past the top.
    rig.scroll(2);
    rig.checkpoint();
    rig.scroll(10000);
    rig.checkpoint();
    rig.scroll(0);

    // A live limit change trims every pane at once.
    rig.event(limit_changed(2));
    rig.checkpoint();
    rig.event(limit_changed(6));
    rig.event(text_line("after the limit change", two));
    rig.checkpoint();

    // Resizes, including a narrow and a short frame.
    rig.resize(40, 10);
    rig.checkpoint();
    rig.resize(80, 5);
    rig.scroll(3);
    rig.checkpoint();
    rig.resize(80, 24);
    rig.scroll(0);

    // Tab switching: each member tab draws through its own cache key, with
    // the same growth-across-a-checkpoint pattern on the member pane -- the
    // push first closes the old open line so the deltas open a fresh one the
    // cold app has never cached.
    rig.key(KeyCode::Right);
    rig.checkpoint();
    rig.event(text_line("closing line", one));
    rig.event(delta("xy", one));
    rig.event(delta(&"z".repeat(200), one));
    rig.checkpoint();
    rig.event(delta(&"w".repeat(200), one));
    rig.scroll(1);
    rig.checkpoint();
    rig.key(KeyCode::Right);
    rig.checkpoint();
    rig.event(delta("tab two grows ", two));
    rig.event(delta(&"v".repeat(200), two));
    rig.scroll(2);
    rig.checkpoint();
    rig.key(KeyCode::Left);
    rig.checkpoint();
    rig.key(KeyCode::Left);
    rig.checkpoint();

    // A new fan-out replaces the tab group: the old group's cache keys are
    // dropped and the new group draws cold on both apps.
    rig.event(member_finished(1));
    rig.event(member_finished(2));
    rig.event(started("reviewer", one));
    rig.event(started("reviewer", two));
    rig.event(delta("fresh output ", one));
    rig.checkpoint();
    rig.key(KeyCode::Right);
    rig.event(delta("fresh member ", two));
    rig.event(delta(&"u".repeat(200), two));
    rig.checkpoint();
    rig.key(KeyCode::Right);
    rig.checkpoint();
    rig.resize(60, 12);
    rig.checkpoint();
}
