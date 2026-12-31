//! The merged bottom status line: the button bar.

use patok_core::event::Phase;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::common::fitted_prefix;
use crate::app::{App, StopButtons};
use crate::hit::{button_line, button_text};

/// The chip a button records its rect into (T20.6): the string-based match
/// the bar used before sent every non-`m`/non-Enter button to `stop_chip`,
/// which the state buttons would have hijacked; each button now names its
/// own target.
#[derive(Clone, Copy)]
enum Chip {
    Menu,
    Enter,
    Stop,
    Resume,
    Interrupt,
    Detach,
}

/// The merged status line (T86.1): one bottom row holding the key-hint
/// buttons, right-aligned. The transient status message moved out of this
/// line into its own message frame below the task list (SPEC section 14,
/// T20.1), so the bar always shows its buttons, with or without a message.
/// The app status and the run mode live on the pipeline rail above the
/// frames. Hint buttons drop as whole buttons from the tail when they do not
/// fit. The secondary hints (settings, theme, detach, quit) live behind the
/// m menu, so the zone carries the idle Enter button, the running Esc stop
/// button (T134.1) and the m menu button. All three are interactive (T133.1,
/// T134.1): each renders through the shared [`button_line`] so it reads as a
/// modal button, and each records a rect covering its full [`button_text`]
/// width on [`App::layout`'s `menu_chip`, `enter_chip` or `stop_chip` for
/// the mouse hit-test -- a left click anywhere on the button runs its key's
/// action. Interactive mode (T2.1) has no status-bar button; it opens from
/// the m menu or the `I` key (T5.1). While a soft stop is pending or an
/// engine restart is in flight, the bar leads with that state's buttons
/// (SPEC section 14, T20.6) -- a soft stop's `Esc resume` and `q interrupt`
/// (T27.2 dropped its `d detach` button, detach living in the m menu), a
/// restart's `d detach` -- recorded on `resume_chip`, `interrupt_chip` and
/// `detach_chip`; the state's buttons lead the list so the tail-drop removes
/// the m menu button first.
pub(super) fn status_widget(app: &App, area: Rect) -> Paragraph<'static> {
    let width = usize::from(area.width);
    let theme = app.theme();
    // The interactive chips' rects reset every render: a pair dropped for
    // width leaves the zero rect, which contains no real position, so a
    // click misses naturally.
    app.layout.menu_chip.set(Rect::default());
    app.layout.enter_chip.set(Rect::default());
    app.layout.stop_chip.set(Rect::default());
    app.layout.resume_chip.set(Rect::default());
    app.layout.interrupt_chip.set(Rect::default());
    app.layout.detach_chip.set(Rect::default());
    let mut keys: Vec<(&str, &str, Chip)> = Vec::new();
    // T20.6: the state buttons lead the list, so the tail-drop below removes
    // the m menu button first and the state's own buttons stay while the
    // state lasts. The keys keep working exactly as the buttons; the message
    // frame says only what is happening.
    match app.run.stop_buttons {
        Some(StopButtons::SoftStop) => {
            keys.push(("Esc", "resume", Chip::Resume));
            keys.push(("q", "interrupt", Chip::Interrupt));
        }
        Some(StopButtons::Restart) => {
            keys.push(("d", "detach", Chip::Detach));
        }
        None => {}
    }
    // The primary-action hint leads while the engine is idle: Enter starts
    // the build loop while pending tasks remain, creates the queue in
    // NeedsQueue (T5.5) and runs a discovery round otherwise (T46.1); the
    // label comes from `App::enter_label`.
    if app.is_idle() {
        keys.push(("Enter", app.enter_label(), Chip::Enter));
    }
    // The Esc stop chip (T134.1): the Esc binding's scope while a run is
    // active -- a build, a planner run or a discovery run -- a pending soft
    // stop's Esc cancels the stop instead, so the chip hides while one is
    // pending. A click on it opens the stop dialog, exactly like the key;
    // the m menu's stop entry keeps its build-only scope.
    if (app.run.phase == Phase::Running || app.run.planning || app.run.discovering)
        && !app.run.stopping
    {
        keys.push(("Esc", "stop", Chip::Stop));
    }
    // The m menu button: the settings, theme, detach and quit hints live
    // behind the menu modal, so the bar keeps one button for all of them.
    keys.push(("m", "menu", Chip::Menu));
    // A button drops as a whole from the tail when it does not fit the zone
    // left of the chips, so no half-cut button ever shows; the kept prefix
    // is right-aligned. The buttons' own padding separates them from the
    // mode chip, so no extra gap column is added. The drop itself is the
    // shared [`fitted_prefix`] tail-drop with no base and no gap.
    let zone = width;
    let costs = keys
        .iter()
        .map(|(key, label, _)| button_text(key, label).chars().count());
    let (kept, used) = fitted_prefix(costs, 0, 0, zone);
    let kept = &keys[..kept];
    let mut right = vec![Span::raw(" ".repeat(zone.saturating_sub(used)))];
    // The hint zone's running column: the pad ends where the first kept
    // button starts, and each button advances it by its own character count,
    // so every interactive chip's rect is the exact columns its full button
    // text occupies.
    let mut column = zone.saturating_sub(used);
    for &(key, label, chip) in kept {
        // The interactive chips (T133.1, T134.1, T141.1, T20.6) -- the m menu
        // button, the idle Enter button, the running Esc stop button and the
        // stop-family state buttons -- render through the shared
        // [`button_line`] so each reads as the modal button it is, and record
        // a rect covering the full [`button_text`] width -- key, brackets and
        // label together, the same width [`footer_button_rects`] uses -- so a
        // left click anywhere on the button runs its key's action.
        let width = u16::try_from(button_text(key, label).chars().count()).unwrap_or(0);
        let rect = Rect::new(
            area.x + u16::try_from(column).unwrap_or(0),
            area.y,
            width,
            1,
        );
        match chip {
            Chip::Menu => app.layout.menu_chip.set(rect),
            Chip::Enter => app.layout.enter_chip.set(rect),
            Chip::Stop => app.layout.stop_chip.set(rect),
            Chip::Resume => app.layout.resume_chip.set(rect),
            Chip::Interrupt => app.layout.interrupt_chip.set(rect),
            Chip::Detach => app.layout.detach_chip.set(rect),
        }
        right.extend(button_line(key, label, theme).spans);
        column += usize::from(width);
    }
    Paragraph::new(Line::from(right))
}
