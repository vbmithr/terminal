//! Picking a row of the command line's dropdown with the pointer.
//!
//! egui takes the keyboard focus from a text field when a click lands elsewhere, in the very
//! frame the click completes, and the dropdown is drawn only while the field has focus. So in
//! the frame of the release the rows are not drawn, and no row ever sees the click. The picks are decided
//! here instead, from the rows drawn on an earlier frame and from the press and the release,
//! whatever the focus.

use egui::{Pos2, Rect};

#[derive(Default)]
pub(super) struct DropdownPick {
    /// The rows drawn on the latest frame that drew them: where each is, and the key it loads.
    rows: Vec<(Rect, String)>,
    /// The row a press landed on, until the button is released.
    pressed_on: Option<String>,
}

impl DropdownPick {
    /// The rows drawn this frame, replacing the previous frame's.
    pub fn set_rows(&mut self, rows: Vec<(Rect, String)>) {
        self.rows = rows;
    }

    /// Whether a press on a row has not been released yet: the list stays drawn meanwhile.
    pub fn held(&self) -> bool {
        self.pressed_on.is_some()
    }

    /// Forget the rows when nothing draws them any more, unless a press on one is still held.
    pub fn clear_if_idle(&mut self) {
        if self.pressed_on.is_none() {
            self.rows.clear();
        }
    }

    fn row_at(&self, pos: Pos2) -> Option<&str> {
        self.rows.iter().find(|(rect, _)| rect.contains(pos)).map(|(_, key)| key.as_str())
    }

    /// One frame of the primary button. A pick is a press and a release on the same row; it
    /// returns that row's key. A press elsewhere, or a release off the row, picks nothing.
    pub fn update(&mut self, pressed: bool, released: bool, pos: Option<Pos2>) -> Option<String> {
        if pressed {
            self.pressed_on = pos.and_then(|p| self.row_at(p)).map(str::to_string);
        }
        if released {
            let down = self.pressed_on.take()?;
            if pos.and_then(|p| self.row_at(p)) == Some(down.as_str()) {
                self.rows.clear();
                return Some(down);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Id, Modifiers, PointerButton, RawInput, vec2};

    fn rows() -> DropdownPick {
        let row = |y: f32, key: &str| (Rect::from_min_size(Pos2::new(10.0, y), vec2(200.0, 26.0)), key.to_string());
        let mut d = DropdownPick::default();
        d.set_rows(vec![row(100.0, "DOGEUSD Curncy"), row(126.0, "ETHUSD Curncy")]);
        d
    }

    #[test]
    fn a_press_and_a_release_on_a_row_pick_it() {
        let mut d = rows();
        let on = Some(Pos2::new(50.0, 110.0));
        assert_eq!(d.update(true, false, on), None, "a press alone picks nothing");
        assert!(d.held(), "the list stays up while the button is down");
        assert_eq!(d.update(false, true, on).as_deref(), Some("DOGEUSD Curncy"));
        assert!(!d.held());
        assert_eq!(d.update(false, true, on), None, "a pick is made once");
    }

    #[test]
    fn a_quick_click_in_one_frame_picks_the_row() {
        let mut d = rows();
        assert_eq!(d.update(true, true, Some(Pos2::new(50.0, 130.0))).as_deref(), Some("ETHUSD Curncy"));
    }

    #[test]
    fn a_press_on_one_row_and_a_release_on_another_picks_nothing() {
        let mut d = rows();
        d.update(true, false, Some(Pos2::new(50.0, 110.0)));
        assert_eq!(d.update(false, true, Some(Pos2::new(50.0, 130.0))), None);
        assert!(!d.held());
    }

    #[test]
    fn a_press_outside_the_rows_picks_nothing() {
        let mut d = rows();
        assert_eq!(d.update(true, false, Some(Pos2::new(500.0, 10.0))), None);
        assert!(!d.held());
        assert_eq!(d.update(false, true, Some(Pos2::new(50.0, 110.0))), None, "a release alone picks nothing");
        assert_eq!(d.update(true, false, None), None);
    }

    #[test]
    fn rows_are_kept_while_a_press_is_held_and_forgotten_otherwise() {
        let mut d = rows();
        d.clear_if_idle();
        assert_eq!(d.update(true, true, Some(Pos2::new(50.0, 110.0))), None, "the rows are gone");
        let mut d = rows();
        d.update(true, false, Some(Pos2::new(50.0, 110.0)));
        d.clear_if_idle();
        assert_eq!(d.update(false, true, Some(Pos2::new(50.0, 110.0))).as_deref(), Some("DOGEUSD Curncy"));
    }

    /// Click a dropdown row the way the command line draws it: a text field with focus, rows
    /// drawn only while it has focus, a press on a row, the button held, then released. With
    /// `pick` the click is decided by [`DropdownPick`] as the command line does; without it, by
    /// the row's own `clicked()`, as the command line did. Returns how many clicks arrived.
    fn click_a_row(pick: bool) -> u32 {
        let ctx = egui::Context::default();
        let id = Id::new("command-line");
        let mut text = String::from("DOGE");
        let mut picker = DropdownPick::default();
        let mut clicks = 0;
        let mut frame = |events: Vec<Event>, ask_focus: bool| {
            let input = RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let (pressed, released, at) =
                    ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.interact_pos()));
                if pick && picker.update(pressed, released, at).is_some() {
                    clicks += 1;
                }
                let out = egui::TextEdit::singleline(&mut text).id(id).desired_width(200.0).show(ui);
                if ask_focus {
                    out.response.request_focus();
                }
                if out.response.has_focus() || picker.held() {
                    egui::Area::new(Id::new("dropdown"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(Pos2::new(10.0, 200.0))
                        .show(ui.ctx(), |ui| {
                            let sense = if pick { egui::Sense::hover() } else { egui::Sense::click() };
                            let (rect, resp) = ui.allocate_exact_size(vec2(200.0, 26.0), sense);
                            if pick {
                                picker.set_rows(vec![(rect, "DOGEUSD Curncy".to_string())]);
                            } else if resp.clicked() {
                                clicks += 1;
                            }
                        });
                } else {
                    picker.clear_if_idle();
                }
            });
            output.textures_delta.clear(); // nothing is painted in this test
        };
        let row = Pos2::new(50.0, 210.0);
        let button = |pressed| Event::PointerButton {
            pos: row,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![], true);
        frame(vec![], false);
        frame(vec![Event::PointerMoved(row)], false);
        frame(vec![], false);
        frame(vec![button(true)], false);
        frame(vec![], false); // the button is held
        frame(vec![button(false)], false);
        frame(vec![], false);
        clicks
    }

    /// The bug and its fix, in one click: with egui's defaults the field loses its focus in the
    /// very frame the click completes, the dropdown is then not drawn, and the row never sees
    /// the click; the pick, decided from the rows of an earlier frame, does.
    #[test]
    fn a_row_click_is_lost_to_focus_gated_rows_and_caught_by_the_pick() {
        assert_eq!(click_a_row(false), 0, "the row's own click never arrives (the bug)");
        assert_eq!(click_a_row(true), 1, "the pick arrives once");
    }
}
