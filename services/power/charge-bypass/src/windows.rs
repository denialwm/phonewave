//! The windows that a compositor lists, as the app ids that the daemon
//! matches its rules against.
//!
//! A compositor announces a window, then says its app id, then `done`: what
//! was said before `done` is true together, and a window whose app id
//! changes says the new one and `done` again. [`Windows`] keeps the app id
//! of each window as of its last `done`, so a half-told change is never
//! reported. A compositor that also says whether each window is shown
//! (minimized windows are not) has that kept the same way.

use std::collections::HashMap;

/// The most windows that the daemon takes.
pub const MOST: usize = crate::settings::MAX_WINDOWS;

/// What one window said.
#[derive(Debug)]
struct Window {
    /// The app id as of the last `done`.
    app_id: String,
    /// The app id said since, until the next `done`.
    said: Option<String>,
    /// Whether the window is shown, as of the last `done`. A window that has
    /// not said is taken as shown: that is the way that holds the bypass.
    visible: bool,
    /// Whether it is shown, said since, until the next `done`.
    said_visible: Option<bool>,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            said: None,
            visible: true,
            said_visible: None,
        }
    }
}

/// The windows of a compositor, by the number it gave each.
#[derive(Debug, Default)]
pub struct Windows {
    open: HashMap<u32, Window>,
    /// The compositor says which windows are shown.
    knows_visibility: bool,
}

impl Windows {
    /// For a compositor that says which windows are shown, which makes
    /// [`Windows::states`] answer.
    #[must_use]
    pub fn with_visibility() -> Self {
        Self {
            knows_visibility: true,
            ..Self::default()
        }
    }

    /// A window was announced.
    pub fn opened(&mut self, window: u32) {
        self.open.entry(window).or_default();
    }

    /// A window said its app id. It shows at the next `done`.
    pub fn app_id(&mut self, window: u32, app_id: String) {
        self.open.entry(window).or_default().said = Some(app_id);
    }

    /// A window said whether it is shown. It counts at the next `done`.
    pub fn visible(&mut self, window: u32, visible: bool) {
        self.open.entry(window).or_default().said_visible = Some(visible);
    }

    /// A window finished telling what changed.
    pub fn done(&mut self, window: u32) {
        if let Some(window) = self.open.get_mut(&window) {
            if let Some(said) = window.said.take() {
                window.app_id = said;
            }
            if let Some(said) = window.said_visible.take() {
                window.visible = said;
            }
        }
    }

    /// A window is gone.
    pub fn closed(&mut self, window: u32) {
        self.open.remove(&window);
    }

    /// The app ids of the windows, each once, in order: those that the
    /// daemon can take. A window without an app id says nothing of what is
    /// open, and one with an id the daemon would refuse (too long, or not on
    /// one line) would make it refuse them all.
    pub fn app_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .open
            .values()
            .map(|window| window.app_id.as_str())
            .filter(|id| crate::settings::valid_text(id))
            .map(str::to_owned)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids.truncate(MOST);
        ids
    }

    /// Whether the compositor says which windows are shown. When it does
    /// not, every window is taken as shown, and [`Windows::states`] says so.
    #[must_use]
    pub fn knows_visibility(&self) -> bool {
        self.knows_visibility
    }

    /// The same app ids, each with whether one of its windows is shown.
    pub fn states(&self) -> Vec<(String, bool)> {
        self.app_ids()
            .into_iter()
            .map(|id| {
                let shown = self
                    .open
                    .values()
                    .any(|window| window.visible && window.app_id == id);
                (id, shown)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(windows: &mut Windows, window: u32, app_id: &str) {
        windows.opened(window);
        windows.app_id(window, app_id.to_owned());
        windows.done(window);
    }

    #[test]
    fn a_window_shows_its_app_id_once_it_is_done() {
        let mut windows = Windows::default();
        windows.opened(1);
        windows.app_id(1, "com.discord".into());
        assert!(windows.app_ids().is_empty());
        windows.done(1);
        assert_eq!(windows.app_ids(), ["com.discord"]);
    }

    #[test]
    fn a_changed_app_id_replaces_the_old_one_only_at_done() {
        let mut windows = Windows::default();
        told(&mut windows, 1, "first");
        windows.app_id(1, "second".into());
        assert_eq!(windows.app_ids(), ["first"]);
        windows.done(1);
        assert_eq!(windows.app_ids(), ["second"]);
    }

    #[test]
    fn a_done_without_news_keeps_the_app_id() {
        let mut windows = Windows::default();
        told(&mut windows, 1, "app");
        windows.done(1);
        assert_eq!(windows.app_ids(), ["app"]);
    }

    #[test]
    fn a_closed_window_goes() {
        let mut windows = Windows::default();
        told(&mut windows, 1, "a");
        told(&mut windows, 2, "b");
        windows.closed(1);
        assert_eq!(windows.app_ids(), ["b"]);
        windows.closed(1);
        windows.closed(9);
        assert_eq!(windows.app_ids(), ["b"]);
    }

    #[test]
    fn two_windows_of_one_app_are_listed_once_in_order() {
        let mut windows = Windows::default();
        told(&mut windows, 1, "firefox");
        told(&mut windows, 2, "com.discord");
        told(&mut windows, 3, "firefox");
        assert_eq!(windows.app_ids(), ["com.discord", "firefox"]);
    }

    #[test]
    fn what_the_daemon_would_refuse_is_left_out() {
        let mut windows = Windows::default();
        told(&mut windows, 1, "fine");
        told(&mut windows, 2, "");
        told(&mut windows, 3, "two\nlines");
        told(&mut windows, 4, &"x".repeat(crate::settings::MAX_TEXT + 1));
        assert_eq!(windows.app_ids(), ["fine"]);
    }

    #[test]
    fn no_more_than_the_daemon_takes_are_listed() {
        let mut windows = Windows::default();
        for window in 0..(MOST as u32 + 20) {
            told(&mut windows, window, &format!("app{window:04}"));
        }
        assert_eq!(windows.app_ids().len(), MOST);
    }

    #[test]
    fn a_compositor_that_does_not_say_shows_every_window() {
        let mut windows = Windows::default();
        told(&mut windows, 1, "app");
        assert!(!windows.knows_visibility());
        assert_eq!(windows.states(), vec![("app".into(), true)]);
        assert!(Windows::with_visibility().knows_visibility());
    }

    #[test]
    fn a_window_is_shown_until_it_says_it_is_not() {
        let mut windows = Windows::with_visibility();
        told(&mut windows, 1, "app");
        assert_eq!(windows.states(), vec![("app".into(), true)]);
        windows.visible(1, false);
        assert_eq!(windows.states(), vec![("app".into(), true)]);
        windows.done(1);
        assert_eq!(windows.states(), vec![("app".into(), false)]);
        windows.visible(1, true);
        windows.done(1);
        assert_eq!(windows.states(), vec![("app".into(), true)]);
    }

    #[test]
    fn an_app_is_shown_when_any_of_its_windows_is() {
        let mut windows = Windows::with_visibility();
        told(&mut windows, 1, "app");
        told(&mut windows, 2, "app");
        told(&mut windows, 3, "other");
        for window in [1, 3] {
            windows.visible(window, false);
            windows.done(window);
        }
        assert_eq!(
            windows.states(),
            vec![("app".into(), true), ("other".into(), false)]
        );
        windows.visible(2, false);
        windows.done(2);
        assert_eq!(
            windows.states(),
            vec![("app".into(), false), ("other".into(), false)]
        );
        windows.closed(1);
        windows.closed(2);
        assert_eq!(windows.states(), vec![("other".into(), false)]);
    }

    #[test]
    fn no_windows_is_known_and_empty() {
        assert!(Windows::with_visibility().states().is_empty());
    }

    #[test]
    fn news_of_a_window_never_announced_is_kept() {
        let mut windows = Windows::default();
        windows.app_id(7, "late".into());
        windows.done(7);
        assert_eq!(windows.app_ids(), ["late"]);
    }
}
