//! The symbols a pane has shown, for Alt+Left and Alt+Right.
//!
//! A pane records the symbol it leaves when it is given another on its own (a command typed, a
//! link group's change), so it can go back to it, and forward again. Going back and forward moves
//! along the record without adding to it, and a new symbol typed after going back drops what was
//! ahead, as a browser's history does. It lives with the pane for the session and is not saved in
//! layouts.

/// How many symbols a pane remembers each way.
const MAX: usize = 50;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolHistory {
    back: Vec<String>,
    forward: Vec<String>,
}

impl SymbolHistory {
    /// The pane has left `previous` for another symbol on its own: it can go back to it, and what
    /// it had gone back from is no longer ahead. The same symbol twice in a row is kept once.
    pub fn left(&mut self, previous: &str) {
        if self.back.last().map(String::as_str) != Some(previous) {
            self.back.push(previous.to_string());
            if self.back.len() > MAX {
                self.back.remove(0);
            }
        }
        self.forward.clear();
    }

    /// Go back from `current`: the symbol before it, which `current` can be returned to.
    pub fn back(&mut self, current: &str) -> Option<String> {
        Self::step(&mut self.back, &mut self.forward, current)
    }

    /// Go forward from `current`: the symbol it came back from, which `current` can be returned to.
    pub fn forward(&mut self, current: &str) -> Option<String> {
        Self::step(&mut self.forward, &mut self.back, current)
    }

    /// Take the next symbol off `from` that is not `current`, leaving `current` on `to`.
    fn step(from: &mut Vec<String>, to: &mut Vec<String>, current: &str) -> Option<String> {
        while let Some(target) = from.pop() {
            if target != current {
                to.push(current.to_string());
                if to.len() > MAX {
                    to.remove(0);
                }
                return Some(target);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_and_forward_walk_the_symbols_a_pane_showed() {
        let mut h = SymbolHistory::default();
        assert_eq!(h.back("AAPL US Equity"), None, "a pane that has shown nothing else has nothing to go back to");
        // AAPL, then MSFT, then NVDA are typed in turn: each leaves its predecessor.
        h.left("AAPL US Equity");
        h.left("MSFT US Equity");
        assert_eq!(h.back("NVDA US Equity").as_deref(), Some("MSFT US Equity"));
        assert_eq!(h.back("MSFT US Equity").as_deref(), Some("AAPL US Equity"));
        assert_eq!(h.back("AAPL US Equity"), None, "nothing before the first");
        assert_eq!(h.forward("AAPL US Equity").as_deref(), Some("MSFT US Equity"));
        assert_eq!(h.forward("MSFT US Equity").as_deref(), Some("NVDA US Equity"));
        assert_eq!(h.forward("NVDA US Equity"), None, "nothing after the last");
    }

    #[test]
    fn a_new_symbol_after_going_back_drops_what_was_ahead() {
        let mut h = SymbolHistory::default();
        h.left("AAPL US Equity");
        h.left("MSFT US Equity");
        assert_eq!(h.back("NVDA US Equity").as_deref(), Some("MSFT US Equity"));
        // From MSFT, the user types TSLA: NVDA is no longer ahead.
        h.left("MSFT US Equity");
        assert_eq!(h.forward("TSLA US Equity"), None);
        assert_eq!(h.back("TSLA US Equity").as_deref(), Some("MSFT US Equity"));
    }

    #[test]
    fn the_same_symbol_twice_in_a_row_is_kept_once() {
        let mut h = SymbolHistory::default();
        h.left("AAPL US Equity");
        h.left("AAPL US Equity");
        assert_eq!(h.back("MSFT US Equity").as_deref(), Some("AAPL US Equity"));
        assert_eq!(h.back("AAPL US Equity"), None);
    }

    #[test]
    fn an_entry_that_is_the_current_symbol_is_skipped() {
        let mut h = SymbolHistory::default();
        h.left("AAPL US Equity");
        h.left("MSFT US Equity");
        // Back from MSFT must not "go back" to MSFT.
        assert_eq!(h.back("MSFT US Equity").as_deref(), Some("AAPL US Equity"));
    }

    #[test]
    fn only_the_last_symbols_are_remembered() {
        let mut h = SymbolHistory::default();
        for n in 0..MAX + 10 {
            h.left(&format!("S{n} US Equity"));
        }
        let mut seen = 0;
        let mut current = "NOW US Equity".to_string();
        while let Some(prev) = h.back(&current) {
            current = prev;
            seen += 1;
        }
        assert_eq!(seen, MAX);
        assert_eq!(current, format!("S{} US Equity", 10), "the oldest ten are gone");
    }
}
