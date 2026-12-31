//! The modal stack and the one interface every modal implements (finding 20,
//! the rest, in docs/private/structure-review-followup.md): which modal is
//! open is one stack on [`crate::app::App`] instead of seven independent open
//! flags, and the area, the footer buttons, the key handling, the mouse
//! handling and the render of each modal live behind the [`ModalLayer`]
//! trait once, instead of seven `on_*_key` / `on_*_mouse` pairs on `App`.

use std::borrow::Cow;
use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use patok_core::event::Phase;
use ratatui::Frame;
use ratatui::layout::Rect;

use crate::agents::{open_role_dialog, role_dialog_key, role_dialog_mouse};
use crate::app::{
    Action, App, DialogKind, MenuChoice, SOFT_STOP_PENDING, StopButtons, menu_entries,
};
use crate::choice::{ChoiceKey, ChoiceMouse, choice_area, choice_key, choice_mouse};
use crate::hit::{
    chip_clicked, close_clicked, footer_button_code, left_click_in, menu_row_at, settings_row_at,
    theme_row_at,
};
use crate::model_picker::{MODEL_PICKER_BUTTONS, ModelPicker};
use crate::overlay::{
    Entry, FieldKind, PROFILE_DELETE_CHOICES, ProfileDeleteChoice, ProfileDeleteDialog,
    ProfileNameDialog, ProfileNameKind, SETTINGS_CHOICES, StatusLevel, header_fold,
};
use crate::reader::{reader_key, reader_mouse};
use crate::ui::{agents, dialogs, model_picker, reader, settings};
use crate::view::{DELETE_CHOICES, DeleteChoice, STOP_CHOICES, StopChoice};

/// Which modal is open (finding 20): one enum over the modals plus the
/// settings overlay's nested unsaved-changes dialog. The modal stack
/// ([`ModalStack`]) is the writable state: which of these are open, and in
/// what stacking order. This enum is only their identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modal {
    /// The settings overlay.
    Overlay,
    /// The add-task / edit-task dialog.
    Dialog,
    /// The m menu.
    Menu,
    /// The stop dialog.
    Stop,
    /// The delete-task confirmation dialog (T7.2).
    Delete,
    /// The settings overlay's unsaved-changes dialog, stacked on it.
    Confirm,
    /// The theme picker.
    Theme,
    /// The model picker, stacked on the settings overlay or on the role dialog.
    ModelPicker,
    /// A role's agents dialog, stacked on the settings overlay (SPEC section 8).
    RoleDialog,
    /// The profile name dialog (new profile or rename), stacked on the
    /// settings overlay (T8.4).
    ProfileName,
    /// The profile delete confirmation, stacked on the settings overlay (T8.4).
    ProfileDelete,
    /// The interactive provider picker.
    InteractivePicker,
    /// The embedded provider terminal (T2.3).
    Terminal,
    /// The task reader popup (SPEC section 13, T18.1).
    Reader,
}

/// The open modals, one stack (finding 20, the rest): the bottom modal first,
/// the top modal -- the one that wins keys, mouse and the top pixel layer --
/// last. Key dispatch, mouse dispatch and the render order all read this one
/// stack, so they cannot disagree.
///
/// Which combinations are legitimately open together, from reading every
/// opener: five, all over [`Modal::Overlay`]. The unsaved-changes confirm
/// dialog over a dirty settings overlay, created solely by the overlay's own
/// close path (Esc or q on a dirty overlay), popped by its Cancel choice and
/// closed together with the overlay by its Save and Discard choices. The role
/// dialog, opened by Enter, Space or a click on an Agents-section role row and
/// popped by its own Esc, q, Done or [x] (SPEC section 8). The model picker,
/// opened by Enter on a role dialog's agent row and stacked over the overlay
/// or the role dialog, popped by its own Esc, Select or Custom. The profile
/// name dialog, opened by `n` (new) or `r` (rename) on the Profile row and
/// popped by its Enter, Esc or [x] (T8.4). And the profile delete
/// confirmation, opened by `d` on the Profile row and popped by its Enter,
/// Esc or [x] (T8.4). Every other modal is opened only with an empty stack: an
/// open modal swallows every key and mouse event, so the direct keys (`t`,
/// `m`, `?`, `a`, `d` and Esc while a run is active) and the three status-bar
/// chips never run while another modal is open. The m menu's Enter entries are
/// replacements, not stacks -- the menu closes first, then the target opens --
/// and a click on the menu chip while the menu is open closes it. So
/// [`ModalStack::push`] accepts only an empty stack, the confirm, the role
/// dialog, the model picker, the profile name dialog or the profile delete
/// confirmation over the overlay, and the model picker over the role dialog;
/// every other push is a refused no-op.
#[derive(Default)]
pub(crate) struct ModalStack {
    /// The open modals, bottom first.
    modals: Vec<Modal>,
}

impl ModalStack {
    /// The empty stack: no modal open.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Stacks `modal` on the top, or refuses it as a no-op: see the struct's
    /// documentation for the one legitimate combination. Returns whether the
    /// modal was stacked, so a refused open can leave every other piece of
    /// state untouched.
    pub(crate) fn push(&mut self, modal: Modal) -> bool {
        let stacks = match (self.modals.last(), modal) {
            // A modal opens on the empty stack; the confirm, the role dialog,
            // the model picker and the two profile dialogs are not modals of
            // their own, they exist only stacked on the overlay (the picker
            // also on the role dialog).
            (
                None,
                Modal::Confirm
                | Modal::ModelPicker
                | Modal::RoleDialog
                | Modal::ProfileName
                | Modal::ProfileDelete,
            ) => false,
            (None, _) => true,
            // The legitimate co-open pairs: the unsaved-changes dialog, the
            // role dialog, the model picker and the two profile dialogs over
            // the settings overlay, and the model picker over the role dialog.
            (
                Some(&Modal::Overlay),
                Modal::Confirm
                | Modal::ModelPicker
                | Modal::RoleDialog
                | Modal::ProfileName
                | Modal::ProfileDelete,
            ) => true,
            (Some(&Modal::RoleDialog), Modal::ModelPicker) => true,
            (Some(_), _) => false,
        };
        if stacks {
            self.modals.push(modal);
        }
        stacks
    }

    /// Removes `modal` and every modal stacked above it, so closing the
    /// settings overlay also dismisses the unsaved-changes dialog nested in
    /// it. A modal that is not on the stack is a no-op.
    pub(crate) fn pop(&mut self, modal: Modal) {
        if let Some(at) = self.modals.iter().position(|open| *open == modal) {
            self.modals.truncate(at);
        }
    }

    /// The top modal: the one that wins keys, mouse and the top pixel layer,
    /// `None` when no modal is open. Pure, so callers can then take `&mut`.
    pub(crate) fn top(&self) -> Option<Modal> {
        self.modals.last().copied()
    }

    /// Whether `modal` is anywhere on the stack.
    pub(crate) fn contains(&self, modal: Modal) -> bool {
        self.modals.contains(&modal)
    }

    /// Whether no modal is open.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.modals.is_empty()
    }

    /// The open modals, bottom first: the render order, the bottom layer
    /// drawn first and the top modal last.
    pub(crate) fn iter(&self) -> impl Iterator<Item = Modal> + '_ {
        self.modals.iter().copied()
    }
}

/// The m menu's footer buttons (finding 20): defined once beside the menu's
/// rows, shared by the renderer and the mouse hit-test, so the drawn buttons
/// and their hit-test rectangles agree by construction.
pub(crate) const MENU_BUTTONS: [(&str, &str); 2] = [("Enter", "Confirm"), ("Esc", "Close")];

/// The interactive picker's footer buttons: shared by the renderer and the
/// mouse hit-test.
pub(crate) const PICKER_BUTTONS: [(&str, &str); 2] = [("Enter", "Open"), ("Esc", "Close")];

/// The embedded terminal's footer button: the exit chord, shared by the
/// renderer and the mouse hit-test.
pub(crate) const TERMINAL_BUTTONS: [(&str, &str); 1] = [("Ctrl+]", "Close")];

/// The theme picker's footer buttons (finding 20): shared by the renderer
/// and the mouse hit-test.
pub(crate) const THEME_BUTTONS: [(&str, &str); 2] = [("Enter", "Save"), ("Esc", "Cancel")];

/// The role dialog's footer buttons: Done stands for Esc, shared by the
/// renderer and the mouse hit-test.
pub(crate) const ROLE_DIALOG_BUTTONS: [(&str, &str); 1] = [("Esc", "Done")];

/// The profile name dialog's footer buttons (T8.4): shared by the renderer
/// and the mouse hit-test.
pub(crate) const PROFILE_NAME_BUTTONS: [(&str, &str); 2] =
    [("Enter", "Confirm"), ("Esc", "Cancel")];

/// The profile delete confirmation's footer buttons (T8.4): shared by the
/// renderer and the mouse hit-test.
pub(crate) const PROFILE_DELETE_BUTTONS: [(&str, &str); 2] =
    [("Enter", "Confirm"), ("Esc", "Cancel")];

/// The settings overlay's footer buttons (finding 20): shared by the
/// renderer and the mouse hit-test.
pub(crate) const OVERLAY_BUTTONS: [(&str, &str); 1] = [("Esc", "Close")];

/// The stop dialog's footer Esc label (finding 20): the one spelling its
/// renderer and its mouse hit-test share.
pub(crate) const STOP_ESC_LABEL: &str = "Close";

/// The stop dialog's footer buttons (finding 20): the shared choice-dialog
/// footer pairs built from the stop dialog's Esc label.
pub(crate) const STOP_BUTTONS: [(&str, &str); 2] = [("Enter", "Confirm"), ("Esc", STOP_ESC_LABEL)];

/// The delete dialog's footer Esc label (T7.2): shared by its renderer and its mouse hit-test.
pub(crate) const DELETE_ESC_LABEL: &str = "Cancel";

/// The delete dialog's footer buttons (T7.2).
pub(crate) const DELETE_BUTTONS: [(&str, &str); 2] =
    [("Enter", "Confirm"), ("Esc", DELETE_ESC_LABEL)];

/// The unsaved-changes dialog's footer Esc label (finding 20): the one
/// spelling its renderer and its mouse hit-test share.
pub(crate) const CONFIRM_ESC_LABEL: &str = "Cancel";

/// The unsaved-changes dialog's footer buttons (finding 20): the shared
/// choice-dialog footer pairs built from the dialog's Esc label.
pub(crate) const CONFIRM_BUTTONS: [(&str, &str); 2] =
    [("Enter", "Confirm"), ("Esc", CONFIRM_ESC_LABEL)];

/// One modal's whole interface (finding 20, the rest): the area, the footer
/// buttons, the key handling, the mouse handling and the render behind one
/// trait, so each modal is defined once and the dispatch, the hit-tests and
/// the renderers all read the same definitions.
pub(crate) trait ModalLayer: Copy {
    /// The modal's rect on `screen`. The menu's height follows whether a
    /// build runs, so it reads the app.
    fn area(self, app: &App, screen: Rect) -> Rect;
    /// The modal footer's buttons: the pairs the renderer draws and the
    /// mouse hit-test reads, agreeing by construction. The dialog's primary
    /// label is computed from the dialog kind ([`App::primary_label`], no longer
    /// from the scenario since T5.5), so it is the one
    /// modal whose buttons are computed rather than a table entry.
    fn buttons(self, app: &App) -> Cow<'static, [(&'static str, &'static str)]>;
    /// One key aimed at the modal; every other key is swallowed.
    fn on_key(self, app: &mut App, key: KeyEvent, ctrl: bool) -> Action;
    /// One mouse event aimed at the modal; every other event is swallowed.
    fn on_mouse(self, app: &mut App, mouse: MouseEvent) -> Action;
    /// Draws the modal on top of whatever is already in the frame.
    fn render(self, frame: &mut Frame, app: &App);
}

impl ModalLayer for Modal {
    fn area(self, app: &App, screen: Rect) -> Rect {
        match self {
            Modal::Overlay => settings::settings_area(screen),
            Modal::Confirm | Modal::Stop | Modal::Delete => choice_area(screen),
            Modal::Dialog => dialogs::dialog_area(screen),
            Modal::Menu => dialogs::menu_area(screen, app.run.phase == Phase::Running),
            Modal::Theme => dialogs::theme_area(screen),
            Modal::ModelPicker => model_picker_rect(app, screen),
            Modal::RoleDialog => agents::role_dialog_area(app, screen),
            Modal::ProfileName => settings::profile_name_area(screen),
            Modal::ProfileDelete => choice_area(screen),
            Modal::InteractivePicker => {
                dialogs::interactive_picker_area(screen, app.run.phase == Phase::Running)
            }
            Modal::Terminal => dialogs::terminal_area(screen),
            // The reader uses the shared dialog area, so its size does not
            // depend on the shown task's text (SPEC section 13).
            Modal::Reader => dialogs::dialog_area(screen),
        }
    }

    fn buttons(self, app: &App) -> Cow<'static, [(&'static str, &'static str)]> {
        match self {
            Modal::Overlay => Cow::Borrowed(&OVERLAY_BUTTONS),
            Modal::Dialog => Cow::Owned(vec![("Enter", app.primary_label()), ("Esc", "Close")]),
            Modal::Menu => Cow::Borrowed(&MENU_BUTTONS),
            Modal::Stop => Cow::Borrowed(&STOP_BUTTONS),
            Modal::Delete => Cow::Borrowed(&DELETE_BUTTONS),
            Modal::Confirm => Cow::Borrowed(&CONFIRM_BUTTONS),
            Modal::Theme => Cow::Borrowed(&THEME_BUTTONS),
            Modal::ModelPicker => Cow::Borrowed(&MODEL_PICKER_BUTTONS),
            Modal::RoleDialog => Cow::Borrowed(&ROLE_DIALOG_BUTTONS),
            Modal::ProfileName => Cow::Borrowed(&PROFILE_NAME_BUTTONS),
            Modal::ProfileDelete => Cow::Borrowed(&PROFILE_DELETE_BUTTONS),
            Modal::InteractivePicker => Cow::Borrowed(&PICKER_BUTTONS),
            Modal::Terminal => Cow::Borrowed(&TERMINAL_BUTTONS),
            // The reader's buttons are computed (SPEC section 13): Edit
            // joins only while the shown task is pending -- for a done or
            // running task it is inactive and not advertised.
            Modal::Reader => {
                let mut buttons = vec![("←", "Prev"), ("→", "Next")];
                if app.editable(app.reader.index) {
                    buttons.push(("e", "Edit"));
                }
                buttons.push(("Esc", "Close"));
                Cow::Owned(buttons)
            }
        }
    }

    fn on_key(self, app: &mut App, key: KeyEvent, ctrl: bool) -> Action {
        match self {
            Modal::Overlay => overlay_key(app, key),
            Modal::Dialog => dialog_key(app, key, ctrl),
            Modal::Menu => menu_key(app, key),
            Modal::Stop => stop_key(app, key),
            Modal::Delete => delete_key(app, key),
            // The unsaved-changes dialog's keys are the overlay's nested
            // dialog's, not the overlay's own rows'.
            Modal::Confirm => app.overlay.on_confirm_key(&mut app.modals, key.code),
            Modal::Theme => theme_key(app, key, ctrl),
            Modal::ModelPicker => model_picker_key(app, key),
            Modal::RoleDialog => role_dialog_key(app, key),
            Modal::ProfileName => profile_name_key(app, key),
            Modal::ProfileDelete => profile_delete_key(app, key),
            Modal::InteractivePicker => picker_key(app, key),
            Modal::Terminal => app.terminal_key(key),
            Modal::Reader => reader_key(app, key, ctrl),
        }
    }

    fn on_mouse(self, app: &mut App, mouse: MouseEvent) -> Action {
        match self {
            Modal::Overlay => overlay_mouse(app, mouse),
            Modal::Dialog => dialog_mouse(app, mouse),
            Modal::Menu => menu_mouse(app, mouse),
            Modal::Stop => stop_mouse(app, mouse),
            Modal::Delete => delete_mouse(app, mouse),
            Modal::Confirm => confirm_mouse(app, mouse),
            Modal::Theme => theme_mouse(app, mouse),
            Modal::ModelPicker => model_picker_mouse(app, mouse),
            Modal::RoleDialog => role_dialog_mouse(app, mouse),
            Modal::ProfileName => profile_name_mouse(app, mouse),
            Modal::ProfileDelete => profile_delete_mouse(app, mouse),
            Modal::InteractivePicker => picker_mouse(app, mouse),
            Modal::Terminal => app.terminal_mouse(mouse),
            Modal::Reader => reader_mouse(app, mouse),
        }
    }

    fn render(self, frame: &mut Frame, app: &App) {
        match self {
            Modal::Overlay => settings::render_settings_overlay(frame, app),
            Modal::Confirm => settings::render_settings_confirm(frame, app),
            Modal::Dialog => dialogs::render_dialog(frame, app),
            Modal::Menu => dialogs::render_menu(frame, app),
            Modal::Stop => dialogs::render_stop_dialog(frame, app),
            Modal::Delete => dialogs::render_delete_dialog(frame, app),
            Modal::Theme => dialogs::render_theme_modal(frame, app),
            Modal::ModelPicker => {
                if let Some(state) = &app.model_picker {
                    let catalog = app.model_catalog.get(state.picker.provider());
                    model_picker::render_model_picker(frame, app.theme(), &state.picker, catalog);
                }
            }
            Modal::RoleDialog => agents::render_role_dialog(frame, app),
            Modal::ProfileName => settings::render_profile_name(frame, app),
            Modal::ProfileDelete => settings::render_profile_delete(frame, app),
            Modal::InteractivePicker => dialogs::render_interactive_picker(frame, app),
            Modal::Terminal => dialogs::render_terminal(frame, app),
            Modal::Reader => reader::render_reader(frame, app),
        }
    }
}

/// A bare key press of `code`, the form the mouse handlers forward to their
/// key paths with.
fn bare(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The settings overlay's key path: the focused row's current value is read
/// before the state is borrowed mutably.
fn overlay_key(app: &mut App, key: KeyEvent) -> Action {
    let entry = app.overlay.focused();
    // Enter and Space on a role row open the role's dialog -- before the
    // override guard, because an overridden role still opens (its dialog's
    // read-only rows name the source). A row click runs this same Enter.
    if app.overlay.editor.is_none()
        && matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))
        && let Entry::Row(row) = entry
        && let FieldKind::Role(role) = row.kind
    {
        return open_role_dialog(app, role);
    }
    let current = app.setting_value(entry);
    // Guard: on an overridden row with no editor open, Enter, Space, Left, Right
    // and unmodified h/l do nothing (read-only).
    if app.overlay.editor.is_none()
        && let Entry::Row(row) = entry
        && app.override_source(row.schema, row.key).is_some()
        && matches!(
            key.code,
            KeyCode::Enter
                | KeyCode::Char(' ')
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Char('h')
                | KeyCode::Char('l')
        )
    {
        return Action::None;
    }
    // Left/Right (and h/l) on the Profile row switch the selected profile at
    // once through the engine's profile command (T8.3) -- after the override
    // guard, so an overridden `profile` key stays read-only and sends nothing.
    if app.overlay.editor.is_none()
        && let Entry::Row(row) = entry
        && let FieldKind::Profile = row.kind
    {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let step = match key.code {
            KeyCode::Left => Some(-1),
            KeyCode::Right => Some(1),
            KeyCode::Char('h') if !ctrl => Some(-1),
            KeyCode::Char('l') if !ctrl => Some(1),
            _ => None,
        };
        if let Some(step) = step {
            return cycle_profile(app, step);
        }
        // n/r/d create, rename and delete profiles (T8.4) -- at once through
        // the engine's profile command, like the switch, never as drafts.
        if !ctrl
            && matches!(
                key.code,
                KeyCode::Char('n') | KeyCode::Char('r') | KeyCode::Char('d')
            )
        {
            return profile_row_key(app, key.code);
        }
    }
    let action = app.overlay.on_key(&mut app.modals, key, current);
    app.overlay.lock_fields(&app.daemon_overrides);
    action
}

/// Left/Right on the Profile row cycle the selected profile: `default`
/// followed by `app.profiles`, wrapping (T8.3, SPEC section 8). The switch
/// acts at once through the engine's profile command, not as a draft: with
/// unsaved drafts it is refused with a message and sends nothing, and with
/// no other profile there is nothing to switch to. Selecting `default` is
/// `Select(None)`.
fn cycle_profile(app: &mut App, step: isize) -> Action {
    if app.overlay.dirty() {
        app.overlay.status = Some((
            "Save or discard the drafted changes first".to_string(),
            crate::overlay::StatusLevel::Info,
        ));
        return Action::None;
    }
    // `default` first, then every defined profile; the cycle wraps.
    let mut options: Vec<Option<String>> = vec![None];
    options.extend(app.profiles.iter().cloned().map(Some));
    if options.len() < 2 {
        // No other profile exists: nothing to switch to.
        return Action::None;
    }
    let current = app.profile.clone();
    let index = options
        .iter()
        .position(|option| *option == current)
        .unwrap_or(0);
    let next =
        options[((index as isize + step).rem_euclid(options.len() as isize)) as usize].clone();
    Action::Profile(patok_core::settings::ProfileAction::Select(next))
}

/// The message a profile dialog's confirm shows when `profile` became
/// overridden while the dialog was open (T8.4): the engine's own rejection
/// text, shown on the overlay's status line, where engine rejections show.
const PROFILE_OVERRIDDEN_MESSAGE: &str = "profile is set by an override and cannot be changed";

/// `n`/`r`/`d` on the Profile row (T8.4): create, rename and delete profiles
/// at once through the engine's profile command, like the Left/Right switch.
/// All three are refused with unsaved drafts (the switch's message) and when
/// `profile` is overridden (the read-only row sends nothing, like its switch
/// keys); `r` and `d` on `default` show a message, because the default
/// profile is fixed and cannot be renamed or deleted (SPEC section 3).
fn profile_row_key(app: &mut App, code: KeyCode) -> Action {
    if app.daemon_overrides.contains_key("profile") {
        return Action::None;
    }
    if app.overlay.dirty() {
        app.overlay.status = Some((
            "Save or discard the drafted changes first".to_string(),
            StatusLevel::Info,
        ));
        return Action::None;
    }
    match code {
        KeyCode::Char('n') => open_profile_name(app, ProfileNameKind::Add),
        KeyCode::Char('r') => match app.profile.clone() {
            Some(from) => open_profile_name(app, ProfileNameKind::Rename { from }),
            None => {
                app.overlay.status = Some((
                    "The default profile cannot be renamed".to_string(),
                    StatusLevel::Info,
                ));
                Action::None
            }
        },
        KeyCode::Char('d') => match app.profile.clone() {
            Some(name) => open_profile_delete(app, name),
            None => {
                app.overlay.status = Some((
                    "The default profile cannot be deleted".to_string(),
                    StatusLevel::Info,
                ));
                Action::None
            }
        },
        _ => Action::None,
    }
}

/// Opens the profile name dialog over the settings overlay (T8.4). A refused
/// push (another modal already open) is a no-op. A rename pre-fills the
/// buffer with the captured current name.
fn open_profile_name(app: &mut App, kind: ProfileNameKind) -> Action {
    if !app.modals.push(Modal::ProfileName) {
        return Action::None;
    }
    let buffer = match &kind {
        ProfileNameKind::Add => String::new(),
        ProfileNameKind::Rename { from } => from.clone(),
    };
    app.overlay.profile_name = Some(ProfileNameDialog {
        kind,
        buffer,
        status: None,
        close: Cell::new(Rect::default()),
        footer: Cell::new(Rect::default()),
    });
    Action::None
}

/// Closes the profile name dialog with no effect: Esc, the [x] and the Cancel
/// button all run this path.
fn close_profile_name(app: &mut App) {
    app.modals.pop(Modal::ProfileName);
    app.overlay.profile_name = None;
}

/// Opens the profile delete confirmation over the settings overlay (T8.4),
/// capturing the profile name now: the selected profile can change while the
/// dialog is open. A refused push is a no-op. The default selection is the
/// first choice, Delete, like the delete-task dialog's.
fn open_profile_delete(app: &mut App, name: String) -> Action {
    if !app.modals.push(Modal::ProfileDelete) {
        return Action::None;
    }
    app.overlay.profile_delete = Some(ProfileDeleteDialog {
        name,
        selected: 0,
        close: Cell::new(Rect::default()),
        body: Cell::new(Rect::default()),
        footer: Cell::new(Rect::default()),
    });
    Action::None
}

/// Closes the profile delete confirmation with no effect.
fn close_profile_delete(app: &mut App) {
    app.modals.pop(Modal::ProfileDelete);
    app.overlay.profile_delete = None;
}

/// The profile name dialog's keys (T8.4): typing edits the buffer, Backspace
/// and Ctrl+U work, Enter confirms, Esc cancels, and everything else is
/// swallowed.
fn profile_name_key(app: &mut App, key: KeyEvent) -> Action {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => {
            close_profile_name(app);
            Action::None
        }
        KeyCode::Enter => confirm_profile_name(app),
        KeyCode::Backspace => {
            if let Some(dialog) = app.overlay.profile_name.as_mut() {
                dialog.buffer.pop();
            }
            Action::None
        }
        KeyCode::Char('u') if ctrl => {
            if let Some(dialog) = app.overlay.profile_name.as_mut() {
                dialog.buffer.clear();
            }
            Action::None
        }
        KeyCode::Char(c) if !ctrl && !c.is_control() => {
            if let Some(dialog) = app.overlay.profile_name.as_mut() {
                dialog.buffer.push(c);
            }
            Action::None
        }
        _ => Action::None,
    }
}

/// Enter in the profile name dialog (T8.4): validate the trimmed buffer with
/// `validate_profile_name` against the app's profile list -- an error shows
/// inside the dialog and keeps it open. Renaming to the unchanged name just
/// closes (the engine would reject it as "already exists"). Otherwise the
/// dialog closes and the add or rename command goes out through the engine's
/// profile command; its rejection shows on the overlay's status line. If
/// `profile` became overridden while the dialog was open, confirming sends
/// nothing, closes the dialog and shows the message on the overlay's status
/// line.
fn confirm_profile_name(app: &mut App) -> Action {
    if app.daemon_overrides.contains_key("profile") {
        close_profile_name(app);
        app.overlay.status = Some((PROFILE_OVERRIDDEN_MESSAGE.to_string(), StatusLevel::Error));
        return Action::None;
    }
    let Some(dialog) = app.overlay.profile_name.as_ref() else {
        return Action::None;
    };
    let kind = dialog.kind.clone();
    let name = dialog.buffer.trim().to_string();
    if let ProfileNameKind::Rename { from } = &kind
        && name == *from
    {
        close_profile_name(app);
        return Action::None;
    }
    match patok_core::settings::validate_profile_name(&name, &app.profiles) {
        Err(error) => {
            if let Some(dialog) = app.overlay.profile_name.as_mut() {
                dialog.status = Some(error);
            }
            Action::None
        }
        Ok(validated) => {
            close_profile_name(app);
            match kind {
                ProfileNameKind::Add => {
                    Action::Profile(patok_core::settings::ProfileAction::Add(validated))
                }
                ProfileNameKind::Rename { from } => {
                    Action::Profile(patok_core::settings::ProfileAction::Rename {
                        from,
                        to: validated,
                    })
                }
            }
        }
    }
}

/// The profile name dialog's mouse handling (T8.4): the title row's [x] and
/// the footer's buttons run their keys through the dialog's key path;
/// everything else is swallowed (the buffer is keyboard-edited).
fn profile_name_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    let Some(dialog) = app.overlay.profile_name.as_ref() else {
        app.modals.pop(Modal::ProfileName);
        return Action::None;
    };
    if close_clicked(&mouse, dialog.close.get()) {
        return profile_name_key(app, bare(KeyCode::Esc));
    }
    let buttons = Modal::ProfileName.buttons(app);
    if let Some(code) = footer_button_code(&mouse, dialog.footer.get(), &buttons) {
        return profile_name_key(app, bare(code));
    }
    Action::None
}

/// The profile delete confirmation's keys (T8.4): Up/Down move the selection,
/// Enter on Delete emits the delete command for the captured name, Enter on
/// Cancel and Esc close with no effect, and everything else is swallowed. The
/// shared choice-dialog key handling moves the selection; this owns only the
/// Enter dispatch.
fn profile_delete_key(app: &mut App, key: KeyEvent) -> Action {
    let outcome = {
        let Some(dialog) = app.overlay.profile_delete.as_mut() else {
            app.modals.pop(Modal::ProfileDelete);
            return Action::None;
        };
        choice_key(
            key.code,
            false,
            PROFILE_DELETE_CHOICES.len(),
            &mut dialog.selected,
        )
    };
    match outcome {
        ChoiceKey::Close => {
            close_profile_delete(app);
            Action::None
        }
        ChoiceKey::Enter(index) => match PROFILE_DELETE_CHOICES[index] {
            ProfileDeleteChoice::Delete => confirm_profile_delete(app),
            ProfileDeleteChoice::Cancel => {
                close_profile_delete(app);
                Action::None
            }
        },
        ChoiceKey::Swallowed => Action::None,
    }
}

/// Enter on the delete confirmation's Delete choice (T8.4): the dialog closes
/// and the delete command for the captured name goes out through the engine's
/// profile command; its rejection shows on the overlay's status line. If
/// `profile` became overridden while the dialog was open, confirming sends
/// nothing, closes the dialog and shows the message on the overlay's status
/// line.
fn confirm_profile_delete(app: &mut App) -> Action {
    if app.daemon_overrides.contains_key("profile") {
        close_profile_delete(app);
        app.overlay.status = Some((PROFILE_OVERRIDDEN_MESSAGE.to_string(), StatusLevel::Error));
        return Action::None;
    }
    let Some(dialog) = app.overlay.profile_delete.as_ref() else {
        return Action::None;
    };
    let name = dialog.name.clone();
    close_profile_delete(app);
    Action::Profile(patok_core::settings::ProfileAction::Delete(name))
}

/// The profile delete confirmation's mouse handling (T8.4), the delete-task
/// dialog's: a footer button or the close button runs its key through the
/// dialog's key path, a pointer move over a choice row moves the highlight,
/// and a left click on a row is that row's Enter. Everything else is
/// swallowed.
fn profile_delete_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    let Some(dialog) = app.overlay.profile_delete.as_ref() else {
        app.modals.pop(Modal::ProfileDelete);
        return Action::None;
    };
    let buttons = Modal::ProfileDelete.buttons(app);
    let outcome = choice_mouse(
        &mouse,
        dialog.close.get(),
        dialog.footer.get(),
        &buttons,
        dialog.body.get(),
        PROFILE_DELETE_CHOICES.len(),
    );
    match outcome {
        ChoiceMouse::Key(code) => profile_delete_key(app, bare(code)),
        // The move moves only the highlight, never the dispatch.
        ChoiceMouse::Hover(index) => {
            if let Some(dialog) = app.overlay.profile_delete.as_mut() {
                dialog.selected = index;
            }
            Action::None
        }
        // The click is the row's Enter key verbatim: it moves the selection
        // to the row, then runs the Enter dispatch.
        ChoiceMouse::Click(index) => {
            if let Some(dialog) = app.overlay.profile_delete.as_mut() {
                dialog.selected = index;
            }
            profile_delete_key(app, bare(KeyCode::Enter))
        }
        ChoiceMouse::None => Action::None,
    }
}

/// The settings overlay's mouse handling (T59.1, T136.1): a click on the
/// bottom line's Close button runs exactly the Esc key through the
/// overlay's key path -- a clean overlay closes, a dirty one opens the
/// unsaved-changes dialog. A click on the title row's close button runs the
/// same Esc key (T66.1). A wheel step scrolls the list one row per
/// step without moving the selection, clamped at the list's ends, and a
/// left click inside a rendered list row runs that row's Enter key
/// verbatim -- it selects the row first, so a click and Enter on the
/// same row are indistinguishable (a click on a model row opens the
/// model picker, T4.4). A pointer move inside a rendered
/// list row moves the selection highlight to that row with the same
/// viewport follow the Up and Down keys run, without running it
/// (T145.1). The inline editor is modal like its keys: while it is
/// open, row clicks, wheel steps and pointer moves are swallowed.
/// Everything else is swallowed, as before.
fn overlay_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    if close_clicked(&mouse, app.overlay.close.get()) {
        return overlay_key(app, bare(KeyCode::Esc));
    }
    let buttons = Modal::Overlay.buttons(app);
    if let Some(code) = footer_button_code(&mouse, app.overlay.footer.get(), &buttons) {
        return overlay_key(app, bare(code));
    }
    // The inline editor is modal: while it is open, row clicks, wheel
    // steps and pointer moves are swallowed, like every key that is
    // not the editor's.
    if app.overlay.editor.is_some() {
        return Action::None;
    }
    let position = ratatui::layout::Position::new(mouse.column, mouse.row);
    let row = settings_row_at(
        position,
        app.overlay.list.get(),
        app.overlay.scroll.get(),
        app.overlay.visible().len(),
    );
    match mouse.kind {
        // The pointer move moves only the selection highlight and the
        // viewport's follow (T145.1): it never runs the row's Enter
        // key, and a move that misses every row -- the blank viewport
        // rows past the last entry, the help box, the border, the
        // footer, the shell outside -- leaves the focus and the
        // offset alone.
        MouseEventKind::Moved => {
            if let Some(index) = row {
                app.overlay.hover_focus(index);
            }
        }
        MouseEventKind::ScrollUp => {
            app.overlay.scroll_by(-1);
        }
        MouseEventKind::ScrollDown => {
            app.overlay.scroll_by(1);
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(index) = row {
                // The click is the row's Enter key verbatim: it moves
                // the focus to the row, then runs the Enter dispatch,
                // which reads the row's current value -- so a click and
                // Enter on the same row are indistinguishable.
                app.overlay.focus = index;
                return overlay_key(app, bare(KeyCode::Enter));
            }
        }
        _ => {}
    }
    Action::None
}

/// The model picker's rect: empty when it is not open.
fn model_picker_rect(app: &App, screen: Rect) -> Rect {
    let Some(state) = &app.model_picker else {
        return Rect::default();
    };
    let catalog = app.model_catalog.get(state.picker.provider());
    model_picker::model_picker_area(
        screen,
        state.picker.entries(catalog).len(),
        ModelPicker::status_note(catalog).is_some(),
    )
}

/// The model picker's keys (T4.4): the picker steps, the app applies the outcome.
fn model_picker_key(app: &mut App, key: KeyEvent) -> Action {
    let Some(state) = app.model_picker.as_mut() else {
        app.modals.pop(Modal::ModelPicker);
        return Action::None;
    };
    let catalog = app.model_catalog.get(state.picker.provider());
    let outcome = state.picker.on_key(key, catalog);
    app.finish_model_picker(outcome)
}

/// The model picker's mouse handling (T4.4), applied like its keys.
fn model_picker_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    let Some(state) = app.model_picker.as_mut() else {
        app.modals.pop(Modal::ModelPicker);
        return Action::None;
    };
    let catalog = app.model_catalog.get(state.picker.provider());
    let outcome = state.picker.on_mouse(mouse, catalog);
    app.finish_model_picker(outcome)
}

/// The unsaved-changes dialog's mouse handling (T59.1): a click on one of
/// the bottom line's buttons runs exactly that button's key through the
/// dialog's key path -- Enter confirms the selected choice (save, discard
/// or cancel) and Esc returns to the overlay with the drafts intact. A
/// click on the title row's close button returns to the overlay the same
/// way (T66.1). A pointer move over one of the dialog's three choice rows
/// moves the selection highlight there without confirming it, and a left
/// click inside a choice row runs that row's Enter key verbatim, so a click
/// and Enter on a row are indistinguishable (T146.1). A move or click
/// inside the dialog that misses every row -- the blank body padding
/// below the choices, the border, the title -- or lands outside it does
/// nothing. Everything else is swallowed, as before.
fn confirm_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    let buttons = Modal::Confirm.buttons(app);
    match choice_mouse(
        &mouse,
        app.overlay.confirm_close.get(),
        app.overlay.confirm_footer.get(),
        &buttons,
        app.overlay.confirm_body.get(),
        SETTINGS_CHOICES.len(),
    ) {
        ChoiceMouse::Key(code) => app.overlay.on_confirm_key(&mut app.modals, code),
        // The move moves only the highlight, never the dispatch.
        ChoiceMouse::Hover(index) => {
            app.overlay.confirm_selected = index;
            Action::None
        }
        // The click is the row's Enter key verbatim: it moves the
        // selection to the row, then runs the Enter dispatch, so a
        // click and Enter on the same row are indistinguishable.
        ChoiceMouse::Click(index) => {
            app.overlay.confirm_selected = index;
            app.overlay.on_confirm_key(&mut app.modals, KeyCode::Enter)
        }
        ChoiceMouse::None => Action::None,
    }
}

/// The stop dialog's keys: Up/Down and `k`/`j` move the selection, Enter
/// confirms it, Esc closes with no effect, and everything else is swallowed.
/// Ctrl+C is handled before this runs (it detaches from anywhere). The shared
/// choice-dialog key handling moves the selection (finding 6); this owns
/// only the Enter dispatch.
fn stop_key(app: &mut App, key: KeyEvent) -> Action {
    match choice_key(key.code, true, STOP_CHOICES.len(), &mut app.stop.selected) {
        ChoiceKey::Close => app.modals.pop(Modal::Stop),
        ChoiceKey::Enter(index) => {
            app.modals.pop(Modal::Stop);
            return match STOP_CHOICES[index] {
                // A stop is already under way (an interrupt, a pending soft
                // stop, the idle quit or a restart): a soft stop adds
                // nothing and must not touch its state or send a request.
                StopChoice::SoftStop if app.run.stopping => Action::None,
                StopChoice::SoftStop => {
                    app.run.stopping = true;
                    // T20.6: the soft-stop buttons show while the stop is
                    // pending.
                    app.run.stop_buttons = Some(StopButtons::SoftStop);
                    app.status = Some(SOFT_STOP_PENDING.into());
                    Action::Quit
                }
                StopChoice::Interrupt => {
                    app.run.stopping = true;
                    // T20.6: no state buttons for an interrupt.
                    app.run.stop_buttons = None;
                    app.status = Some(
                        "Interrupting -- the current task is cancelled and the app keeps running."
                            .into(),
                    );
                    Action::Interrupt
                }
                StopChoice::Cancel => Action::None,
            };
        }
        ChoiceKey::Swallowed => {}
    }
    Action::None
}

/// The stop dialog's mouse handling (T59.1): a click on one of the bottom
/// line's buttons runs exactly that button's key through the dialog's key
/// path -- Enter confirms the selected choice and Esc closes with no
/// effect. A click on the title row's close button runs the dialog's Esc
/// key the same way, leaving the build unchanged (T66.1). A pointer move
/// over one of the dialog's three choice rows moves the selection
/// highlight there without confirming it, and a left click inside a
/// choice row runs that row's Enter key verbatim, so a click and Enter
/// on a row are indistinguishable (T148.1). A move or click inside the
/// dialog that misses every row -- the blank body padding below the
/// choices, the border, the title, the footer's non-button columns --
/// or lands outside it does nothing. Everything else is swallowed,
/// as before.
fn stop_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    let buttons = Modal::Stop.buttons(app);
    match choice_mouse(
        &mouse,
        app.stop.close.get(),
        app.stop.footer.get(),
        &buttons,
        app.stop.body.get(),
        STOP_CHOICES.len(),
    ) {
        ChoiceMouse::Key(code) => stop_key(app, bare(code)),
        // The move moves only the highlight, never the dispatch.
        ChoiceMouse::Hover(index) => {
            app.stop.selected = index;
            Action::None
        }
        // The click is the row's Enter key verbatim: it moves the
        // selection to the row, then runs the Enter dispatch, so a
        // click and Enter on the same row are indistinguishable.
        ChoiceMouse::Click(index) => {
            app.stop.selected = index;
            stop_key(app, bare(KeyCode::Enter))
        }
        ChoiceMouse::None => Action::None,
    }
}

/// The delete dialog's keys (T7.2): Up/Down move the selection, Enter on
/// Delete closes and re-checks the pending task before returning the remove
/// action, Enter on Cancel and Esc close with no effect, and everything else
/// is swallowed. Ctrl+C is handled before this runs.
fn delete_key(app: &mut App, key: KeyEvent) -> Action {
    match choice_key(
        key.code,
        false,
        DELETE_CHOICES.len(),
        &mut app.delete.selected,
    ) {
        ChoiceKey::Close => app.modals.pop(Modal::Delete),
        ChoiceKey::Enter(index) => {
            app.modals.pop(Modal::Delete);
            return match DELETE_CHOICES[index] {
                DeleteChoice::Delete => app.confirm_delete(),
                DeleteChoice::Cancel => Action::None,
            };
        }
        ChoiceKey::Swallowed => {}
    }
    Action::None
}

/// The delete dialog's mouse handling (T7.2), the stop dialog's: a footer
/// button or the close button runs its key through the dialog's key path, a
/// pointer move over a choice row moves the highlight, and a left click on a
/// row is that row's Enter. Everything else is swallowed.
fn delete_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    let buttons = Modal::Delete.buttons(app);
    match choice_mouse(
        &mouse,
        app.delete.close.get(),
        app.delete.footer.get(),
        &buttons,
        app.delete.body.get(),
        DELETE_CHOICES.len(),
    ) {
        ChoiceMouse::Key(code) => delete_key(app, bare(code)),
        ChoiceMouse::Hover(index) => {
            app.delete.selected = index;
            Action::None
        }
        ChoiceMouse::Click(index) => {
            app.delete.selected = index;
            delete_key(app, bare(KeyCode::Enter))
        }
        ChoiceMouse::None => Action::None,
    }
}

/// The m menu's keys: Up/Down -- j/k aliasing them, the theme picker's
/// convention -- move the selection, Enter runs the selected
/// entry -- exactly the action its direct key binding triggers -- Esc
/// closes with no effect, and everything else is swallowed. Ctrl+C is
/// handled before this runs (it detaches from anywhere). The Enter
/// entries are replacements, not stacks: the menu closes first, then
/// the target opens (see [`ModalStack`]).
fn menu_key(app: &mut App, key: KeyEvent) -> Action {
    let entries = menu_entries(app.run.phase == Phase::Running);
    match key.code {
        KeyCode::Esc => app.modals.pop(Modal::Menu),
        KeyCode::Up | KeyCode::Char('k') => {
            app.menu.selected = app.menu.selected.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.menu.selected = (app.menu.selected + 1).min(entries.len() - 1);
        }
        KeyCode::Enter => {
            app.modals.pop(Modal::Menu);
            return match entries[app.menu.selected.min(entries.len() - 1)] {
                MenuChoice::Settings => {
                    app.open_settings();
                    Action::None
                }
                MenuChoice::Theme => {
                    app.open_theme();
                    Action::None
                }
                MenuChoice::Detach => Action::Detach,
                MenuChoice::Quit => app.quit_action(),
                MenuChoice::Interactive => {
                    app.open_interactive();
                    Action::None
                }
                MenuChoice::StopBuild => {
                    app.open_stop();
                    Action::None
                }
            };
        }
        _ => {}
    }
    Action::None
}

/// The m menu's mouse handling (T59.1): a click on one of the bottom
/// line's buttons runs exactly that button's key through the menu's key
/// path -- Enter runs the selected entry and Esc closes with no effect.
/// A click on the title row's close button runs the menu's Esc key the
/// same way (T66.1). A left click inside a rendered entry row moves the
/// selection to that row and runs it -- exactly the `m` plus Enter
/// path (T137.1). The pointer moving onto a rendered entry moves only
/// the selection highlight there, without running it (T140.1), so a
/// click is exactly hover plus Enter; a move inside the modal but
/// outside every row -- or anywhere else -- leaves the selection
/// unchanged. A click on the status bar's m menu chip closes the
/// menu, the second half of the chip's toggle (T133.1). Everything else
/// -- the border, the title, the footer's non-button columns, the shell
/// behind the modal -- is swallowed, as before.
fn menu_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    if chip_clicked(&mouse, app.layout.menu_chip.get()) {
        app.modals.pop(Modal::Menu);
        return Action::None;
    }
    if close_clicked(&mouse, app.menu.close.get()) {
        return menu_key(app, bare(KeyCode::Esc));
    }
    let buttons = Modal::Menu.buttons(app);
    if let Some(code) = footer_button_code(&mouse, app.menu.footer.get(), &buttons) {
        return menu_key(app, bare(code));
    }
    let position = ratatui::layout::Position::new(mouse.column, mouse.row);
    let body = app.menu.body.get();
    let entries = menu_entries(app.run.phase == Phase::Running);
    let visible = entries.len().min(usize::from(body.height));
    let row = menu_row_at(position, body, visible);
    match mouse.kind {
        MouseEventKind::Moved => {
            // The pointer move moves only the highlight, never the
            // dispatch (T140.1): a move that misses every row -- the
            // border, the title, the footer, the shell behind the
            // modal, the running-only stop row's absent slot -- leaves
            // the selection alone.
            if let Some(index) = row {
                app.menu.selected = index;
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(index) = row {
                // The click is the row's Enter key verbatim: it moves the
                // highlight to the row, then runs the Enter dispatch -- so a
                // click and `m` plus Enter on the same row are
                // indistinguishable.
                app.menu.selected = index;
                return menu_key(app, bare(KeyCode::Enter));
            }
        }
        _ => {}
    }
    Action::None
}

/// The interactive picker's keys: Up/Down -- j/k aliasing them -- move the
/// selection over every row, disabled ones included, so the user can read why
/// one is disabled; Enter on an available provider closes the picker and
/// opens that provider's terminal, on a disabled one does nothing; Esc closes
/// with no effect; everything else is swallowed.
fn picker_key(app: &mut App, key: KeyEvent) -> Action {
    let last = app.interactive.providers.len().saturating_sub(1);
    match key.code {
        KeyCode::Esc => app.modals.pop(Modal::InteractivePicker),
        KeyCode::Up | KeyCode::Char('k') => {
            app.interactive.selected = app.interactive.selected.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.interactive.selected = (app.interactive.selected + 1).min(last);
        }
        KeyCode::Enter => {
            if let Some(&(kind, true)) = app.interactive.providers.get(app.interactive.selected) {
                app.modals.pop(Modal::InteractivePicker);
                app.open_terminal(kind);
            }
        }
        _ => {}
    }
    Action::None
}

/// The interactive picker's mouse handling, in the menu's order: the title
/// row's close button and the footer's buttons run their keys through the
/// picker's key path, the pointer moving onto a rendered row moves only the
/// highlight, and a left click on a row selects it and runs its Enter.
/// Everything else is swallowed.
fn picker_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    if close_clicked(&mouse, app.interactive.close.get()) {
        return picker_key(app, bare(KeyCode::Esc));
    }
    let buttons = Modal::InteractivePicker.buttons(app);
    if let Some(code) = footer_button_code(&mouse, app.interactive.footer.get(), &buttons) {
        return picker_key(app, bare(code));
    }
    let position = ratatui::layout::Position::new(mouse.column, mouse.row);
    let body = app.interactive.body.get();
    let visible = app
        .interactive
        .providers
        .len()
        .min(usize::from(body.height));
    let row = menu_row_at(position, body, visible);
    match mouse.kind {
        MouseEventKind::Moved => {
            if let Some(index) = row {
                app.interactive.selected = index;
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some(index) = row {
                app.interactive.selected = index;
                return picker_key(app, bare(KeyCode::Enter));
            }
        }
        _ => {}
    }
    Action::None
}

/// The dialog's key path (T154.2): App owns the modal chrome -- Esc
/// closes keeping the text, Ctrl+C detaches, the status line clears and
/// the goal column is forgotten on every key but Up/Down -- and the
/// editor (`DialogEditor`) owns the buffer, the cursor and their motion.
fn dialog_key(app: &mut App, key: KeyEvent, ctrl: bool) -> Action {
    if key.code == KeyCode::Esc {
        app.close_dialog();
        return Action::None;
    }
    if key.code == KeyCode::Char('c') && ctrl {
        return Action::Detach;
    }
    app.dialog.status = None;
    if !matches!(key.code, KeyCode::Up | KeyCode::Down) {
        app.dialog.editor.reset_goal();
    }
    match key.code {
        KeyCode::Char('s') if ctrl => return app.submit_dialog(),
        KeyCode::Char('u') if ctrl => app.dialog.editor.clear(),
        // Enter, with or without Shift, Ctrl or Alt, submits through the same
        // path as the Submit button and Ctrl+S: all go through `submit_dialog`,
        // and blank text is refused inline (for Ctrl+S inside `submit_dialog`;
        // T5.5 removed the scenario path Ctrl+S used to take). The add dialog
        // draws its confirm inactive then (T5.2). A command error keeps the
        // dialog open.
        KeyCode::Enter => {
            if app.dialog.editor.text().trim().is_empty() {
                app.dialog.status = Some(app.empty_input_message().into());
            } else {
                return app.submit_dialog();
            }
        }
        // Tab / Shift+Tab flip the add dialog's "Use agent to add" checkbox
        // (T5.1); the edit modal has no checkbox, so Tab stays a no-op
        // there.
        KeyCode::Tab | KeyCode::BackTab if app.dialog.kind == DialogKind::Add => {
            app.toggle_use_agent()
        }
        _ => app.dialog.editor.on_key(key, ctrl),
    }
    Action::None
}

/// The add-task dialog's mouse handling (T59.1): a click on one of the
/// bottom line's buttons runs exactly that button's key through the
/// dialog's key path -- Enter submits (with the empty-input refusal) and
/// Esc closes keeping the text. A click on the title row's close button
/// runs the dialog's Esc key the same way (T66.1). A click on the add
/// dialog's "Use agent to add" checkbox row toggles it (T5.1). Everything
/// else is swallowed, as before.
fn dialog_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    if close_clicked(&mouse, app.dialog.close.get()) {
        return dialog_key(app, bare(KeyCode::Esc), false);
    }
    if app.dialog.kind == DialogKind::Add && left_click_in(&mouse, app.dialog.agent_toggle.get()) {
        app.toggle_use_agent();
        return Action::None;
    }
    let buttons = Modal::Dialog.buttons(app);
    let code = footer_button_code(&mouse, app.dialog.footer.get(), &buttons);
    match code {
        Some(code) => dialog_key(app, bare(code), false),
        None => Action::None,
    }
}

/// The theme picker's keys (T43.1, T116.1): Up/Down and j/k move the
/// selection through the visible entries -- the group headers and the
/// expanded groups' rows, in list order -- and immediately live-preview
/// it when it lands on a row; a header takes only the highlight and
/// leaves the preview alone. The acting keys follow the selected entry:
/// on a header, Enter/Space toggle the fold and Left folds an expanded
/// one while Right unfolds a folded one (the settings overlay's header
/// rule, h/l aliasing the arrows); on a row, Enter keeps the previewed
/// theme and hands it to the driver for persistence. Esc restores the
/// theme the picker opened with and closes; everything else is swallowed.
fn theme_key(app: &mut App, key: KeyEvent, ctrl: bool) -> Action {
    // h/l alias Left/Right on the headers (the settings overlay's hjkl
    // convention); j/k are matched directly below.
    let code = match key.code {
        KeyCode::Char('h') if !ctrl => KeyCode::Left,
        KeyCode::Char('l') if !ctrl => KeyCode::Right,
        code => code,
    };
    match code {
        KeyCode::Esc => {
            app.theme_modal.preview = None;
            app.modals.pop(Modal::Theme);
        }
        KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1),
        KeyCode::Down | KeyCode::Char('j') => app.move_selection(1),
        code => match app.theme_modal.selected_entry() {
            Entry::Header(group) => {
                if header_fold(code, app.theme_modal.expanded[group]).is_some() {
                    app.theme_modal.toggle(group);
                }
            }
            // Enter on a theme row commits; every other key is swallowed.
            Entry::Row(_) if code == KeyCode::Enter && !ctrl => return app.commit_theme(),
            Entry::Row(_) => {}
        },
    }
    Action::None
}

/// The theme picker's mouse handling (T43.1, T116.1): the pointer moving
/// onto a visible entry moves the selection there and previews it when it
/// is a row -- a header takes only the highlight -- and a click on a row
/// previews and then commits, exactly like hovering plus Enter, while a
/// click on a header toggles its fold and commits nothing. A click on one
/// of the footer's buttons runs that button's key (T59.1), and a click on
/// the title row's close button runs the picker's Esc key -- the previewed
/// theme is dropped and the opening one restored (T66.1). Events outside
/// the visible entries and every other kind are swallowed, so nothing
/// underneath scrolls or focuses.
fn theme_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    if close_clicked(&mouse, app.theme_modal.close.get()) {
        return theme_key(app, bare(KeyCode::Esc), false);
    }
    let position = ratatui::layout::Position::new(mouse.column, mouse.row);
    let row = theme_row_at(
        position,
        app.theme_modal.area.get(),
        app.theme_modal.entries().len(),
    );
    match mouse.kind {
        MouseEventKind::Moved => {
            if let Some(row) = row {
                app.preview_entry(row);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            // The footer's buttons sit outside the body rows, so they are
            // checked first (T59.1).
            let buttons = Modal::Theme.buttons(app);
            if let Some(code) = footer_button_code(&mouse, app.theme_modal.footer.get(), &buttons) {
                return theme_key(app, bare(code), false);
            }
            if let Some(row) = row {
                match app.theme_modal.entries()[row] {
                    // A header click folds its group; it never commits.
                    Entry::Header(group) => app.theme_modal.toggle(group),
                    Entry::Row(_) => {
                        app.preview_entry(row);
                        return app.commit_theme();
                    }
                }
            }
        }
        _ => {}
    }
    Action::None
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeMap;

    use patok_config::SettingValue;
    use patok_core::event::{Phase, Snapshot};
    use patok_core::pipeline::PipelineState;

    /// Every modal, in no meaningful order; the stack test matrix iterates it.
    const ALL_MODALS: [Modal; 14] = [
        Modal::Overlay,
        Modal::Dialog,
        Modal::Menu,
        Modal::Stop,
        Modal::Delete,
        Modal::Confirm,
        Modal::ModelPicker,
        Modal::RoleDialog,
        Modal::ProfileName,
        Modal::ProfileDelete,
        Modal::Theme,
        Modal::InteractivePicker,
        Modal::Terminal,
        Modal::Reader,
    ];

    /// A minimal idle app, the pattern the other in-crate test modules use.
    fn app() -> App {
        App::new(
            Snapshot {
                project_dir: "/home/user/demo".into(),
                phase: Phase::Startup,
                tasks: vec![],
                current_task: None,
                planning: false,
                discovering: false,
                provider: "claude".into(),
                model: String::new(),
                settings: BTreeMap::new(),
                overrides: Default::default(),
                profiles: vec![],
                profile: None,
                pipeline: PipelineState::today(),
                model_catalog: Vec::new(),
                soft_stop_pending: false,
                recent: vec![],
            },
            "0.1.0".into(),
        )
    }

    fn press(app: &mut App, code: KeyCode) -> Action {
        app.on_key(bare(code))
    }

    fn shift(app: &mut App, c: char) -> Action {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT))
    }

    /// Types Shift+h, e, l, l, o with the capital as the terminal reports it:
    /// the base key or the already-shifted char, plus SHIFT.
    fn type_hello(app: &mut App, upper: bool) {
        shift(app, if upper { 'H' } else { 'h' });
        for c in ['e', 'l', 'l', 'o'] {
            press(app, KeyCode::Char(c));
        }
    }

    #[test]
    fn shift_letters_type_capitals_in_the_add_and_edit_dialogs() {
        for upper in [false, true] {
            for kind in [crate::app::DialogKind::Add, crate::app::DialogKind::Edit] {
                let mut app = app();
                match kind {
                    crate::app::DialogKind::Add => {
                        app.open_dialog();
                    }
                    crate::app::DialogKind::Edit => {
                        app.run.tasks = patok_core::task::parse("- [ ] T1.1: x\n");
                        app.edit_selected_task();
                        app.dialog.editor.clear();
                    }
                }
                assert_eq!(app.modals.top(), Some(Modal::Dialog));
                assert_eq!(app.dialog.kind, kind);
                type_hello(&mut app, upper);
                assert_eq!(app.dialog.editor.text(), "Hello");
            }
        }
    }

    #[test]
    fn tab_toggles_the_checkbox_in_the_add_dialog_only() {
        for kind in [DialogKind::Add, DialogKind::Edit] {
            let mut app = app();
            match kind {
                DialogKind::Add => {
                    app.open_dialog();
                }
                DialogKind::Edit => {
                    app.run.tasks = patok_core::task::parse("- [ ] T1.1: x\n");
                    app.edit_selected_task();
                }
            }
            let text = app.dialog.editor.text().to_string();
            let expect = kind == DialogKind::Add;
            press(&mut app, KeyCode::Tab);
            assert_eq!(app.dialog.use_agent, expect, "{kind:?}");
            press(&mut app, KeyCode::BackTab);
            assert!(!app.dialog.use_agent, "{kind:?}");
            assert_eq!(app.dialog.editor.text(), text);
        }
    }

    /// Opens the add dialog on a fresh app.
    fn dialog_app() -> App {
        let mut app = app();
        app.open_dialog();
        assert_eq!(app.modals.top(), Some(Modal::Dialog));
        app
    }

    fn modified_enters() -> [KeyEvent; 3] {
        [
            KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        ]
    }

    #[test]
    fn modified_enter_submits_like_plain_enter_in_the_add_dialog() {
        for k in modified_enters() {
            let mut app = dialog_app();
            press(&mut app, KeyCode::Char('a'));
            let got = app.on_key(k);
            let mut expected_app = dialog_app();
            press(&mut expected_app, KeyCode::Char('a'));
            assert_eq!(got, expected_app.submit_dialog(), "{k:?}");
            assert_ne!(got, Action::None, "{k:?}");
            assert!(!format!("{got:?}").contains('\n'), "{k:?}");
        }
    }

    #[test]
    fn modified_enter_on_empty_input_shows_the_refusal() {
        for k in modified_enters() {
            let mut app = dialog_app();
            assert_eq!(app.on_key(k), Action::None, "{k:?}");
            assert_eq!(app.modals.top(), Some(Modal::Dialog), "{k:?}");
            assert_eq!(
                app.dialog.status,
                Some(app.empty_input_message().into()),
                "{k:?}"
            );
        }
    }

    #[test]
    fn ctrl_j_is_a_no_op_in_the_add_dialog() {
        let keys = [
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('\n'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('\n'), KeyModifiers::CONTROL),
        ];
        for cj in keys {
            let mut app = dialog_app();
            press(&mut app, KeyCode::Char('a'));
            assert_eq!(app.on_key(cj), Action::None, "{cj:?}");
            press(&mut app, KeyCode::Char('b'));
            assert_eq!(app.modals.top(), Some(Modal::Dialog), "{cj:?}");
            assert_eq!(app.dialog.editor.text(), "ab", "{cj:?}");
            assert_eq!(app.dialog.status, None, "{cj:?}");
        }
    }

    #[test]
    fn plain_enter_still_submits_and_refuses_empty_input() {
        let mut app = dialog_app();
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Dialog));
        assert_eq!(app.dialog.status, Some(app.empty_input_message().into()));

        let mut app = dialog_app();
        press(&mut app, KeyCode::Char('x'));
        let got = press(&mut app, KeyCode::Enter);
        let mut expected_app = dialog_app();
        press(&mut expected_app, KeyCode::Char('x'));
        assert_eq!(got, expected_app.submit_dialog());
        assert_ne!(got, Action::None);
    }

    #[test]
    fn shift_on_an_already_shifted_char_inserts_it_unchanged() {
        let mut app = app();
        app.open_dialog();
        for c in ['A', '!', ':'] {
            shift(&mut app, c);
        }
        assert_eq!(app.dialog.editor.text(), "A!:");
    }

    #[test]
    fn shift_a_types_a_capital_in_the_settings_editor() {
        let mut app = app();
        app.open_settings();
        app.overlay.editor = Some(crate::overlay::Editor {
            field: "auto_push_remote",
            kind: crate::overlay::FieldKind::Text,
            buffer: String::new(),
        });
        shift(&mut app, 'a');
        shift(&mut app, '!');
        let editor = app.overlay.editor.as_ref().expect("editor stays open");
        assert_eq!(editor.buffer, "A!");
    }

    /// The one legitimate combination stacks in the right order through the
    /// real flow: a dirty overlay's Esc opens the confirm above it, its
    /// cancel returns to the overlay, and closing the overlay dismisses the
    /// confirm stacked on it.
    #[test]
    fn the_confirm_stacks_over_the_overlay_in_that_order() {
        let mut app = app();
        app.open_settings();
        app.overlay
            .drafts
            .insert("builder_model".into(), SettingValue::Str("opus".into()));
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Confirm));
        assert_eq!(
            app.open_modals(),
            vec![Modal::Overlay, Modal::Confirm],
            "the confirm sits above the overlay, the render order's top layer"
        );
        // Esc on the confirm cancels: back to the overlay, drafts intact.
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert_eq!(app.open_modals(), vec![Modal::Overlay]);
        assert!(app.overlay.dirty());
        // Closing the overlay through its Discard choice dismisses the
        // confirm stacked on it too: the whole stack goes empty.
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::None);
        assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::CloseSettings);
        assert!(app.modals.is_empty());
    }

    /// Every other pair is refused: the matrix over all first/second
    /// combinations, with the overlay's confirm, role dialog, model picker and
    /// two profile dialogs (over the overlay) and the model picker over the
    /// role dialog the only stacks.
    #[test]
    fn every_other_pair_is_a_refused_no_op() {
        for first in ALL_MODALS {
            // The confirm, the role dialog, the model picker and the two
            // profile dialogs are not modals of their own: they never open on
            // an empty stack.
            let mut stack = ModalStack::new();
            if matches!(
                first,
                Modal::Confirm
                    | Modal::ModelPicker
                    | Modal::RoleDialog
                    | Modal::ProfileName
                    | Modal::ProfileDelete
            ) {
                assert!(!stack.push(first), "{first:?} never opens alone");
                continue;
            }
            assert!(
                stack.push(first),
                "the first modal opens on the empty stack"
            );
            for second in ALL_MODALS {
                let legitimate = matches!(
                    (first, second),
                    (
                        Modal::Overlay,
                        Modal::Confirm
                            | Modal::ModelPicker
                            | Modal::RoleDialog
                            | Modal::ProfileName
                            | Modal::ProfileDelete
                    ) | (Modal::RoleDialog, Modal::ModelPicker)
                );
                if legitimate {
                    assert!(stack.push(second), "a legitimate pair");
                    assert_eq!(stack.top(), Some(second));
                    assert_eq!(stack.iter().collect::<Vec<_>>(), vec![first, second]);
                    stack.pop(second);
                    continue;
                }
                assert!(
                    !stack.push(second),
                    "{first:?} then {second:?} must not stack"
                );
                assert_eq!(stack.top(), Some(first), "{first:?} stays alone");
                assert_eq!(stack.iter().collect::<Vec<_>>(), vec![first]);
            }
        }
    }

    /// A refused open is a no-op: none of the refused modal's state is
    /// touched, so a refused reopen keeps the first open modal exactly as
    /// it was.
    #[test]
    fn a_refused_open_leaves_the_state_untouched() {
        let mut app = app();
        app.open_theme();
        app.theme_modal.selected = 3;
        let before = (
            app.theme_modal.selected,
            app.theme_modal.expanded,
            app.status.clone(),
        );
        // Every other opener is refused while the theme picker is open,
        // and none of them touches their own state.
        app.open_theme();
        app.open_menu();
        app.open_stop();
        app.open_delete("T1.1".into());
        app.open_settings();
        assert!(app.delete.id.is_empty(), "the refused delete keeps its id");
        assert_eq!(
            before,
            (
                app.theme_modal.selected,
                app.theme_modal.expanded,
                app.status.clone()
            ),
            "the picker's state and the status line are untouched"
        );
        // The row comes from a throwaway app whose overlay is open (sections
        // expand on open).
        let mut other = self::app();
        other.open_settings();
        assert_eq!(app.open_model_picker(2, 0, "claude", "opus"), Action::None);
        assert_eq!(app.open_modals(), vec![Modal::Theme]);
        assert!(app.model_picker.is_none());
        assert!(app.overlay.drafts.is_empty());
        assert_eq!(app.menu.selected, 0);
    }

    /// The role dialog stacks over the overlay from Enter on a role row, and
    /// the model picker stacks over the role dialog from Enter on an agent
    /// row; each Esc returns to the modal beneath, drafts kept.
    #[test]
    fn the_role_dialog_and_the_model_picker_stack_over_the_overlay_in_that_order() {
        let mut app = App::new(
            Snapshot {
                project_dir: "/home/user/demo".into(),
                phase: Phase::Startup,
                tasks: vec![],
                current_task: None,
                planning: false,
                discovering: false,
                provider: "claude".into(),
                model: String::new(),
                settings: [
                    (
                        "builder_provider".to_owned(),
                        SettingValue::Str("claude".into()),
                    ),
                    ("builder_model".to_owned(), SettingValue::Str("opus".into())),
                ]
                .into_iter()
                .collect(),
                overrides: Default::default(),
                profiles: vec![],
                profile: None,
                pipeline: PipelineState::today(),
                model_catalog: Vec::new(),
                soft_stop_pending: false,
                recent: vec![],
            },
            "0.1.0".into(),
        );
        app.open_settings();
        while !matches!(app.overlay.focused(), Entry::Row(row) if row.key == "builder_provider") {
            assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        }
        // Enter on the role row opens the dialog.
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert_eq!(app.open_modals(), vec![Modal::Overlay, Modal::RoleDialog]);
        // Enter on agent 1 (claude selects models) opens the picker over it.
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Action::DiscoverModels("claude".into())
        );
        assert_eq!(
            app.open_modals(),
            vec![Modal::Overlay, Modal::RoleDialog, Modal::ModelPicker]
        );
        // Esc returns to the dialog, then to the overlay, drafts kept.
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert_eq!(app.open_modals(), vec![Modal::Overlay, Modal::RoleDialog]);
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert_eq!(app.open_modals(), vec![Modal::Overlay]);
        assert!(app.overlay.drafts.is_empty());
    }

    /// The interactive picker obeys the same rule: opened over another modal
    /// it is refused and computes nothing.
    #[test]
    fn a_refused_interactive_open_leaves_the_picker_empty() {
        let mut app = app();
        app.open_theme();
        app.open_interactive();
        assert_eq!(app.open_modals(), vec![Modal::Theme]);
        assert!(app.interactive.providers.is_empty());
    }

    /// Popping the overlay also removes the confirm above it, the stack's
    /// twin of the old `close` clearing both flags.
    #[test]
    fn popping_the_overlay_removes_the_confirm_above_it() {
        let mut stack = ModalStack::new();
        stack.push(Modal::Overlay);
        stack.push(Modal::Confirm);
        stack.pop(Modal::Overlay);
        assert!(stack.is_empty());
        // A pop of a modal not on the stack is a no-op.
        stack.pop(Modal::Overlay);
        assert!(stack.is_empty());
    }
}
