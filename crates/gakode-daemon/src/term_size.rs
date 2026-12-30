use gakode_core::TermId;
use std::collections::{HashMap, HashSet};

/// Tracks, per terminal, which watching client currently "leads" (its size is the
/// one applied to the shared PTY) and the last size each client asked for.
///
/// Required behaviour, "Several clients, one terminal": the size follows the
/// client that last sent input. The first watcher of a terminal leads until
/// someone sends input; a resize from a client that is not the leader is only
/// remembered, not applied; when the leader stops watching, leadership passes to
/// another remaining watcher and that watcher's last known size (if any) applies.
#[derive(Default)]
pub(crate) struct TermSizeTracker {
    leader: HashMap<TermId, u64>,
    sizes: HashMap<TermId, HashMap<u64, (u16, u16)>>,
}

impl TermSizeTracker {
    /// A client started watching `term` with `(cols, rows)`. Returns the size to
    /// apply via `Terminals::resize` if this watch should change the live size
    /// (only true for the first watcher of a terminal that has no leader yet).
    pub(crate) fn watch(
        &mut self,
        term: &TermId,
        client: u64,
        cols: u16,
        rows: u16,
    ) -> Option<(u16, u16)> {
        self.sizes
            .entry(term.clone())
            .or_default()
            .insert(client, (cols, rows));
        if self.leader.contains_key(term) {
            None
        } else {
            self.leader.insert(term.clone(), client);
            Some((cols, rows))
        }
    }

    /// A client sent input on `term`: it becomes the leader. Returns its last
    /// known size, if any, to apply now.
    pub(crate) fn input(&mut self, term: &TermId, client: u64) -> Option<(u16, u16)> {
        self.leader.insert(term.clone(), client);
        self.sizes
            .get(term)
            .and_then(|sizes| sizes.get(&client))
            .copied()
    }

    /// A client asked to resize `term`. Always remembered; only applied if that
    /// client is already the leader.
    pub(crate) fn resize(
        &mut self,
        term: &TermId,
        client: u64,
        cols: u16,
        rows: u16,
    ) -> Option<(u16, u16)> {
        self.sizes
            .entry(term.clone())
            .or_default()
            .insert(client, (cols, rows));
        if self.leader.get(term) == Some(&client) {
            Some((cols, rows))
        } else {
            None
        }
    }

    /// Clears all leadership and size history for `term` (it exited or
    /// closed), so a later terminal never inherits stale state.
    pub(crate) fn forget(&mut self, term: &TermId) {
        self.leader.remove(term);
        self.sizes.remove(term);
    }

    /// A client stopped watching `term` (unwatch or disconnect). `remaining` is
    /// the set of clients still watching it. If the leaving client led, hands
    /// leadership to the lowest-numbered remaining watcher and returns that
    /// watcher's last known size, if any, to apply.
    pub(crate) fn leave(
        &mut self,
        term: &TermId,
        client: u64,
        remaining: &HashSet<u64>,
    ) -> Option<(u16, u16)> {
        if let Some(sizes) = self.sizes.get_mut(term) {
            sizes.remove(&client);
        }
        if self.leader.get(term) != Some(&client) {
            return None;
        }
        match remaining.iter().min().copied() {
            Some(next) => {
                self.leader.insert(term.clone(), next);
                self.sizes
                    .get(term)
                    .and_then(|sizes| sizes.get(&next))
                    .copied()
            }
            None => {
                self.leader.remove(term);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(s: &str) -> TermId {
        TermId::from(s)
    }

    #[test]
    fn the_first_watcher_sets_the_size() {
        let mut t = TermSizeTracker::default();
        assert_eq!(t.watch(&term("m-1"), 1, 80, 24), Some((80, 24)));
    }

    #[test]
    fn a_second_watcher_does_not_change_the_size() {
        let mut t = TermSizeTracker::default();
        t.watch(&term("m-1"), 1, 80, 24);
        assert_eq!(t.watch(&term("m-1"), 2, 100, 40), None);
    }

    #[test]
    fn input_from_another_client_switches_to_its_size() {
        let mut t = TermSizeTracker::default();
        t.watch(&term("m-1"), 1, 80, 24);
        t.watch(&term("m-1"), 2, 100, 40);
        assert_eq!(t.input(&term("m-1"), 2), Some((100, 40)));
    }

    #[test]
    fn input_with_no_known_size_yet_applies_nothing() {
        let mut t = TermSizeTracker::default();
        t.watch(&term("m-1"), 1, 80, 24);
        assert_eq!(t.input(&term("m-1"), 2), None);
    }

    #[test]
    fn resize_from_a_non_leader_is_only_remembered() {
        let mut t = TermSizeTracker::default();
        t.watch(&term("m-1"), 1, 80, 24);
        t.watch(&term("m-1"), 2, 100, 40);
        assert_eq!(t.resize(&term("m-1"), 2, 120, 50), None);
        // Once client 2 becomes the leader, its remembered size is used.
        assert_eq!(t.input(&term("m-1"), 2), Some((120, 50)));
    }

    #[test]
    fn resize_from_the_leader_applies_immediately() {
        let mut t = TermSizeTracker::default();
        t.watch(&term("m-1"), 1, 80, 24);
        assert_eq!(t.resize(&term("m-1"), 1, 90, 30), Some((90, 30)));
    }

    #[test]
    fn when_the_leader_leaves_the_next_watcher_takes_over() {
        let mut t = TermSizeTracker::default();
        t.watch(&term("m-1"), 1, 80, 24);
        t.watch(&term("m-1"), 2, 100, 40);
        let remaining = HashSet::from([2]);
        assert_eq!(t.leave(&term("m-1"), 1, &remaining), Some((100, 40)));
    }

    #[test]
    fn a_non_leader_leaving_changes_nothing() {
        let mut t = TermSizeTracker::default();
        t.watch(&term("m-1"), 1, 80, 24);
        t.watch(&term("m-1"), 2, 100, 40);
        let remaining = HashSet::from([1]);
        assert_eq!(t.leave(&term("m-1"), 2, &remaining), None);
    }

    #[test]
    fn forget_clears_leadership_even_for_the_current_leader() {
        let mut t = TermSizeTracker::default();
        t.watch(&term("m-1"), 1, 80, 24);
        t.forget(&term("m-1"));
        assert_eq!(t.watch(&term("m-1"), 2, 70, 20), Some((70, 20)));
    }

    #[test]
    fn the_last_watcher_leaving_clears_leadership() {
        let mut t = TermSizeTracker::default();
        t.watch(&term("m-1"), 1, 80, 24);
        let remaining = HashSet::new();
        assert_eq!(t.leave(&term("m-1"), 1, &remaining), None);
        // A fresh watcher now leads again, as if the terminal had no history.
        assert_eq!(t.watch(&term("m-1"), 2, 70, 20), Some((70, 20)));
    }
}
