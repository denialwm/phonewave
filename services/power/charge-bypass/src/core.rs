//! What the daemon does on each look, without the I/O: the engine, the chosen
//! apps, the windows that an agent reported and the time since a charger was
//! connected.
//!
//! The daemon reads the battery and the charger, calls [`Core::tick`] and
//! writes what it answers. Detecting the apps is a closure, so that a test
//! can say what is open and count how often it was asked.

use crate::apps::{self, Rule, Snapshot};
use crate::mode::Mode;
use crate::settings::Settings;
use crate::{Config, Display, Engine, Inputs, Override, Refused};

/// What the daemon read from the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub plugged: bool,
    pub level: u8,
}

/// What the last look found, and decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub display: Display,
    pub plugged: bool,
    pub level: u8,
    /// The names of the chosen apps that are open.
    pub open: Vec<String>,
    /// How the phone is used.
    pub mode: Mode,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            display: Display::Off,
            plugged: false,
            level: 0,
            open: Vec::new(),
            mode: Mode::default(),
        }
    }
}

/// The windows that an agent in the user's session reported, and who it is,
/// so that they go when it does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Windows {
    owner: String,
    app_ids: Vec<String>,
    /// Those of the windows that are shown, when the agent can tell.
    shown: Option<Vec<String>>,
}

pub struct Core {
    engine: Engine,
    /// The kernel's backstop.
    backstop: u8,
    apps: Vec<Rule>,
    windows: Option<Windows>,
    mode: Mode,
    status: Status,
}

impl Core {
    #[must_use]
    pub fn new(settings: Settings, backstop: u8) -> Self {
        Self {
            engine: Engine::with_backstop(settings.config, backstop),
            backstop,
            apps: settings.apps,
            windows: None,
            mode: Mode::default(),
            status: Status::default(),
        }
    }

    /// What to keep between runs.
    #[must_use]
    pub fn settings(&self) -> Settings {
        Settings {
            config: self.engine.config(),
            apps: self.apps.clone(),
        }
    }

    #[must_use]
    pub fn config(&self) -> Config {
        self.engine.config()
    }

    /// The level below which the kernel never holds.
    #[must_use]
    pub fn backstop(&self) -> u8 {
        self.backstop
    }

    #[must_use]
    pub fn manual(&self) -> Override {
        self.engine.manual()
    }

    #[must_use]
    pub fn apps(&self) -> &[Rule] {
        &self.apps
    }

    #[must_use]
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Changes the configuration, in range.
    ///
    /// # Errors
    ///
    /// When the master switch is off and the change is to another value.
    pub fn update(&mut self, change: impl FnOnce(&mut Config)) -> Result<(), Refused> {
        let mut config = self.engine.config();
        change(&mut config);
        self.engine.set_config(config)
    }

    /// # Errors
    ///
    /// When the master switch is off or no charger is connected.
    pub fn set_manual(&mut self, on: bool) -> Result<(), Refused> {
        self.engine.set_manual(on)
    }

    pub fn reset(&mut self) {
        self.engine.reset();
    }

    /// Adds an app, in place of the one with the same name.
    pub fn add_app(&mut self, rule: Rule) {
        let mut settings = self.settings();
        settings.add(rule);
        self.apps = settings.apps;
    }

    /// Removes an app, and says whether there was one.
    pub fn remove_app(&mut self, name: &str) -> bool {
        let before = self.apps.len();
        self.apps.retain(|r| r.name != name);
        self.apps.len() != before
    }

    /// Replaces the windows that `owner` reported: each open window's app id
    /// and whether it is shown, which means something only when
    /// `shown_known`.
    pub fn set_windows(&mut self, owner: &str, windows: Vec<(String, bool)>, shown_known: bool) {
        let shown = shown_known.then(|| {
            windows
                .iter()
                .filter(|(_, shown)| *shown)
                .map(|(id, _)| id.clone())
                .collect()
        });
        self.windows = Some(Windows {
            owner: owner.to_string(),
            app_ids: windows.into_iter().map(|(id, _)| id).collect(),
            shown,
        });
    }

    /// Says how the phone is used now. The daemon reads it from the displays.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Forgets the windows, after their reporter left.
    pub fn clear_windows(&mut self) {
        self.windows = None;
    }

    /// Who reported the windows, if anyone.
    #[must_use]
    pub fn windows_owner(&self) -> Option<&str> {
        self.windows.as_ref().map(|w| w.owner.as_str())
    }

    /// Looks, decides, and returns whether the kernel should hold the charge.
    ///
    /// `detect` says which units are active and which programs run, for the
    /// chosen apps. It is asked only when the answer can matter: a charger is
    /// connected, the master switch is on and a rule names a unit or a
    /// program.
    pub fn tick(&mut self, reading: Reading, detect: impl FnOnce(&[Rule]) -> Snapshot) -> bool {
        let mut open = Vec::new();
        if reading.plugged && self.engine.config().master {
            let mut seen = if self
                .apps
                .iter()
                .any(|r| !r.units.is_empty() || !r.processes.is_empty())
            {
                detect(&self.apps)
            } else {
                Snapshot::default()
            };
            if let Some(windows) = &self.windows {
                seen.app_ids.clone_from(&windows.app_ids);
                seen.shown.clone_from(&windows.shown);
            }
            seen.mobile = self.mode == Mode::Mobile;
            open = apps::open(&self.apps, &seen)
                .into_iter()
                .map(|rule| rule.name.clone())
                .collect();
        }

        let outcome = self.engine.evaluate(&Inputs {
            plugged: reading.plugged,
            level: reading.level,
            apps_open: !open.is_empty(),
        });
        self.status = Status {
            display: outcome.display,
            plugged: reading.plugged,
            level: reading.level,
            open,
            mode: self.mode,
        };
        outcome.hold
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Windows as the agent reports them: app id and whether it is shown.
    fn windows(list: &[(&str, bool)]) -> Vec<(String, bool)> {
        list.iter()
            .map(|(id, shown)| (id.to_string(), *shown))
            .collect()
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn game() -> Rule {
        Rule {
            name: "Game".into(),
            processes: names(&["game"]),
            ..Rule::default()
        }
    }

    fn window_app() -> Rule {
        Rule {
            name: "Window app".into(),
            app_ids: names(&["com.example.App"]),
            ..Rule::default()
        }
    }

    fn core(apps: Vec<Rule>) -> Core {
        Core::new(
            Settings {
                config: Config {
                    master: true,
                    ..Config::default()
                },
                apps,
            },
            15,
        )
    }

    fn running() -> Snapshot {
        Snapshot {
            processes: vec![crate::apps::Process {
                comm: "game".into(),
                program: "game".into(),
            }],
            ..Snapshot::default()
        }
    }

    const PLUGGED: fn(u8) -> Reading = |level| Reading {
        plugged: true,
        level,
    };

    #[test]
    fn nothing_is_looked_at_while_unplugged() {
        let mut core = core(vec![game()]);
        let asked = Cell::new(0);
        let hold = core.tick(
            Reading {
                plugged: false,
                level: 60,
            },
            |_| {
                asked.set(asked.get() + 1);
                running()
            },
        );
        assert!(!hold);
        assert_eq!(asked.get(), 0);
        assert_eq!(core.status().display, Display::Off);
        assert!(!core.status().plugged);
    }

    #[test]
    fn an_open_app_holds_at_once() {
        let mut core = core(vec![game()]);
        assert!(core.tick(PLUGGED(60), |_| running()));
        assert_eq!(core.status().display, Display::On);
        assert_eq!(core.status().open, ["Game"]);
    }

    #[test]
    fn closing_the_app_lets_go() {
        let mut core = core(vec![game()]);
        core.tick(PLUGGED(60), |_| running());
        assert!(core.tick(PLUGGED(60), |_| running()));
        assert!(!core.tick(PLUGGED(60), |_| Snapshot::default()));
        assert!(core.status().open.is_empty());
        assert_eq!(core.status().display, Display::Off);
    }

    #[test]
    fn a_replug_with_the_app_open_holds_at_once() {
        let mut core = core(vec![game()]);
        assert!(core.tick(PLUGGED(60), |_| running()));

        let unplugged = Reading {
            plugged: false,
            level: 60,
        };
        assert!(!core.tick(unplugged, |_| running()));
        assert!(core.tick(PLUGGED(60), |_| running()));
    }

    #[test]
    fn nothing_is_looked_at_while_the_master_switch_is_off() {
        let mut core = Core::new(
            Settings {
                config: Config::default(),
                apps: vec![game()],
            },
            15,
        );
        let asked = Cell::new(0);
        let hold = core.tick(PLUGGED(90), |_| {
            asked.set(asked.get() + 1);
            running()
        });
        assert!(!hold);
        assert_eq!(asked.get(), 0);
    }

    #[test]
    fn rules_that_only_name_windows_do_not_ask_for_units_or_programs() {
        let mut core = core(vec![window_app()]);
        let asked = Cell::new(0);
        let detect = |_: &[Rule]| {
            asked.set(asked.get() + 1);
            Snapshot::default()
        };

        core.tick(PLUGGED(60), detect);
        assert_eq!(asked.get(), 0);
        assert!(core.status().open.is_empty());

        core.set_windows(":1.7", windows(&[("com.example.app", true)]), false);
        assert!(core.tick(PLUGGED(60), detect));
        assert_eq!(core.status().open, ["Window app"]);
        assert_eq!(asked.get(), 0);

        core.clear_windows();
        assert!(core.windows_owner().is_none());
        assert!(!core.tick(PLUGGED(60), detect));
    }

    #[test]
    fn a_window_and_a_program_open_the_same_rule() {
        let both = Rule {
            name: "Both".into(),
            processes: names(&["game"]),
            app_ids: names(&["game"]),
            ..Rule::default()
        };
        let mut core = core(vec![both]);
        core.set_windows(":1.2", windows(&[("game", true)]), false);
        core.tick(PLUGGED(60), |_| Snapshot::default());
        assert_eq!(core.status().open, ["Both"]);
        assert_eq!(core.windows_owner(), Some(":1.2"));
    }

    /// An app with a program and a window id, as a launcher gives.
    fn browser() -> Rule {
        Rule {
            name: "Browser".into(),
            processes: names(&["browser"]),
            app_ids: names(&["browser"]),
            ..Rule::default()
        }
    }

    fn browser_runs() -> Snapshot {
        Snapshot {
            processes: vec![crate::apps::Process {
                comm: "browser".into(),
                program: "browser".into(),
            }],
            ..Snapshot::default()
        }
    }

    #[test]
    fn a_phone_alone_lets_go_when_the_window_is_hidden_and_holds_when_it_shows() {
        let mut core = core(vec![browser()]);
        core.set_mode(Mode::Mobile);
        core.set_windows(":1.2", windows(&[("browser", true)]), true);
        core.tick(PLUGGED(60), |_| browser_runs());
        assert!(core.tick(PLUGGED(60), |_| browser_runs()));
        assert_eq!(core.status().open, ["Browser"]);

        // The window goes out of sight and the program runs on.
        core.set_windows(":1.2", windows(&[("browser", false)]), true);
        assert!(!core.tick(PLUGGED(60), |_| browser_runs()));
        assert!(core.status().open.is_empty());
        assert_eq!(core.status().display, Display::Off);

        core.set_windows(":1.2", windows(&[("browser", true)]), true);
        assert!(core.tick(PLUGGED(60), |_| browser_runs()));
    }

    #[test]
    fn a_monitor_keeps_the_bypass_while_the_program_runs() {
        let mut core = core(vec![browser()]);
        core.set_mode(Mode::Desktop);
        core.set_windows(":1.2", windows(&[("browser", false)]), true);
        core.tick(PLUGGED(60), |_| browser_runs());
        assert!(core.tick(PLUGGED(60), |_| browser_runs()));
        // The program ends: that is what ends it at a desk.
        core.set_windows(":1.2", Vec::new(), true);
        assert!(!core.tick(PLUGGED(60), |_| Snapshot::default()));
    }

    #[test]
    fn plugging_a_monitor_in_takes_the_hidden_app_back() {
        let mut core = core(vec![browser()]);
        core.set_windows(":1.2", windows(&[("browser", false)]), true);
        core.set_mode(Mode::Mobile);
        core.tick(PLUGGED(60), |_| browser_runs());
        assert!(!core.tick(PLUGGED(60), |_| browser_runs()));
        core.set_mode(Mode::Desktop);
        assert!(core.tick(PLUGGED(60), |_| browser_runs()));
        assert_eq!(core.status().mode, Mode::Desktop);
        core.set_mode(Mode::Mobile);
        assert!(!core.tick(PLUGGED(60), |_| browser_runs()));
    }

    #[test]
    fn a_service_holds_in_either_mode() {
        let service = Rule {
            name: "Steam".into(),
            units: names(&["steam-gamescope@*.service"]),
            app_ids: names(&["steam"]),
            ..Rule::default()
        };
        let mut core = core(vec![service]);
        core.set_mode(Mode::Mobile);
        core.set_windows(":1.2", Vec::new(), true);
        let running = |_: &[Rule]| Snapshot {
            units: names(&["steam-gamescope@steam.service"]),
            ..Snapshot::default()
        };
        core.tick(PLUGGED(60), running);
        assert!(core.tick(PLUGGED(60), running));
    }

    #[test]
    fn the_windows_of_one_reporter_replace_the_last() {
        let mut core = core(vec![window_app()]);
        core.set_windows(":1.2", windows(&[("com.example.App", true)]), false);
        core.set_windows(":1.2", windows(&[("other", true)]), false);
        core.tick(PLUGGED(60), |_| Snapshot::default());
        assert!(core.status().open.is_empty());
    }

    #[test]
    fn a_manual_switch_is_refused_unplugged_and_ends_with_the_connection() {
        let mut core = core(vec![]);
        core.tick(
            Reading {
                plugged: false,
                level: 60,
            },
            |_| Snapshot::default(),
        );
        assert_eq!(core.set_manual(true), Err(Refused::Unplugged));

        core.tick(PLUGGED(60), |_| Snapshot::default());
        assert_eq!(core.set_manual(true), Ok(()));
        assert_eq!(core.manual(), Override::On);
        assert!(core.tick(PLUGGED(60), |_| Snapshot::default()));

        core.tick(
            Reading {
                plugged: false,
                level: 60,
            },
            |_| Snapshot::default(),
        );
        assert_eq!(core.manual(), Override::Automatic);
    }

    #[test]
    fn the_configuration_changes_in_range_and_not_while_the_master_is_off() {
        let mut core = core(vec![]);
        assert_eq!(core.update(|c| c.floor = 3), Ok(()));
        // Margin 5 above the backstop of 15.
        assert_eq!(core.config().floor, 20);

        assert_eq!(core.update(|c| c.master = false), Ok(()));
        assert_eq!(core.update(|c| c.floor = 40), Err(Refused::Disabled));
        assert_eq!(core.config().floor, 20);
    }

    #[test]
    fn apps_are_added_by_name_and_removed() {
        let mut core = core(vec![game()]);
        core.add_app(Rule {
            processes: names(&["other"]),
            ..game()
        });
        assert_eq!(core.apps().len(), 1);
        assert_eq!(core.apps()[0].processes, ["other"]);
        assert!(core.remove_app("Game"));
        assert!(!core.remove_app("Game"));
        assert!(core.settings().apps.is_empty());
    }

    #[test]
    fn the_settings_are_what_would_start_the_core_again() {
        let mut first = core(vec![game()]);
        first.update(|c| c.charge_limit = 90).unwrap();
        let again = Core::new(first.settings(), 15);
        assert_eq!(again.config(), first.config());
        assert_eq!(again.apps(), first.apps());
    }
}
