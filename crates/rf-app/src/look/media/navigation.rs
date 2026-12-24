//! Bounded, in-session history for library sections; the media player/queue is unchanged.

use std::collections::VecDeque;

const LIMIT: usize = 64;


pub(super) struct Navigation<T> {
    back: VecDeque<T>,
    forward: VecDeque<T>,
}

impl<T> Default for Navigation<T> { fn default() -> Self { Self { back: VecDeque::new(), forward: VecDeque::new() } } }
impl<T: PartialEq> Navigation<T> {
    pub(super) fn can_back(&self) -> bool { !self.back.is_empty() }
    pub(super) fn can_forward(&self) -> bool { !self.forward.is_empty() }

    pub(super) fn visit(&mut self, current: T, next: T) {
        if current == next { return; }
        push(&mut self.back, current);
        self.forward.clear();
    }

    pub(super) fn step(&mut self, current: T, forward: bool) -> Option<T> {
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        let next = from.pop_back()?;
        push(to, current);
        Some(next)
    }
}

fn push<T>(stack: &mut VecDeque<T>, page: T) {
    if stack.len() == LIMIT { stack.pop_front(); }
    stack.push_back(page);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)] enum Page { Home, Music, Videos, Images }
    use Page::*;

    #[test]
    fn walks_both_directions_and_discards_the_forward_branch() {
        let mut history = Navigation::default();
        history.visit(Home, Music);
        history.visit(Music, Videos);
        history.visit(Videos, Videos); // Selecting the same tab again isn't another step.
        assert_eq!(history.step(Videos, false), Some(Music));
        assert_eq!(history.step(Music, false), Some(Home));
        assert!(!history.can_back());
        assert_eq!(history.step(Home, true), Some(Music));
        assert!(history.can_forward());
        history.visit(Music, Images);
        assert!(!history.can_forward());
        assert_eq!(history.step(Images, false), Some(Music));
    }

    #[test]
    fn repeated_navigation_keeps_only_the_latest_entries() {
        let mut history = Navigation::default();
        for _ in 0..100 { history.visit(Home, Music); history.visit(Music, Home); }
        assert_eq!(history.back.len(), LIMIT);
    }
    #[test]
    fn folders_and_sections_are_distinct_history_locations() {
        let mut history = Navigation::default();
        let root = ("Music", "");
        let parent = ("Music", "Library/Albums");
        let child = ("Music", "Library/Albums/Artist");
        let videos = ("Videos", "Clips");
        history.visit(root, parent);
        history.visit(parent, child);
        history.visit(child, videos);
        assert_eq!(history.step(videos, false), Some(child));
        assert_eq!(history.step(child, false), Some(parent));
        assert_eq!(history.step(parent, true), Some(child));
        history.visit(child, ("Music", "Other"));
        assert!(!history.can_forward());
        assert_eq!(history.step(("Music", "Other"), false), Some(child));
    }
}

