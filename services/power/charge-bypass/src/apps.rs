//! Which of the chosen apps is open.
//!
//! An app is a [`Rule`] with up to three ways of being seen:
//!
//! * a systemd unit that is active, for sessions that run as a service
//!   (`steam-gamescope@*.service`);
//! * a process that runs, for programs started by anything at all;
//! * a window with an app id, for apps that live inside another one, such as
//!   an Android app, which the compositor can see and a process list cannot.
//!
//! The rule is open when any of them is, with one exception: on a phone used
//! alone (see [`crate::mode`]) the compositor shows one app at a time and
//! pauses the rest, and a paused app draws nothing. When the compositor says
//! which windows are shown, an app that has a window id is then open only
//! while one of its windows is shown; once it is hidden the bypass looks again
//! as if the app had closed. A unit is always open while it is active, since
//! a session that runs as a service is not paused with a window. With a monitor
//! connected, or when nothing says which windows are shown, an app is open
//! while any of its ways says so: a game in the background still draws power.
//!
//! The module does no waiting. The daemon collects a [`Snapshot`] (the
//! active units, [`processes`], the open windows) and asks [`Rule::is_open`].
//! Rules for apps that have a launcher come from its desktop entry
//! ([`Rule::from_desktop`]), so the user picks an app and does not write
//! patterns.

use std::fs;
use std::path::Path;

/// The proc filesystem.
pub const PROC: &str = "/proc";

/// A running program, as the kernel names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    /// The name the kernel keeps (`comm`), cut at 15 bytes.
    pub comm: String,
    /// The program of the command line (`argv[0]`, without its directory),
    /// which is not cut.
    pub program: String,
}

/// What the daemon saw open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The names of the active units.
    pub units: Vec<String>,
    /// The running programs.
    pub processes: Vec<Process>,
    /// The app ids of the open windows.
    pub app_ids: Vec<String>,
    /// The app ids of the windows that are shown, when the compositor says
    /// which are. `None` when it does not.
    pub shown: Option<Vec<String>>,
    /// The phone is used alone: windows that are not shown are paused.
    pub mobile: bool,
}

/// An app the user chose, and how to tell that it is open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rule {
    /// What the user sees.
    pub name: String,
    /// Unit names that mean the app is open. `*` and `?` match as in a shell.
    pub units: Vec<String>,
    /// Program names that mean the app is open, exactly, against the kernel's
    /// name and the program of the command line.
    pub processes: Vec<String>,
    /// Window app ids that mean the app is open, ignoring case.
    pub app_ids: Vec<String>,
}

impl Rule {
    /// Whether the snapshot shows the app open.
    pub fn is_open(&self, seen: &Snapshot) -> bool {
        let unit = self
            .units
            .iter()
            .any(|pattern| seen.units.iter().any(|unit| glob(pattern, unit)));
        // A phone alone pauses what is not shown: the window says whether the
        // app draws, and the process says nothing more. An app with no window
        // id to look for is judged as at a desk.
        let by_window = match &seen.shown {
            Some(shown) if seen.mobile && !self.app_ids.is_empty() => Some(shown),
            _ => None,
        };
        if let Some(shown) = by_window {
            return unit || self.shows_in(shown);
        }
        unit || self.runs_in(&seen.processes) || self.shows_in(&seen.app_ids)
    }

    /// Whether one of the programs runs.
    fn runs_in(&self, processes: &[Process]) -> bool {
        self.processes.iter().any(|name| {
            processes
                .iter()
                .any(|p| p.comm == *name || p.program == *name)
        })
    }

    /// Whether one of the window app ids is among those given.
    fn shows_in(&self, app_ids: &[String]) -> bool {
        self.app_ids
            .iter()
            .any(|id| app_ids.iter().any(|window| window.eq_ignore_ascii_case(id)))
    }

    /// The rule that a launcher's desktop entry implies, or `None` for an
    /// entry that is not an app the user can start.
    ///
    /// `id` is the file name without `.desktop` (`org.example.Game`). It is
    /// what a Wayland client uses as its app id, together with the entry's
    /// `StartupWMClass`. The program of `Exec` is the process to look for,
    /// unless it only starts another one (a shell, `env`, `flatpak`), which
    /// says nothing of what runs afterwards. An `Exec` that starts a system
    /// unit (`systemctl start name.service`) names the unit instead, since
    /// `systemctl` ends at once and the unit is what stays.
    pub fn from_desktop(id: &str, text: &str) -> Option<Self> {
        let entry = desktop_entry(text);
        if entry.get("Type")? != "Application" {
            return None;
        }
        if entry.get("Hidden").is_some_and(|v| v == "true") {
            return None;
        }

        let mut rule = Rule {
            name: entry.get("Name").cloned().unwrap_or_else(|| id.to_string()),
            app_ids: vec![id.to_string()],
            ..Rule::default()
        };
        if let Some(class) = entry.get("StartupWMClass")
            && !class.is_empty()
            && !class.eq_ignore_ascii_case(id)
        {
            rule.app_ids.push(class.clone());
        }
        match entry.get("Exec").map(|exec| launch_of(exec)) {
            Some(Launch::Process(program)) => rule.processes.push(program),
            Some(Launch::Unit(unit)) => rule.units.push(unit),
            Some(Launch::Nothing) | None => {}
        }
        Some(rule)
    }

    /// Whether the rule can ever see an app open.
    pub fn is_empty(&self) -> bool {
        self.units.is_empty() && self.processes.is_empty() && self.app_ids.is_empty()
    }
}

/// The apps that the launchers in `dirs` start, by desktop entry id and
/// sorted by name. A launcher that is hidden from menus is left out, and an
/// id found in more than one directory is read from the first.
pub fn launchers(dirs: &[&Path]) -> Vec<(String, Rule)> {
    let mut found: Vec<(String, Rule)> = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = file.strip_suffix(".desktop") else {
                continue;
            };
            if found.iter().any(|(known, _)| known == id) {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            if desktop_entry(&text)
                .get("NoDisplay")
                .is_some_and(|v| v == "true")
            {
                continue;
            }
            if let Some(rule) = Rule::from_desktop(id, &text) {
                found.push((id.to_string(), rule));
            }
        }
    }
    found.sort_by(|a, b| {
        a.1.name
            .to_lowercase()
            .cmp(&b.1.name.to_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    found
}

/// Whether any rule is open, and which.
pub fn open<'a>(rules: &'a [Rule], seen: &Snapshot) -> Vec<&'a Rule> {
    rules.iter().filter(|rule| rule.is_open(seen)).collect()
}

/// The unit patterns of every rule, for asking systemd only about them.
pub fn unit_patterns(rules: &[Rule]) -> Vec<&str> {
    let mut patterns: Vec<&str> = rules
        .iter()
        .flat_map(|rule| rule.units.iter().map(String::as_str))
        .collect();
    patterns.sort_unstable();
    patterns.dedup();
    patterns
}

/// The programs that run under `root` (`/proc`): every process with a command
/// line. Kernel threads and zombies have none and are left out, since neither
/// is an app.
pub fn processes(root: &Path) -> Vec<Process> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let dir = entry.path();
        // A process that exits while it is read is not there anymore.
        let Ok(cmdline) = fs::read(dir.join("cmdline")) else {
            continue;
        };
        let argv0 = cmdline.split(|&b| b == 0).next().unwrap_or_default();
        if argv0.is_empty() {
            continue;
        }
        let Ok(comm) = fs::read_to_string(dir.join("comm")) else {
            continue;
        };
        let argv0 = String::from_utf8_lossy(argv0);
        found.push(Process {
            comm: comm.trim_end().to_string(),
            program: argv0.rsplit('/').next().unwrap_or_default().to_string(),
        });
    }
    found
}

/// Whether `text` matches `pattern`, where `*` stands for any run of
/// characters and `?` for any one.
pub fn glob(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    // Where the last `*` stands, and where the text was when it did.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            // Let the last `*` take one more character.
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// The keys of the `[Desktop Entry]` group, without the translated ones.
fn desktop_entry(text: &str) -> std::collections::HashMap<String, String> {
    let mut entry = std::collections::HashMap::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            inside = line == "[Desktop Entry]";
            continue;
        }
        if !inside {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            // `Name[pt_BR]` is a translation of `Name`.
            if !key.contains('[') {
                entry.insert(key.to_string(), value.trim().to_string());
            }
        }
    }
    entry
}

/// What an `Exec` line starts, as far as it can be seen later.
#[derive(Debug, PartialEq, Eq)]
enum Launch {
    /// A program that keeps running under its name.
    Process(String),
    /// A system unit that systemd starts.
    Unit(String),
    /// A program that only starts another one, or a unit of a user manager,
    /// which this daemon cannot see.
    Nothing,
}

fn launch_of(exec: &str) -> Launch {
    let words = split_words(exec);
    let mut words = words.iter().map(String::as_str);
    let Some(program) = words.find(|word| !is_assignment(word) && *word != "env") else {
        return Launch::Nothing;
    };
    let name = program.rsplit('/').next().unwrap_or_default();
    if name == "systemctl" {
        return unit_of(words);
    }
    const LAUNCHERS: [&str; 8] = [
        "sh",
        "bash",
        "dash",
        "zsh",
        "flatpak",
        "snap",
        "xdg-open",
        // Droidloom's `droidloomctl launch PACKAGE` ends once the Android
        // app is started; the app's window says it is open.
        "droidloomctl",
    ];
    if name.is_empty() || name.starts_with('%') || LAUNCHERS.contains(&name) {
        Launch::Nothing
    } else {
        Launch::Process(name.to_string())
    }
}

/// The unit that `systemctl [options] start UNIT` starts, from the words
/// after `systemctl`.
fn unit_of<'a>(words: impl Iterator<Item = &'a str>) -> Launch {
    let mut verb = None;
    for word in words {
        if word == "--user" {
            return Launch::Nothing;
        }
        if word.starts_with('-') || word.starts_with('%') {
            continue;
        }
        match verb {
            None if matches!(word, "start" | "restart" | "try-restart") => verb = Some(word),
            None => return Launch::Nothing,
            Some(_) => {
                // systemctl adds the suffix of a service to a bare name.
                let unit = if word.contains('.') {
                    word.to_string()
                } else {
                    format!("{word}.service")
                };
                return Launch::Unit(unit);
            }
        }
    }
    Launch::Nothing
}

/// `NAME=value`, as `env` and a shell take before a command.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The words of a line, with double quotes grouping and a backslash quoting
/// the next character inside them.
fn split_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn process(comm: &str, program: &str) -> Process {
        Process {
            comm: comm.to_string(),
            program: program.to_string(),
        }
    }

    fn steam() -> Rule {
        Rule {
            name: "Steam session".into(),
            units: names(&["steam-gamescope@*.service"]),
            ..Rule::default()
        }
    }

    #[test]
    fn a_glob_matches_the_way_a_shell_does() {
        assert!(glob(
            "steam-gamescope@*.service",
            "steam-gamescope@tty2.service"
        ));
        assert!(glob(
            "steam-gamescope@*.service",
            "steam-gamescope@.service"
        ));
        assert!(glob("a?c", "abc"));
        assert!(glob("*", ""));
        assert!(glob("*a*b*", "xxaxxbxx"));
        assert!(glob("exact.service", "exact.service"));

        assert!(!glob(
            "steam-gamescope@*.service",
            "steam-gamescope@tty2.socket"
        ));
        assert!(!glob("a?c", "ac"));
        assert!(!glob("exact.service", "exact.services"));
        assert!(!glob("", "x"));
        // Backtracking: the first `a.` is not the one that matches.
        assert!(glob("*a.b", "a.a.b"));
        assert!(!glob("*a.b", "a.a.c"));
    }

    #[test]
    fn an_active_unit_opens_the_rule_and_none_closes_it() {
        let mut seen = Snapshot::default();
        assert!(!steam().is_open(&seen));

        seen.units = names(&["dbus.service", "steam-gamescope@tty2.service"]);
        assert!(steam().is_open(&seen));

        seen.units = names(&["dbus.service", "denial.service"]);
        assert!(!steam().is_open(&seen));
    }

    #[test]
    fn a_process_opens_the_rule_by_either_of_its_names() {
        let rule = Rule {
            processes: names(&["retroarch", "emulationstation-long-name"]),
            ..Rule::default()
        };
        let mut seen = Snapshot {
            processes: vec![process("bash", "bash"), process("retroarch", "retroarch")],
            ..Snapshot::default()
        };
        assert!(rule.is_open(&seen));

        // The kernel cuts its name at 15 bytes. The command line does not.
        seen.processes = vec![process("emulationstation", "emulationstation-long-name")];
        assert!(rule.is_open(&seen));

        // Only whole names count.
        seen.processes = vec![process("retroarch-helper", "retroarch-helper")];
        assert!(!rule.is_open(&seen));
    }

    #[test]
    fn a_window_opens_the_rule_whatever_the_case() {
        let rule = Rule {
            app_ids: names(&["com.example.Game"]),
            ..Rule::default()
        };
        let mut seen = Snapshot {
            app_ids: names(&["com.example.game"]),
            ..Snapshot::default()
        };
        assert!(rule.is_open(&seen));
        seen.app_ids = names(&["com.example.Gamer"]);
        assert!(!rule.is_open(&seen));
    }

    #[test]
    fn any_one_way_is_enough() {
        let rule = Rule {
            units: names(&["game.service"]),
            processes: names(&["game"]),
            app_ids: names(&["game"]),
            ..Rule::default()
        };
        let one = |seen: Snapshot| rule.is_open(&seen);
        assert!(one(Snapshot {
            units: names(&["game.service"]),
            ..Snapshot::default()
        }));
        assert!(one(Snapshot {
            processes: vec![process("game", "game")],
            ..Snapshot::default()
        }));
        assert!(one(Snapshot {
            app_ids: names(&["game"]),
            ..Snapshot::default()
        }));
        assert!(!one(Snapshot::default()));
    }

    /// An app that runs as a process and has a window.
    fn browser() -> Rule {
        Rule {
            name: "Browser".into(),
            processes: names(&["browser"]),
            app_ids: names(&["browser"]),
            ..Rule::default()
        }
    }

    /// What a phone alone sees when the browser runs and its window is not
    /// among those shown.
    fn hidden(mobile: bool) -> Snapshot {
        Snapshot {
            processes: vec![process("browser", "browser")],
            app_ids: names(&["browser"]),
            shown: Some(Vec::new()),
            mobile,
            ..Snapshot::default()
        }
    }

    #[test]
    fn a_phone_alone_counts_an_app_only_while_its_window_is_shown() {
        let rule = browser();
        let mut seen = hidden(true);
        assert!(!rule.is_open(&seen));
        seen.shown = Some(names(&["Browser"]));
        assert!(rule.is_open(&seen));
        // Another app's window says nothing of this one.
        seen.shown = Some(names(&["other"]));
        assert!(!rule.is_open(&seen));
    }

    #[test]
    fn a_desk_counts_an_app_that_runs_whether_or_not_it_is_shown() {
        assert!(browser().is_open(&hidden(false)));
        let mut seen = hidden(false);
        seen.processes.clear();
        // An open window is enough too.
        assert!(browser().is_open(&seen));
        seen.app_ids.clear();
        assert!(!browser().is_open(&seen));
    }

    #[test]
    fn without_a_word_of_which_windows_are_shown_it_is_judged_as_at_a_desk() {
        let mut seen = hidden(true);
        seen.shown = None;
        assert!(browser().is_open(&seen));
    }

    #[test]
    fn an_app_without_a_window_id_is_judged_as_at_a_desk() {
        let rule = Rule {
            processes: names(&["steam"]),
            ..Rule::default()
        };
        let seen = Snapshot {
            processes: vec![process("steam", "steam")],
            shown: Some(Vec::new()),
            mobile: true,
            ..Snapshot::default()
        };
        assert!(rule.is_open(&seen));
    }

    #[test]
    fn a_unit_is_open_while_it_is_active_in_any_mode() {
        let rule = Rule {
            units: names(&["steam-gamescope@*.service"]),
            app_ids: names(&["steam"]),
            ..Rule::default()
        };
        let mut seen = Snapshot {
            units: names(&["steam-gamescope@steam.service"]),
            shown: Some(Vec::new()),
            mobile: true,
            ..Snapshot::default()
        };
        assert!(rule.is_open(&seen));
        seen.mobile = false;
        assert!(rule.is_open(&seen));
        seen.units.clear();
        assert!(!rule.is_open(&seen));
    }

    #[test]
    fn an_empty_rule_is_never_open() {
        let seen = Snapshot {
            units: names(&["a.service"]),
            processes: vec![process("a", "a")],
            app_ids: names(&["a"]),
            shown: Some(names(&["a"])),
            mobile: true,
        };
        assert!(Rule::default().is_empty());
        assert!(!Rule::default().is_open(&seen));
    }

    #[test]
    fn open_lists_the_rules_that_are() {
        let rules = [
            steam(),
            Rule {
                name: "Retro".into(),
                processes: names(&["retroarch"]),
                ..Rule::default()
            },
        ];
        let seen = Snapshot {
            processes: vec![process("retroarch", "retroarch")],
            ..Snapshot::default()
        };
        let names: Vec<_> = open(&rules, &seen).iter().map(|r| r.name.clone()).collect();
        assert_eq!(names, ["Retro"]);
        assert!(open(&rules, &Snapshot::default()).is_empty());
    }

    #[test]
    fn the_unit_patterns_are_listed_once() {
        let rules = [
            steam(),
            steam(),
            Rule {
                units: names(&["game.service"]),
                ..Rule::default()
            },
        ];
        assert_eq!(
            unit_patterns(&rules),
            ["game.service", "steam-gamescope@*.service"]
        );
    }

    const GAME: &str = "\
[Desktop Entry]
Type=Application
Name=Space Game
Name[pt_BR]=Jogo Espacial
Exec=/usr/bin/spacegame --fullscreen %U
StartupWMClass=SpaceGameWindow

[Desktop Action new]
Name=New game
Exec=other-program
";

    #[test]
    fn a_desktop_entry_gives_its_program_and_app_ids() {
        let rule = Rule::from_desktop("org.example.SpaceGame", GAME).unwrap();
        assert_eq!(rule.name, "Space Game");
        assert_eq!(rule.processes, ["spacegame"]);
        assert_eq!(rule.app_ids, ["org.example.SpaceGame", "SpaceGameWindow"]);
        assert!(rule.units.is_empty());
    }

    #[test]
    fn an_action_group_does_not_leak_into_the_entry() {
        let rule = Rule::from_desktop("a", GAME).unwrap();
        assert!(!rule.processes.contains(&"other-program".to_string()));
        assert_eq!(rule.name, "Space Game");
    }

    #[test]
    fn a_wm_class_equal_to_the_id_is_not_listed_twice() {
        let text = "[Desktop Entry]\nType=Application\nExec=x\nStartupWMClass=APP\n";
        let rule = Rule::from_desktop("app", text).unwrap();
        assert_eq!(rule.app_ids, ["app"]);
    }

    #[test]
    fn an_entry_without_a_name_is_named_after_its_id() {
        let rule = Rule::from_desktop("nameless", "[Desktop Entry]\nType=Application\n").unwrap();
        assert_eq!(rule.name, "nameless");
        assert!(rule.processes.is_empty());
    }

    #[test]
    fn what_is_not_an_app_gives_no_rule() {
        assert!(Rule::from_desktop("x", "[Desktop Entry]\nType=Link\nURL=a\n").is_none());
        assert!(Rule::from_desktop("x", "[Desktop Entry]\nName=No type\n").is_none());
        assert!(
            Rule::from_desktop("x", "[Desktop Entry]\nType=Application\nHidden=true\n").is_none()
        );
        assert!(Rule::from_desktop("x", "").is_none());
    }

    #[test]
    fn the_program_skips_what_only_starts_another_one() {
        let process = |name: &str| Launch::Process(name.into());
        assert_eq!(launch_of("game"), process("game"));
        assert_eq!(launch_of("/opt/game/bin/game %f"), process("game"));
        assert_eq!(launch_of("env FOO=1 BAR=2 game"), process("game"));
        assert_eq!(launch_of("FOO=1 game"), process("game"));
        assert_eq!(launch_of("\"/opt/my game/run\" --x"), process("run"));
        assert_eq!(launch_of("gamescope -f -- steam"), process("gamescope"));

        assert_eq!(launch_of("sh -c 'game'"), Launch::Nothing);
        assert_eq!(launch_of("flatpak run org.example.Game"), Launch::Nothing);
        assert_eq!(launch_of("env FOO=1 bash -c game"), Launch::Nothing);
        assert_eq!(launch_of(""), Launch::Nothing);
        assert_eq!(launch_of("%U"), Launch::Nothing);
    }

    #[test]
    fn a_command_that_starts_a_unit_names_the_unit() {
        let unit = |name: &str| Launch::Unit(name.into());
        assert_eq!(
            launch_of("systemctl start --no-block steam-gamescope@steam.service"),
            unit("steam-gamescope@steam.service")
        );
        assert_eq!(
            launch_of("/usr/bin/systemctl start game"),
            unit("game.service")
        );
        assert_eq!(
            launch_of("systemctl --no-block restart a.service"),
            unit("a.service")
        );
        assert_eq!(
            launch_of("systemctl start game.target"),
            unit("game.target")
        );

        // Not a start, a unit of a user manager, or nothing to start.
        assert_eq!(launch_of("systemctl stop game.service"), Launch::Nothing);
        assert_eq!(
            launch_of("systemctl --user start game.service"),
            Launch::Nothing
        );
        assert_eq!(launch_of("systemctl start"), Launch::Nothing);
        assert_eq!(launch_of("systemctl"), Launch::Nothing);
    }

    #[test]
    fn an_android_app_is_seen_by_its_window_and_not_by_its_launcher() {
        assert_eq!(
            launch_of(
                "/usr/bin/droidloomctl launch com.discord --component \
                 com.discord/com.discord.main.MainDefault --user 0"
            ),
            Launch::Nothing
        );
        let text = "[Desktop Entry]\nType=Application\nName=Discord\n\
                    Exec=/usr/bin/droidloomctl launch com.discord --user 0\n\
                    StartupWMClass=com.discord\n";
        let rule = Rule::from_desktop("droidloom-d54b", text).unwrap();
        assert!(rule.processes.is_empty());
        assert!(rule.units.is_empty());
        assert_eq!(rule.app_ids, ["droidloom-d54b", "com.discord"]);
    }

    #[test]
    fn a_desktop_entry_that_starts_a_unit_watches_the_unit() {
        let text = "[Desktop Entry]\nType=Application\nName=Steam (gamescope DRM)\n\
                    Exec=systemctl start --no-block steam-gamescope@steam.service\n";
        let rule = Rule::from_desktop("steam-gamescope", text).unwrap();
        assert_eq!(rule.units, ["steam-gamescope@steam.service"]);
        assert!(rule.processes.is_empty());
        assert_eq!(rule.app_ids, ["steam-gamescope"]);
    }

    #[test]
    fn words_split_on_blanks_and_keep_quoted_ones() {
        assert_eq!(split_words("a  b\tc"), ["a", "b", "c"]);
        assert_eq!(split_words("\"a b\" c"), ["a b", "c"]);
        assert_eq!(split_words("\"a \\\"b\\\"\""), ["a \"b\""]);
        assert_eq!(split_words("\"\" a"), ["", "a"]);
        assert!(split_words("   ").is_empty());
    }

    /// A made up `/proc`, removed when it goes.
    struct Proc {
        root: std::path::PathBuf,
    }

    impl Proc {
        fn new() -> Self {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "charge-bypass-proc-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn process(&self, pid: &str, comm: &str, cmdline: &[u8]) -> &Self {
            let dir = self.root.join(pid);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            fs::write(dir.join("cmdline"), cmdline).unwrap();
            self
        }
    }

    impl Drop for Proc {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn processes_are_read_from_the_proc_filesystem() {
        let proc = Proc::new();
        proc.process("101", "retroarch", b"/usr/bin/retroarch\0--fullscreen\0")
            .process("102", "emulationstatio", b"emulationstation-long-name\0")
            .process("103", "python3", b"python3\0game.py\0");
        // Not processes: a kernel thread, a zombie, files and other numbers.
        proc.process("2", "kthreadd", b"")
            .process("104", "zombie", b"");
        fs::write(proc.root.join("uptime"), "1 1\n").unwrap();
        fs::create_dir_all(proc.root.join("self")).unwrap();
        fs::create_dir_all(proc.root.join("12ab")).unwrap();

        let mut found = processes(&proc.root);
        found.sort_by(|a, b| a.comm.cmp(&b.comm));
        assert_eq!(
            found,
            [
                process("emulationstatio", "emulationstation-long-name"),
                process("python3", "python3"),
                process("retroarch", "retroarch"),
            ]
        );
    }

    #[test]
    fn a_process_that_has_no_comm_is_skipped() {
        let proc = Proc::new();
        let dir = proc.root.join("7");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("cmdline"), b"gone\0").unwrap();
        assert!(processes(&proc.root).is_empty());
    }

    #[test]
    fn a_missing_proc_has_no_processes() {
        assert!(processes(Path::new("/nonexistent/proc")).is_empty());
    }

    #[test]
    fn launchers_are_listed_by_name_without_the_hidden_ones() {
        let one = Proc::new();
        let two = Proc::new();
        let write = |dir: &Proc, file: &str, text: &str| {
            fs::write(dir.root.join(file), text).unwrap();
        };
        write(
            &one,
            "zeta.desktop",
            "[Desktop Entry]\nType=Application\nName=Zeta\nExec=zeta\n",
        );
        write(
            &one,
            "alpha.desktop",
            "[Desktop Entry]\nType=Application\nName=alpha\nExec=alpha\n",
        );
        write(
            &one,
            "menu.desktop",
            "[Desktop Entry]\nType=Application\nName=Hidden\nNoDisplay=true\nExec=h\n",
        );
        write(
            &one,
            "link.desktop",
            "[Desktop Entry]\nType=Link\nName=Link\n",
        );
        write(&one, "notes.txt", "not an entry");
        // The same id in a later directory is the same app.
        write(
            &two,
            "zeta.desktop",
            "[Desktop Entry]\nType=Application\nName=Other Zeta\nExec=other\n",
        );
        write(
            &two,
            "beta.desktop",
            "[Desktop Entry]\nType=Application\nName=Beta\nExec=beta\n",
        );

        let found = launchers(&[&one.root, &two.root, Path::new("/nonexistent")]);
        let listed: Vec<_> = found
            .iter()
            .map(|(id, rule)| (id.as_str(), rule.name.as_str()))
            .collect();
        assert_eq!(
            listed,
            [("alpha", "alpha"), ("beta", "Beta"), ("zeta", "Zeta")]
        );
        assert_eq!(found[2].1.processes, ["zeta"]);
    }

    #[test]
    fn the_real_proc_lists_this_test() {
        let own = std::env::current_exe().unwrap();
        let program = own.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            processes(Path::new(PROC))
                .iter()
                .any(|p| p.program == program)
        );
    }
}
