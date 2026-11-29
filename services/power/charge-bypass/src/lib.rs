//! The decision of the charging bypass: whether the kernel should hold the
//! battery's charge while a charger powers the system.
//!
//! The engine does no I/O and keeps no clock. The daemon feeds it what it
//! saw (is a charger connected, the charge level, is a chosen app open) and
//! applies what it answers. Every rule lives here, so that a
//! table of cases can prove it on any computer.
//!
//! # The rules
//!
//! There are two modes. In automatic mode the chosen apps and the charge limit
//! decide. A manual switch pins the answer instead: ON holds, OFF never
//! holds, whatever the apps or the charge limit say. Only [`Engine::reset`], an
//! unplug, or the master switch ends a pin.
//!
//! A hold needs a connected charger and the master switch on. It starts at
//! once: the kernel negotiates the charger's voltage when it is plugged in,
//! whether or not the battery is held.
//!
//! Two triggers can hold:
//!
//! * the floor trigger, for a manual ON or an open app: it holds at the floor
//!   or above, pauses below the floor less the margin, and holds again at the
//!   floor;
//! * the charge limit, when enabled: it holds at the limit or above and
//!   releases below the limit less the margin.
//!
//! The kernel releases every hold below its own backstop level (the driver's
//! `charge_hold_floor`, 15 % by default), so the floor and the charge limit
//! are kept a margin above it.

pub mod apps;
pub mod core;
pub mod mode;
pub mod service;
pub mod settings;
pub mod sysfs;
pub mod systemd;
pub mod uevent;
pub mod windows;

/// What the user can set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Nothing holds while this is off.
    pub master: bool,
    /// The floor trigger holds from this level.
    pub floor: u8,
    /// Whether the charge limit is on.
    pub charge_limit_enabled: bool,
    /// The charge limit holds from this level.
    pub charge_limit: u8,
    /// How far below a level a hold lasts before it lets go.
    pub margin: u8,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            master: false,
            floor: 25,
            charge_limit_enabled: false,
            charge_limit: 80,
            margin: 5,
        }
    }
}

impl Config {
    /// The configuration with every value in its range: a margin of 1 to 20,
    /// and levels from the kernel's backstop plus the margin up to 100.
    #[must_use]
    pub fn validated_for(mut self, backstop: u8) -> Self {
        self.margin = self.margin.clamp(1, 20);
        let lowest = backstop.saturating_add(self.margin).min(100);
        self.floor = self.floor.clamp(lowest, 100);
        self.charge_limit = self.charge_limit.clamp(lowest, 100);
        self
    }
}

/// What the manual switch says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Override {
    /// The apps and the charge limit decide.
    Automatic,
    /// Held, whatever the apps say, from the floor.
    On,
    /// Never held.
    Off,
}

/// What the daemon saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inputs {
    /// Whether a charger is connected.
    pub plugged: bool,
    /// The battery's charge level, in percent.
    pub level: u8,
    /// Whether any chosen app is open.
    pub apps_open: bool,
}

/// What a bypass that is not holding yet is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// The level to reach for the floor trigger.
    ForFloor(u8),
    /// The level to reach for the charge limit.
    ForChargeLimit(u8),
}

/// What the switch shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Off,
    Waiting(Waiting),
    On,
}

/// The answer: whether the kernel should hold now, and what to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub hold: bool,
    pub display: Display,
}

/// Why a manual switch is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The master switch is off.
    Disabled,
    /// No charger is connected: a manual switch lasts one connection.
    Unplugged,
}

/// The decision state.
#[derive(Debug, Clone)]
pub struct Engine {
    config: Config,
    backstop: u8,
    manual: Override,
    plugged: bool,
    floor_hold: bool,
    charge_limit_hold: bool,
}

impl Engine {
    /// An engine for a kernel that ignores holds below `backstop`.
    #[must_use]
    pub fn with_backstop(config: Config, backstop: u8) -> Self {
        Self {
            config: config.validated_for(backstop),
            backstop,
            manual: Override::Automatic,
            plugged: false,
            floor_hold: false,
            charge_limit_hold: false,
        }
    }

    #[must_use]
    pub fn config(&self) -> Config {
        self.config
    }

    #[must_use]
    pub fn manual(&self) -> Override {
        self.manual
    }

    /// Replaces the configuration, after validating it. Turning the master
    /// switch off ends a manual switch.
    ///
    /// Moving the floor, the charge limit or the margin makes the triggers
    /// decide again from scratch: they hold at their level or above, and
    /// the margin only keeps a hold that the level drifts away from, not
    /// one that a new level has left behind. A charge limit raised above the
    /// battery lets the charge resume.
    ///
    /// While the master switch is off, only the master switch can change: the
    /// other values are refused, also in the call that turns it on.
    ///
    /// # Errors
    ///
    /// When the master switch is off and another value changes.
    pub fn set_config(&mut self, config: Config) -> Result<(), Refused> {
        let config = config.validated_for(self.backstop);
        let others = |config: Config| Config {
            master: true,
            ..config
        };
        if !self.config.master && others(config) != others(self.config) {
            return Err(Refused::Disabled);
        }
        let levels = |config: Config| (config.floor, config.charge_limit, config.margin);
        let moved = levels(config) != levels(self.config);
        self.config = config;
        if !self.config.master {
            self.clear();
        } else if moved {
            self.floor_hold = false;
            self.charge_limit_hold = false;
        }
        Ok(())
    }

    /// Pins the answer: held for `true`, never held for `false`.
    ///
    /// # Errors
    ///
    /// When the master switch is off, or no charger is connected.
    pub fn set_manual(&mut self, on: bool) -> Result<(), Refused> {
        if !self.config.master {
            return Err(Refused::Disabled);
        }
        if !self.plugged {
            return Err(Refused::Unplugged);
        }
        self.manual = if on { Override::On } else { Override::Off };
        Ok(())
    }

    /// Returns to automatic mode.
    pub fn reset(&mut self) {
        self.manual = Override::Automatic;
    }

    fn clear(&mut self) {
        self.manual = Override::Automatic;
        self.floor_hold = false;
        self.charge_limit_hold = false;
    }

    /// Decides, from what the daemon saw. Call it whenever an input changes,
    /// and now and then: the level moves without an event.
    pub fn evaluate(&mut self, inputs: &Inputs) -> Outcome {
        let config = self.config;
        self.plugged = inputs.plugged;
        if !config.master || !inputs.plugged {
            self.clear();
            return Outcome {
                hold: false,
                display: Display::Off,
            };
        }

        let wants_floor = match self.manual {
            Override::On => true,
            Override::Off => false,
            Override::Automatic => inputs.apps_open,
        };
        let wants_charge_limit = config.charge_limit_enabled && self.manual != Override::Off;

        self.floor_hold = hysteresis(
            self.floor_hold,
            wants_floor,
            inputs.level,
            config.floor,
            config.margin,
        );
        self.charge_limit_hold = hysteresis(
            self.charge_limit_hold,
            wants_charge_limit,
            inputs.level,
            config.charge_limit,
            config.margin,
        );

        let hold = self.floor_hold || self.charge_limit_hold;
        let display = if hold {
            Display::On
        } else if wants_floor {
            Display::Waiting(Waiting::ForFloor(config.floor))
        } else if wants_charge_limit {
            Display::Waiting(Waiting::ForChargeLimit(config.charge_limit))
        } else {
            Display::Off
        };
        Outcome { hold, display }
    }
}

/// A trigger that holds at `level` or above and lets go below `level` less
/// the margin; in between it keeps what it was doing.
fn hysteresis(holding: bool, wanted: bool, current: u8, level: u8, margin: u8) -> bool {
    if !wanted {
        false
    } else if current >= level {
        true
    } else if current < level.saturating_sub(margin) {
        false
    } else {
        holding
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The driver's default floor, which the tests' engines have.
    const BACKSTOP: u8 = 15;

    impl Engine {
        fn with_backstop_15(config: Config) -> Self {
            Self::with_backstop(config, BACKSTOP)
        }
    }

    fn engine(config: Config) -> Engine {
        Engine::with_backstop_15(Config {
            master: true,
            ..config
        })
    }

    /// A charger connected for a long time, at `level`.
    fn at(level: u8, apps_open: bool) -> Inputs {
        Inputs {
            plugged: true,
            level,
            apps_open,
        }
    }

    fn hold(engine: &mut Engine, inputs: &Inputs) -> bool {
        engine.evaluate(inputs).hold
    }

    #[test]
    fn nothing_holds_by_default() {
        let mut engine = engine(Config::default());
        assert_eq!(
            engine.evaluate(&at(95, false)),
            Outcome {
                hold: false,
                display: Display::Off
            }
        );
    }

    #[test]
    fn the_master_switch_off_holds_nothing_and_clears_a_manual_switch() {
        let mut engine = engine(Config::default());
        engine.evaluate(&at(90, false));
        engine.set_manual(true).unwrap();
        assert!(hold(&mut engine, &at(90, false)));

        engine
            .set_config(Config {
                master: false,
                ..engine.config()
            })
            .unwrap();
        assert_eq!(engine.manual(), Override::Automatic);
        assert!(!hold(&mut engine, &at(90, true)));
        assert_eq!(
            engine.set_manual(true),
            Err(Refused::Disabled),
            "a manual switch is refused while the master switch is off"
        );

        // Turned on again, it starts in automatic mode.
        engine
            .set_config(Config {
                master: true,
                ..engine.config()
            })
            .unwrap();
        assert_eq!(engine.manual(), Override::Automatic);
        assert!(!hold(&mut engine, &at(90, false)));
    }

    #[test]
    fn only_the_master_switch_changes_while_it_is_off() {
        let mut engine = Engine::with_backstop_15(Config::default());
        let off = engine.config();
        assert!(!off.master);

        // Every other value is refused, and nothing changes.
        for changed in [
            Config { floor: 40, ..off },
            Config {
                charge_limit_enabled: true,
                ..off
            },
            Config {
                charge_limit: 90,
                ..off
            },
            Config { margin: 8, ..off },
        ] {
            assert_eq!(engine.set_config(changed), Err(Refused::Disabled));
            assert_eq!(engine.config(), off);
        }

        // The same values pass. An out of range one counts as the value it
        // is validated to: a margin of 0 is a margin of 1, a change from 5.
        assert_eq!(engine.set_config(off), Ok(()));
        assert_eq!(
            engine.set_config(Config { margin: 0, ..off }),
            Err(Refused::Disabled)
        );

        // The call that turns it on cannot also edit.
        assert_eq!(
            engine.set_config(Config {
                master: true,
                floor: 40,
                ..off
            }),
            Err(Refused::Disabled)
        );
        assert!(!engine.config().master);
        assert_eq!(
            engine.set_config(Config {
                master: true,
                ..off
            }),
            Ok(())
        );

        // On, everything can change again.
        assert_eq!(
            engine.set_config(Config {
                floor: 40,
                charge_limit_enabled: true,
                ..engine.config()
            }),
            Ok(())
        );
        assert_eq!(engine.config().floor, 40);
    }

    #[test]
    fn the_charge_limit_holds_from_the_level_and_lets_go_a_margin_below() {
        let mut engine = engine(Config {
            charge_limit_enabled: true,
            ..Config::default()
        });
        assert!(!hold(&mut engine, &at(79, false)));
        assert!(hold(&mut engine, &at(80, false)));
        // Between 75 and 80 it keeps holding.
        assert!(hold(&mut engine, &at(76, false)));
        assert!(hold(&mut engine, &at(75, false)));
        // Below 75 it lets go, and does not hold again until 80.
        assert!(!hold(&mut engine, &at(74, false)));
        assert!(!hold(&mut engine, &at(79, false)));
        assert!(hold(&mut engine, &at(80, false)));
    }

    #[test]
    fn a_charge_limit_raised_above_the_battery_lets_the_charge_resume() {
        let mut engine = Engine::with_backstop_15(Config {
            master: true,
            charge_limit_enabled: true,
            charge_limit: 74,
            ..Config::default()
        });
        let at = |level| Inputs {
            plugged: true,
            level,
            apps_open: false,
        };
        // Held at 74 with the battery at 78.
        assert!(engine.evaluate(&at(78)).hold);

        // Raised to 80: the battery is below it, so it charges, though 78 is
        // above 80 less the margin of 5.
        let mut config = engine.config();
        config.charge_limit = 80;
        engine.set_config(config).unwrap();
        let outcome = engine.evaluate(&at(78));
        assert!(!outcome.hold);
        assert_eq!(
            outcome.display,
            Display::Waiting(Waiting::ForChargeLimit(80))
        );
        assert!(!engine.evaluate(&at(79)).hold);
        assert!(engine.evaluate(&at(80)).hold);

        // Once held, the margin applies again: it drifts down to 76 and holds.
        assert!(engine.evaluate(&at(76)).hold);
        assert!(!engine.evaluate(&at(74)).hold);
    }

    #[test]
    fn a_charge_limit_lowered_below_the_battery_holds_at_once() {
        let mut engine = Engine::with_backstop_15(Config {
            master: true,
            charge_limit_enabled: true,
            charge_limit: 80,
            ..Config::default()
        });
        let at = |level| Inputs {
            plugged: true,
            level,
            apps_open: false,
        };
        assert!(!engine.evaluate(&at(76)).hold);
        let mut config = engine.config();
        config.charge_limit = 74;
        engine.set_config(config).unwrap();
        assert!(engine.evaluate(&at(76)).hold);
    }

    #[test]
    fn a_moved_floor_decides_again_and_other_changes_keep_a_hold() {
        let mut engine = Engine::with_backstop_15(Config {
            master: true,
            floor: 25,
            ..Config::default()
        });
        let at = |level| Inputs {
            plugged: true,
            level,
            apps_open: true,
        };
        assert!(engine.evaluate(&at(40)).hold);

        // A change that moves no level keeps the hold: 22 is below the floor
        // of 25 but not below 25 less the margin.
        let mut config = engine.config();
        config.charge_limit_enabled = true;
        engine.set_config(config).unwrap();
        assert!(engine.evaluate(&at(22)).hold);

        // The floor raised above the battery pauses the hold at once.
        let mut config = engine.config();
        config.floor = 50;
        engine.set_config(config).unwrap();
        assert!(!engine.evaluate(&at(22)).hold);
    }

    #[test]
    fn the_charge_limit_waits_for_its_level_and_says_so() {
        let mut engine = engine(Config {
            charge_limit_enabled: true,
            ..Config::default()
        });
        assert_eq!(
            engine.evaluate(&at(60, false)).display,
            Display::Waiting(Waiting::ForChargeLimit(80))
        );
        assert_eq!(engine.evaluate(&at(80, false)).display, Display::On);
    }

    #[test]
    fn a_manual_on_holds_from_the_floor_and_waits_below_it() {
        let mut engine = engine(Config::default());
        engine.evaluate(&at(10, false));
        engine.set_manual(true).unwrap();
        let outcome = engine.evaluate(&at(10, false));
        assert!(!outcome.hold);
        assert_eq!(outcome.display, Display::Waiting(Waiting::ForFloor(25)));

        assert!(!hold(&mut engine, &at(24, false)));
        let outcome = engine.evaluate(&at(25, false));
        assert!(outcome.hold);
        assert_eq!(outcome.display, Display::On);
    }

    #[test]
    fn a_manual_on_pauses_below_the_floor_less_the_margin_and_resumes_at_the_floor() {
        let mut engine = engine(Config::default());
        engine.evaluate(&at(90, false));
        engine.set_manual(true).unwrap();
        assert!(hold(&mut engine, &at(90, false)));
        // It holds down to the floor less the margin, which is 20.
        assert!(hold(&mut engine, &at(25, false)));
        assert!(hold(&mut engine, &at(20, false)));
        // Below that it pauses, and the switch stays armed.
        let outcome = engine.evaluate(&at(19, false));
        assert!(!outcome.hold);
        assert_eq!(outcome.display, Display::Waiting(Waiting::ForFloor(25)));
        assert_eq!(engine.manual(), Override::On);
        // It charges back to the floor before holding again.
        assert!(!hold(&mut engine, &at(24, false)));
        assert!(hold(&mut engine, &at(25, false)));
    }

    #[test]
    fn an_open_app_holds_like_a_manual_on_and_stops_when_it_closes() {
        let mut engine = engine(Config::default());
        assert!(!hold(&mut engine, &at(60, false)));
        assert!(hold(&mut engine, &at(60, true)));
        assert!(!hold(&mut engine, &at(60, false)));
    }

    #[test]
    fn an_open_app_waits_for_the_floor_below_it() {
        let mut engine = engine(Config::default());
        assert_eq!(
            engine.evaluate(&at(10, true)).display,
            Display::Waiting(Waiting::ForFloor(25))
        );
    }

    #[test]
    fn a_manual_on_stays_after_the_app_closes() {
        let mut engine = engine(Config::default());
        engine.evaluate(&at(60, true));
        engine.set_manual(true).unwrap();
        assert!(hold(&mut engine, &at(60, true)));
        assert!(hold(&mut engine, &at(60, false)));
    }

    #[test]
    fn a_manual_off_holds_nothing_whatever_the_apps_and_the_charge_limit_say() {
        let mut engine = engine(Config {
            charge_limit_enabled: true,
            ..Config::default()
        });
        assert!(hold(&mut engine, &at(90, true)));
        engine.set_manual(false).unwrap();
        let outcome = engine.evaluate(&at(90, true));
        assert!(!outcome.hold);
        assert_eq!(outcome.display, Display::Off);
        // An app that opens later does not undo it either.
        assert!(!hold(&mut engine, &at(90, false)));
        assert!(!hold(&mut engine, &at(90, true)));
        assert_eq!(engine.manual(), Override::Off);
    }

    #[test]
    fn reset_returns_to_automatic_and_decides_at_once() {
        let mut engine = engine(Config::default());
        engine.evaluate(&at(60, true));
        engine.set_manual(false).unwrap();
        assert!(!hold(&mut engine, &at(60, true)));
        engine.reset();
        assert_eq!(engine.manual(), Override::Automatic);
        assert!(hold(&mut engine, &at(60, true)));
    }

    #[test]
    fn an_unplug_ends_a_manual_switch_and_a_replug_decides_again() {
        let mut engine = engine(Config::default());
        engine.evaluate(&at(60, true));
        engine.set_manual(false).unwrap();
        assert!(!hold(&mut engine, &at(60, true)));

        let unplugged = Inputs {
            plugged: false,
            level: 60,
            apps_open: true,
        };
        assert_eq!(engine.evaluate(&unplugged).display, Display::Off);
        assert_eq!(engine.manual(), Override::Automatic);
        assert_eq!(
            engine.set_manual(true),
            Err(Refused::Unplugged),
            "a manual switch lasts one connection"
        );

        // The app is still open: the replug holds, at once.
        assert!(hold(&mut engine, &at(60, true)));
    }

    #[test]
    fn a_manual_off_shows_off_with_the_charge_limit_on() {
        let mut engine = engine(Config {
            charge_limit_enabled: true,
            ..Config::default()
        });
        engine.evaluate(&at(90, false));
        engine.set_manual(false).unwrap();
        let outcome = engine.evaluate(&Inputs {
            plugged: true,
            level: 90,
            apps_open: true,
        });
        assert_eq!(outcome.display, Display::Off);
    }

    #[test]
    fn the_triggers_hold_together_and_release_independently() {
        let mut engine = engine(Config {
            charge_limit_enabled: true,
            ..Config::default()
        });
        // The app holds from 25, the charge limit from 80.
        assert!(hold(&mut engine, &at(85, true)));
        // The app closes: the charge limit still holds at 85.
        assert!(hold(&mut engine, &at(85, false)));
        // At 70 the charge limit has let go; the open app holds on its own.
        assert!(!hold(&mut engine, &at(70, false)));
        assert!(hold(&mut engine, &at(70, true)));
    }

    #[test]
    fn the_configuration_is_kept_in_range() {
        let config = Config {
            floor: 5,
            charge_limit: 200,
            margin: 0,
            ..Config::default()
        }
        .validated_for(BACKSTOP);
        assert_eq!(config.margin, 1);
        assert_eq!(config.floor, BACKSTOP + 1);
        assert_eq!(config.charge_limit, 100);

        let config = Config {
            floor: 5,
            margin: 30,
            ..Config::default()
        }
        .validated_for(BACKSTOP);
        assert_eq!(config.margin, 20);
        assert_eq!(config.floor, BACKSTOP + 20);
    }

    #[test]
    fn the_levels_follow_the_backstop_of_the_kernel() {
        let mut engine = Engine::with_backstop(
            Config {
                master: true,
                ..Config::default()
            },
            30,
        );
        // 30 plus the margin of 5.
        assert_eq!(engine.config().floor, 35);
        engine.evaluate(&at(60, true));
        assert!(hold(&mut engine, &at(35, true)));
        assert!(hold(&mut engine, &at(30, true)));
        assert!(!hold(&mut engine, &at(29, true)));

        // A backstop near the top cannot push the levels past 100.
        let high = Config::default().validated_for(98);
        assert_eq!(high.floor, 100);
        assert_eq!(high.charge_limit, 100);
    }

    #[test]
    fn a_floor_below_the_backstop_plus_the_margin_is_raised() {
        let mut engine = engine(Config {
            floor: 16,
            ..Config::default()
        });
        assert_eq!(engine.config().floor, 20);
        engine.evaluate(&at(60, true));
        // It holds down to 15, where the kernel would let go: never below.
        assert!(hold(&mut engine, &at(20, true)));
        assert!(!hold(&mut engine, &at(14, true)));
    }
}
