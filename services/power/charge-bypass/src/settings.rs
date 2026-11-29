//! What the daemon keeps between runs: the configuration and the chosen
//! apps, in a file of `key = value` lines.
//!
//! ```text
//! master = true
//! floor = 25
//! charge_limit_enabled = false
//! charge_limit = 80
//! margin = 5
//!
//! [app Steam session]
//! unit = steam-gamescope@*.service
//!
//! [app Firefox]
//! process = firefox
//! window = firefox
//! ```
//!
//! A line that cannot be read is skipped and reported, so that a file that
//! someone edited badly still starts the daemon, with what could be read.

use std::fs;
use std::io;
use std::path::Path;

use crate::Config;
use crate::apps::Rule;

/// The longest name, pattern or id that is kept.
pub const MAX_TEXT: usize = 128;
/// The most windows that an agent can report at once.
pub const MAX_WINDOWS: usize = 256;
/// The most patterns that one rule keeps for each way of being seen.
pub const MAX_PATTERNS: usize = 16;

/// The configuration and the chosen apps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub config: Config,
    pub apps: Vec<Rule>,
}

impl Settings {
    /// Reads `text`, and says what it could not read.
    #[must_use]
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut settings = Self::default();
        let mut problems = Vec::new();
        let mut app: Option<Rule> = None;

        for (number, line) in text.lines().enumerate() {
            let number = number + 1;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(header) = line.strip_prefix('[') {
                finish(&mut app, &mut settings);
                let name = header
                    .strip_suffix(']')
                    .and_then(|h| h.strip_prefix("app "))
                    .map(str::trim);
                match name.filter(|n| valid_text(n)) {
                    Some(name) => {
                        app = Some(Rule {
                            name: name.to_string(),
                            ..Rule::default()
                        });
                    }
                    None => problems.push(format!("line {number}: not an app section: {line}")),
                }
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                problems.push(format!("line {number}: not key = value: {line}"));
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            let ok = match &mut app {
                Some(rule) => rule_value(rule, key, value),
                None => config_value(&mut settings.config, key, value),
            };
            if !ok {
                problems.push(format!("line {number}: cannot use {key} = {value}"));
            }
        }
        finish(&mut app, &mut settings);
        (settings, problems)
    }

    /// The file's text. [`Settings::parse`] reads back what it writes.
    #[must_use]
    pub fn render(&self) -> String {
        let c = &self.config;
        let mut text = format!(
            "# Written by charge-bypassd.\n\
             master = {}\nfloor = {}
charge_limit_enabled = {}
charge_limit = {}\nmargin = {}\n",
            c.master, c.floor, c.charge_limit_enabled, c.charge_limit, c.margin,
        );
        for rule in &self.apps {
            text.push_str(&format!("\n[app {}]\n", rule.name));
            for (key, values) in [
                ("unit", &rule.units),
                ("process", &rule.processes),
                ("window", &rule.app_ids),
            ] {
                for value in values {
                    text.push_str(&format!("{key} = {value}\n"));
                }
            }
        }
        text
    }

    /// Reads the file. A file that is not there is the defaults.
    ///
    /// # Errors
    ///
    /// When the file exists and cannot be read.
    pub fn load(path: &Path) -> io::Result<(Self, Vec<String>)> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Self::parse(&text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((Self::default(), Vec::new())),
            Err(e) => Err(e),
        }
    }

    /// Writes the file whole or not at all.
    ///
    /// # Errors
    ///
    /// When the file cannot be written.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, self.render())?;
        fs::rename(&temporary, path)
    }

    /// Adds an app, in place of the one with the same name.
    pub fn add(&mut self, rule: Rule) {
        match self.apps.iter_mut().find(|r| r.name == rule.name) {
            Some(existing) => *existing = rule,
            None => self.apps.push(rule),
        }
    }

    /// Removes the app with this name, and whether there was one.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.apps.len();
        self.apps.retain(|r| r.name != name);
        self.apps.len() != before
    }
}

fn finish(app: &mut Option<Rule>, settings: &mut Settings) {
    if let Some(rule) = app.take() {
        settings.add(rule);
    }
}

/// Whether `text` can be a name, a pattern or an id: not empty, not long, one
/// line.
#[must_use]
pub fn valid_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_TEXT && !text.chars().any(char::is_control)
}

/// Whether the rule can be kept as it is: a name, at least one way of being
/// seen, and every value in range.
#[must_use]
pub fn valid_rule(rule: &Rule) -> bool {
    let all_valid =
        |values: &[String]| values.len() <= MAX_PATTERNS && values.iter().all(|v| valid_text(v));
    valid_text(&rule.name)
        && !rule.is_empty()
        && all_valid(&rule.units)
        && all_valid(&rule.processes)
        && all_valid(&rule.app_ids)
}

fn config_value(config: &mut Config, key: &str, value: &str) -> bool {
    fn number(value: &str) -> Option<u8> {
        value.parse().ok()
    }
    fn flag(value: &str) -> Option<bool> {
        value.parse().ok()
    }
    match key {
        "master" => flag(value).map(|v| config.master = v),
        "charge_limit_enabled" => flag(value).map(|v| config.charge_limit_enabled = v),
        "floor" => number(value).map(|v| config.floor = v),
        "charge_limit" => number(value).map(|v| config.charge_limit = v),
        "margin" => number(value).map(|v| config.margin = v),
        _ => None,
    }
    .is_some()
}

fn rule_value(rule: &mut Rule, key: &str, value: &str) -> bool {
    let list = match key {
        "unit" => &mut rule.units,
        "process" => &mut rule.processes,
        "window" => &mut rule.app_ids,
        _ => return false,
    };
    if !valid_text(value) || list.len() >= MAX_PATTERNS {
        return false;
    }
    list.push(value.to_string());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn steam() -> Rule {
        Rule {
            name: "Steam session".into(),
            units: names(&["steam-gamescope@*.service"]),
            ..Rule::default()
        }
    }

    fn settings() -> Settings {
        Settings {
            config: Config {
                master: true,
                floor: 30,
                charge_limit_enabled: true,
                charge_limit: 85,
                margin: 7,
            },
            apps: vec![
                steam(),
                Rule {
                    name: "Firefox [beta]".into(),
                    processes: names(&["firefox"]),
                    app_ids: names(&["firefox", "org.mozilla.firefox"]),
                    ..Rule::default()
                },
            ],
        }
    }

    #[test]
    fn what_is_written_is_read_back() {
        let (read, problems) = Settings::parse(&settings().render());
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(read, settings());
    }

    #[test]
    fn an_empty_file_is_the_defaults() {
        let (read, problems) = Settings::parse("");
        assert!(problems.is_empty());
        assert_eq!(read, Settings::default());
        assert!(!read.config.master);
    }

    #[test]
    fn comments_and_blank_lines_are_skipped() {
        let (read, problems) = Settings::parse("# a\n\n   # b\nmaster = true\n");
        assert!(problems.is_empty());
        assert!(read.config.master);
    }

    #[test]
    fn a_bad_line_is_reported_and_the_rest_is_kept() {
        let text = "master = yes\nfloor = 30\nnonsense\nmargin = 300\nunknown = 1\n";
        let (read, problems) = Settings::parse(text);
        assert_eq!(read.config.floor, 30);
        assert!(!read.config.master);
        assert_eq!(read.config.margin, Config::default().margin);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(problems[0].starts_with("line 1:"));
        assert!(problems[1].starts_with("line 3:"));
    }

    #[test]
    fn a_bad_app_section_does_not_swallow_the_next_one() {
        let text = "[app]\nunit = x\n[app Good]\nprocess = good\n";
        let (read, problems) = Settings::parse(text);
        // The first header is bad, and its line `unit = x` is then a config
        // line that means nothing.
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(read.apps.len(), 1);
        assert_eq!(read.apps[0].name, "Good");
    }

    #[test]
    fn a_key_of_the_wrong_section_is_reported() {
        let (read, problems) = Settings::parse("[app A]\nfloor = 30\nprocess = a\n");
        assert_eq!(problems.len(), 1);
        assert_eq!(read.apps[0].processes, ["a"]);
        assert_eq!(read.config.floor, Config::default().floor);
    }

    #[test]
    fn an_app_listed_twice_keeps_the_last() {
        let text = "[app A]\nprocess = one\n[app A]\nprocess = two\n";
        let (read, _) = Settings::parse(text);
        assert_eq!(read.apps.len(), 1);
        assert_eq!(read.apps[0].processes, ["two"]);
    }

    #[test]
    fn adding_replaces_and_removing_says_whether_it_did() {
        let mut s = Settings::default();
        s.add(steam());
        s.add(Rule {
            units: names(&["other.service"]),
            ..steam()
        });
        assert_eq!(s.apps.len(), 1);
        assert_eq!(s.apps[0].units, ["other.service"]);
        assert!(s.remove("Steam session"));
        assert!(!s.remove("Steam session"));
        assert!(s.apps.is_empty());
    }

    #[test]
    fn only_a_whole_rule_is_valid() {
        assert!(valid_rule(&steam()));
        assert!(!valid_rule(&Rule {
            name: String::new(),
            ..steam()
        }));
        assert!(!valid_rule(&Rule {
            name: "empty".into(),
            ..Rule::default()
        }));
        assert!(!valid_rule(&Rule {
            name: "line\nbreak".into(),
            ..steam()
        }));
        assert!(!valid_rule(&Rule {
            processes: names(&[""]),
            ..steam()
        }));
        assert!(!valid_rule(&Rule {
            units: vec!["x".repeat(MAX_TEXT + 1)],
            ..steam()
        }));
        assert!(!valid_rule(&Rule {
            units: vec!["x".to_string(); MAX_PATTERNS + 1],
            ..steam()
        }));
    }

    #[test]
    fn the_file_is_saved_whole_and_loaded() {
        let dir =
            std::env::temp_dir().join(format!("charge-bypass-settings-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.conf");

        let (missing, problems) = Settings::load(&path).unwrap();
        assert_eq!(missing, Settings::default());
        assert!(problems.is_empty());

        settings().save(&path).unwrap();
        assert!(!path.with_extension("tmp").exists());
        let (loaded, problems) = Settings::load(&path).unwrap();
        assert!(problems.is_empty());
        assert_eq!(loaded, settings());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error() {
        let dir =
            std::env::temp_dir().join(format!("charge-bypass-settings-dir-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // A directory in place of the file.
        assert!(Settings::load(&dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
