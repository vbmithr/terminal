//! Who gets a key press.
//!
//! Keys are wanted by several parties at once: a binding being captured in Settings, the palette,
//! a text field, the command line (whose Tab cycles the dropdown), the app's hotkeys, and the focused
//! chart. Deciding between them used to be spread over conditions in the window code, and every
//! new key meant another case in it. This module is that decision and nothing else: given what has
//! the keyboard ([`Context`]) and a press ([`Press`]), it says what the press does. It touches no
//! window, so the whole table is tested with plain values.
//!
//! # Living with egui's own keyboard navigation
//!
//! egui keeps one "focused widget" and moves it with keys, for forms and accessibility. It does so
//! at the very start of each frame, before the app's code runs, and only for keys pressed alone:
//!
//! | Key (no Ctrl, Alt or Cmd) | What egui does with it |
//! |---|---|
//! | Tab, Shift+Tab | moves the focus to the next or previous widget |
//! | Arrow keys | moves the focus to the nearest widget in that direction |
//! | Escape | drops the focus |
//!
//! unless the focused widget claims the key (a text field claims the arrows, and Tab when asked to
//! lock focus). There is no switch to turn this off. The terms of the peace:
//!
//! 1. **Navigation of our own uses chords.** Anything with Ctrl, Alt or Cmd is invisible to egui's
//!    navigation, so Ctrl+PageUp/PageDown, Ctrl+Alt+Arrows and Alt+Left/Right never clash with it.
//! 2. **A plain key we want is taken before egui sees it,** through eframe's `raw_input_hook`
//!    ([`take_tab_presses`]), and only when no text field is being edited: in a form Tab stays
//!    the form's, and in the command line with text it completes. Today Tab is the one such key.
//! 3. **Nothing in the app depends on egui's idea of focus** except through [`Focus`]: a widget
//!    egui walked onto that is no text field counts as nothing, and gives the keyboard back.
//! 4. **Escape and the arrows are egui's whenever a widget holds the focus;** the app uses them
//!    (clearing a stray command line, panning a chart) only when none does.
//!
//! A new plain key is a new clause here, with a row in the tests below; a new chord needs none.
//!
//! A frame asks twice. [`route_action`] first, for every press: is it a hotkey that runs, or the
//! palette's toggle? Then, once any typed text has been taken in, [`route_plain`]: does it clear a
//! stray command line, or drive the focused chart?

use egui::{Key, Modifiers};

use crate::prefs::{Action, Keymap};

/// Who has the keyboard this frame. At most one of these is true, in this order of precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keyboard {
    /// Settings is waiting for the next key to bind it. Nothing else sees keys.
    Capturing,
    /// The palette is open and owns the keys (but its own toggle).
    Palette,
    /// Another text widget has the focus (a Settings field, a tab being renamed).
    Field,
    /// The command line has the focus: it is being typed into.
    CommandLine,
    /// Nothing is being typed into: the panes and the app have the keys.
    Panes,
}

/// What the router needs to know besides the press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Context {
    pub keyboard: Keyboard,
    /// The command line holds text, focused or not.
    pub cmd_has_text: bool,
    /// The focused pane is a chart.
    pub chart_focused: bool,
}

/// A key and the modifiers held with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Press {
    pub key: Key,
    pub mods: Modifiers,
}

/// What a press does as a hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionRoute {
    /// It is no hotkey here. It belongs to whoever has the keyboard, or to [`route_plain`].
    None,
    /// The palette's own key, which works from anywhere (a text field included).
    TogglePalette,
    /// Run `action`. `types_text` when the key is also a letter, so the text it would have typed
    /// is to be swallowed.
    Run { action: Action, types_text: bool },
}

/// What a press does when it is no hotkey.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Plain {
    None,
    /// Escape, with text left in a command line nobody is typing into.
    ClearCommandLine,
    /// A key of the focused chart.
    Chart(ChartKey),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChartKey {
    Cancel,
    DeleteSelected,
    Pan(f64),
    Zoom(f64),
}

/// Take the Tab and Shift+Tab key events out of `events`, and say which were presses. egui uses Tab
/// for its own widget navigation, at the very start of a frame and before the app sees the key; left
/// to it, Tab moves the keyboard into whatever widget comes first (a search box in a pane), and from
/// then on every Tab walks widgets and never reaches the app. The app owns Tab (it moves between
/// panes), so it takes the events first. A chord with Ctrl, Alt or Cmd is not Tab's.
pub fn take_tab_presses(events: &mut Vec<egui::Event>) -> Vec<Press> {
    let mut presses = Vec::new();
    events.retain(|e| match e {
        egui::Event::Key { key: Key::Tab, pressed, repeat, modifiers, .. }
            if !(modifiers.command || modifiers.ctrl || modifiers.alt) =>
        {
            if *pressed && !*repeat {
                presses.push(Press { key: Key::Tab, mods: *modifiers });
            }
            false
        }
        _ => true,
    });
    presses
}

/// What holds the keyboard, as far as Tab is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// Nothing, or a widget that is not a text field: Tab is the app's.
    Nothing,
    /// The command line, empty: Tab is the app's (it moves between panes).
    CommandLineEmpty,
    /// The command line with text: Tab cycles its dropdown. Left to the line.
    CommandLineText,
    /// Another text field: Tab is the field's, as in any form.
    TextField,
}

impl Focus {
    /// Whether the app takes Tab from egui.
    pub fn app_owns_tab(self) -> bool {
        matches!(self, Focus::Nothing | Focus::CommandLineEmpty)
    }
}

/// Keys that also produce text (a bare or shifted letter, digit or symbol).
pub fn types_text(key: Key) -> bool {
    let n = key.name();
    n.len() == 1 || matches!(key, Key::Space | Key::Minus | Key::Plus | Key::Equals | Key::Period | Key::Comma)
}

/// Whether the press is a hotkey that runs. `applies` says whether an action makes sense now
/// (a chart tool needs a chart; the perp switch needs a perp to switch to).
pub fn route_action(p: Press, cx: &Context, keymap: &Keymap, applies: impl Fn(Action) -> bool) -> ActionRoute {
    if cx.keyboard == Keyboard::Capturing {
        return ActionRoute::None;
    }
    let action = keymap.action_for(p.key, p.mods);
    // The palette opens and closes from anywhere, even from a text field.
    if action == Some(Action::CommandPalette) {
        return ActionRoute::TogglePalette;
    }
    if matches!(cx.keyboard, Keyboard::Palette | Keyboard::Field) {
        return ActionRoute::None;
    }
    let Some(action) = action else { return ActionRoute::None };
    let chorded = p.mods.command || p.mods.ctrl || p.mods.alt;
    let letter = !chorded && types_text(p.key);
    let in_command_line = cx.keyboard == Keyboard::CommandLine;
    if action == Action::ChangeSecurity && applies(action) {
        return ActionRoute::Run { action, types_text: letter };
    }
    // A plain key while text is being typed is the text's: Tab cycles the dropdown, the letters spell. Text
    // left in a line nobody is typing into holds back only a key that would type something, not
    // Tab or an F-key.
    if !chorded && cx.cmd_has_text && (in_command_line || letter) {
        return ActionRoute::None;
    }
    // Ordinary letter bindings stay out of the command line.
    if letter && in_command_line {
        return ActionRoute::None;
    }
    if !applies(action) {
        return ActionRoute::None;
    }
    ActionRoute::Run { action, types_text: letter }
}

/// What a press that no hotkey took does: clear a stray command line, or drive the focused chart.
pub fn route_plain(p: Press, cx: &Context) -> Plain {
    if matches!(cx.keyboard, Keyboard::Capturing | Keyboard::Palette | Keyboard::Field) {
        return Plain::None;
    }
    let is = |mods: Modifiers, key: Key| p.key == key && p.mods.matches_logically(mods);
    // Escape clears text left in a command line that is not focused, as it does in a focused one.
    if cx.keyboard != Keyboard::CommandLine && cx.cmd_has_text && is(Modifiers::NONE, Key::Escape) {
        return Plain::ClearCommandLine;
    }
    // Typing (or text left) in the command line: the chart keys are not for the chart.
    if cx.cmd_has_text || !cx.chart_focused {
        return Plain::None;
    }
    let plain = |key| is(Modifiers::NONE, key);
    if plain(Key::Escape) {
        Plain::Chart(ChartKey::Cancel)
    } else if plain(Key::Delete) || plain(Key::Backspace) {
        Plain::Chart(ChartKey::DeleteSelected)
    } else if plain(Key::ArrowLeft) {
        Plain::Chart(ChartKey::Pan(-5.0))
    } else if plain(Key::ArrowRight) {
        Plain::Chart(ChartKey::Pan(5.0))
    } else if is(Modifiers::COMMAND, Key::ArrowUp) || plain(Key::Plus) || plain(Key::Equals) {
        Plain::Chart(ChartKey::Zoom(1.25))
    } else if is(Modifiers::COMMAND, Key::ArrowDown) || plain(Key::Minus) {
        Plain::Chart(ChartKey::Zoom(0.8))
    } else {
        Plain::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Keyboard::{CommandLine, Field, Palette, Panes};

    const NO: Modifiers = Modifiers::NONE;

    fn press(key: Key, mods: Modifiers) -> Press {
        Press { key, mods }
    }

    fn cx(keyboard: Keyboard, cmd_has_text: bool, chart_focused: bool) -> Context {
        Context { keyboard, cmd_has_text, chart_focused }
    }

    fn action(p: Press, cx: Context) -> ActionRoute {
        route_action(p, &cx, &Keymap::default(), |_| true)
    }

    fn run(action: Action) -> ActionRoute {
        ActionRoute::Run { action, types_text: false }
    }

    /// Every row: who has the keyboard, what the line holds, the key, and what it does.
    #[test]
    fn tab_in_every_mode() {
        let tab = press(Key::Tab, NO);
        // Nothing is typed into: Tab moves between panes, with or without stray text.
        assert_eq!(action(tab, cx(Panes, false, false)), run(Action::NextPane));
        assert_eq!(action(tab, cx(Panes, true, false)), run(Action::NextPane), "stray text does not hold it back");
        // The command line is being typed into: Tab is the text's (it cycles the dropdown).
        assert_eq!(action(tab, cx(CommandLine, true, false)), ActionRoute::None);
        // The command line is focused and empty: Tab still moves between panes.
        assert_eq!(action(tab, cx(CommandLine, false, false)), run(Action::NextPane));
        // Another text field, the palette, a capture: not a pane move.
        assert_eq!(action(tab, cx(Field, false, false)), ActionRoute::None);
        assert_eq!(action(tab, cx(Palette, false, false)), ActionRoute::None);
        assert_eq!(action(tab, cx(Keyboard::Capturing, false, false)), ActionRoute::None);
        assert_eq!(action(press(Key::Tab, Modifiers::SHIFT), cx(Panes, false, false)), run(Action::PrevPane));
    }

    #[test]
    fn chorded_hotkeys_work_while_typing() {
        // A chord is never text: it works with text in the line, focused or not.
        let alt_left = press(Key::ArrowLeft, Modifiers::ALT);
        for keyboard in [Panes, CommandLine] {
            for has_text in [false, true] {
                assert_eq!(
                    action(alt_left, cx(keyboard, has_text, false)),
                    run(Action::SymbolBack),
                    "{keyboard:?} {has_text}"
                );
            }
        }
        // But not in a text field or the palette.
        assert_eq!(action(alt_left, cx(Field, false, false)), ActionRoute::None);
        assert_eq!(action(alt_left, cx(Palette, false, false)), ActionRoute::None);
    }

    #[test]
    fn the_palette_key_works_from_anywhere_but_a_capture() {
        let palette = press(Key::K, Modifiers::COMMAND);
        for keyboard in [Panes, CommandLine, Field, Palette] {
            assert_eq!(action(palette, cx(keyboard, true, true)), ActionRoute::TogglePalette, "{keyboard:?}");
        }
        assert_eq!(action(palette, cx(Keyboard::Capturing, false, false)), ActionRoute::None);
    }

    #[test]
    fn a_letter_binding_is_never_typed_over() {
        // Shift+P switches to a perp only when nothing is being typed.
        let shift_p = press(Key::P, Modifiers::SHIFT);
        assert_eq!(
            action(shift_p, cx(Panes, false, false)),
            ActionRoute::Run { action: Action::TogglePerp, types_text: true }
        );
        assert_eq!(action(shift_p, cx(CommandLine, false, false)), ActionRoute::None, "the line is being typed into");
        assert_eq!(action(shift_p, cx(Panes, true, false)), ActionRoute::None, "text is there: this is another letter");
    }

    #[test]
    fn an_action_that_does_not_apply_is_not_run() {
        let keymap = Keymap::default();
        let p = press(Key::T, Modifiers::ALT);
        let chart = cx(Panes, false, true);
        assert_eq!(route_action(p, &chart, &keymap, |_| true), run(Action::DrawTrendline));
        assert_eq!(route_action(p, &chart, &keymap, |a| a != Action::DrawTrendline), ActionRoute::None);
    }

    #[test]
    fn a_key_with_no_binding_is_no_hotkey() {
        assert_eq!(action(press(Key::Q, NO), cx(Panes, false, false)), ActionRoute::None);
    }

    #[test]
    fn escape_clears_stray_text_only_when_the_line_is_not_focused() {
        let esc = press(Key::Escape, NO);
        assert_eq!(route_plain(esc, &cx(Panes, true, false)), Plain::ClearCommandLine);
        // A focused line handles Escape itself.
        assert_eq!(route_plain(esc, &cx(CommandLine, true, false)), Plain::None);
        // With nothing to clear, Escape is the chart's.
        assert_eq!(route_plain(esc, &cx(Panes, false, true)), Plain::Chart(ChartKey::Cancel));
        assert_eq!(route_plain(esc, &cx(Panes, false, false)), Plain::None);
    }

    #[test]
    fn chart_keys_need_a_chart_and_a_quiet_command_line() {
        let chart = cx(Panes, false, true);
        assert_eq!(route_plain(press(Key::ArrowLeft, NO), &chart), Plain::Chart(ChartKey::Pan(-5.0)));
        assert_eq!(route_plain(press(Key::ArrowRight, NO), &chart), Plain::Chart(ChartKey::Pan(5.0)));
        assert_eq!(route_plain(press(Key::Delete, NO), &chart), Plain::Chart(ChartKey::DeleteSelected));
        assert_eq!(route_plain(press(Key::Backspace, NO), &chart), Plain::Chart(ChartKey::DeleteSelected));
        assert_eq!(route_plain(press(Key::Plus, NO), &chart), Plain::Chart(ChartKey::Zoom(1.25)));
        assert_eq!(route_plain(press(Key::Equals, NO), &chart), Plain::Chart(ChartKey::Zoom(1.25)));
        assert_eq!(route_plain(press(Key::ArrowUp, Modifiers::COMMAND), &chart), Plain::Chart(ChartKey::Zoom(1.25)));
        assert_eq!(route_plain(press(Key::Minus, NO), &chart), Plain::Chart(ChartKey::Zoom(0.8)));
        assert_eq!(route_plain(press(Key::ArrowDown, Modifiers::COMMAND), &chart), Plain::Chart(ChartKey::Zoom(0.8)));
        // A focused but empty command line leaves the arrows to the chart, as it always did.
        assert_eq!(
            route_plain(press(Key::ArrowLeft, NO), &cx(CommandLine, false, true)),
            Plain::Chart(ChartKey::Pan(-5.0))
        );
        // Not with text in the line, not without a chart, not in another field or the palette.
        assert_eq!(route_plain(press(Key::ArrowLeft, NO), &cx(Panes, true, true)), Plain::None);
        assert_eq!(route_plain(press(Key::ArrowLeft, NO), &cx(Panes, false, false)), Plain::None);
        assert_eq!(route_plain(press(Key::ArrowLeft, NO), &cx(Field, false, true)), Plain::None);
        assert_eq!(route_plain(press(Key::ArrowLeft, NO), &cx(Palette, false, true)), Plain::None);
        assert_eq!(route_plain(press(Key::ArrowLeft, NO), &cx(Keyboard::Capturing, false, true)), Plain::None);
        // An unrelated key does nothing.
        assert_eq!(route_plain(press(Key::A, NO), &chart), Plain::None);
    }

    fn key_event(key: Key, pressed: bool, repeat: bool, mods: Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: Some(key), pressed, repeat, modifiers: mods }
    }

    #[test]
    fn the_app_takes_tab_out_of_the_events_before_egui_navigates_with_it() {
        let mut events = vec![
            key_event(Key::A, true, false, NO),
            key_event(Key::Tab, true, false, NO),
            key_event(Key::Tab, false, false, NO),
            key_event(Key::Tab, true, false, Modifiers::SHIFT),
            key_event(Key::Tab, true, true, NO),
            key_event(Key::Tab, true, false, Modifiers::ALT),
            key_event(Key::Tab, true, false, Modifiers::COMMAND),
            egui::Event::Text("x".into()),
        ];
        let taken = take_tab_presses(&mut events);
        assert_eq!(
            taken,
            vec![press(Key::Tab, NO), press(Key::Tab, Modifiers::SHIFT)],
            "the presses, not the releases or repeats"
        );
        // Every plain Tab event is gone; a chorded Tab (Ctrl or Alt) is not Tab's and stays, as do other keys.
        let tabs_left: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                egui::Event::Key { key: Key::Tab, modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .collect();
        assert_eq!(tabs_left, vec![Modifiers::ALT, Modifiers::COMMAND]);
        assert_eq!(events.len(), 4, "the A, the Text and the two chorded Tabs");
    }

    #[test]
    fn the_app_owns_tab_unless_a_text_field_is_being_edited() {
        assert!(Focus::Nothing.app_owns_tab());
        assert!(Focus::CommandLineEmpty.app_owns_tab());
        assert!(!Focus::CommandLineText.app_owns_tab(), "Tab is the line's dropdown");
        assert!(!Focus::TextField.app_owns_tab(), "Tab moves between the fields of a form");
    }

    #[test]
    fn which_keys_type_text() {
        for key in [Key::A, Key::Z, Key::Num5, Key::Space, Key::Minus, Key::Comma] {
            assert!(types_text(key), "{key:?}");
        }
        for key in [Key::Tab, Key::Enter, Key::Escape, Key::ArrowLeft, Key::F1, Key::PageDown] {
            assert!(!types_text(key), "{key:?}");
        }
    }
}
