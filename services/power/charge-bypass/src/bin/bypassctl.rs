//! Talks to charge-bypassd: shows what the bypass does and changes it.

use std::process::ExitCode;

use zbus::blocking::{Connection, Proxy};

/// Prints a line, and ends quietly when nobody reads it anymore, as in
/// `bypassctl launchers | head`.
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write;
        if writeln!(std::io::stdout(), $($arg)*).is_err() {
            std::process::exit(0);
        }
    }};
}

const USAGE: &str = "\
usage: bypassctl [--bus session] COMMAND

  status                 what the bypass does now
  master on|off          the master switch: nothing holds while it is off
  now on|off             hold from the floor, or never hold, until reset,
                         an unplug or the master switch
  reset                  back to automatic mode
  floor LEVEL            hold from this level, for open apps and `now on`
  charge-limit on|off    hold from the charge limit's level, whatever is open
  charge-limit LEVEL     the level of the charge limit
  margin POINTS          how far below a level a hold lasts

  apps                   the chosen apps
  launchers              the apps that can be chosen, by desktop entry id
  add-launcher ID        choose an app by its desktop entry id
  add-app NAME [--unit PATTERN] [--process NAME] [--window APP_ID]...
                         choose an app by hand; the options repeat
  remove-app NAME        stop watching an app
";

use charge_bypass::service::{INTERFACE, NAME, PATH};

type Rule = (String, Vec<String>, Vec<String>, Vec<String>);

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let session = if args.first().map(String::as_str) == Some("--bus") {
        if args.get(1).map(String::as_str) != Some("session") {
            eprintln!("bypassctl: --bus takes session\n\n{USAGE}");
            return ExitCode::from(2);
        }
        args.drain(..2);
        true
    } else {
        false
    };
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print!("{USAGE}");
        return ExitCode::from(u8::from(args.is_empty()) * 2);
    }
    match run(session, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(message)) => {
            eprintln!("bypassctl: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Bus(error)) => {
            eprintln!("bypassctl: {}", describe(&error));
            ExitCode::FAILURE
        }
    }
}

enum Failure {
    Usage(String),
    Bus(zbus::Error),
}

impl From<zbus::Error> for Failure {
    fn from(error: zbus::Error) -> Self {
        Failure::Bus(error)
    }
}

fn describe(error: &zbus::Error) -> String {
    const NOT_RUNNING: &str = "charge-bypassd is not running: this phone's kernel may not hold \
        the charge, or the service is stopped (systemctl status charge-bypassd)";
    match error {
        zbus::Error::MethodError(name, _, _)
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
            ) =>
        {
            NOT_RUNNING.into()
        }
        zbus::Error::MethodError(name, Some(text), _) => format!("{text} ({name})"),
        zbus::Error::MethodError(name, None, _) => name.to_string(),
        other => other.to_string(),
    }
}

fn usage<T>(message: &str) -> Result<T, Failure> {
    Err(Failure::Usage(message.to_string()))
}

fn run(session: bool, args: &[String]) -> Result<(), Failure> {
    let connection = if session {
        Connection::session()?
    } else {
        Connection::system()?
    };
    let bypass = Proxy::new(&connection, NAME, PATH, INTERFACE)?;
    let words: Vec<&str> = args.iter().map(String::as_str).collect();

    match words.as_slice() {
        ["status"] => status(&bypass),
        ["master", on] => {
            bypass.call::<_, _, ()>("SetMaster", &(switch(on)?,))?;
            Ok(())
        }
        ["now", on] => {
            bypass.call::<_, _, ()>("SetManual", &(switch(on)?,))?;
            Ok(())
        }
        ["reset"] => Ok(bypass.call::<_, _, ()>("Reset", &())?),
        ["floor", level] => Ok(bypass.call::<_, _, ()>("SetFloor", &(percent(level)?,))?),
        ["charge-limit", value @ ("on" | "off")] => {
            Ok(bypass.call::<_, _, ()>("SetChargeLimitEnabled", &(switch(value)?,))?)
        }
        ["charge-limit", level] => {
            Ok(bypass.call::<_, _, ()>("SetChargeLimit", &(percent(level)?,))?)
        }
        ["margin", points] => Ok(bypass.call::<_, _, ()>("SetMargin", &(percent(points)?,))?),
        ["apps"] => {
            let apps: Vec<Rule> = bypass.get_property("Apps")?;
            if apps.is_empty() {
                say!("no apps chosen");
            }
            for (name, units, processes, windows) in apps {
                say!("{name}");
                for (way, values) in [("unit", units), ("process", processes), ("window", windows)]
                {
                    for value in values {
                        say!("  {way:8} {value}");
                    }
                }
            }
            Ok(())
        }
        ["launchers"] => {
            let found: Vec<(String, String)> = bypass.call("ListLaunchers", &())?;
            for (id, name) in found {
                say!("{id:50} {name}");
            }
            Ok(())
        }
        ["add-launcher", id] => {
            let name: String = bypass.call("AddDesktopApp", &(id,))?;
            say!("choosing {name}");
            Ok(())
        }
        ["add-app", name, rest @ ..] => {
            let (mut units, mut processes, mut windows) = (Vec::new(), Vec::new(), Vec::new());
            let mut rest = rest.iter();
            while let Some(option) = rest.next() {
                let Some(value) = rest.next() else {
                    return usage(&format!("{option} needs a value"));
                };
                match *option {
                    "--unit" => units.push(value.to_string()),
                    "--process" => processes.push(value.to_string()),
                    "--window" => windows.push(value.to_string()),
                    other => return usage(&format!("unknown option {other}")),
                }
            }
            Ok(bypass.call::<_, _, ()>("AddApp", &(name, units, processes, windows))?)
        }
        ["remove-app", name] => {
            let removed: bool = bypass.call("RemoveApp", &(name,))?;
            say!(
                "{}",
                if removed {
                    "removed"
                } else {
                    "there was no such app"
                }
            );
            Ok(())
        }
        _ => usage(&format!("cannot do {:?}", args.join(" "))),
    }
}

fn switch(word: &str) -> Result<bool, Failure> {
    match word {
        "on" => Ok(true),
        "off" => Ok(false),
        other => usage(&format!("expected on or off, not {other:?}")),
    }
}

fn percent(word: &str) -> Result<u8, Failure> {
    match word.parse::<u8>() {
        Ok(value) if value <= 100 => Ok(value),
        _ => usage(&format!("expected a number from 0 to 100, not {word:?}")),
    }
}

fn status(bypass: &Proxy<'_>) -> Result<(), Failure> {
    let on = |value: bool| if value { "on" } else { "off" };
    let master: bool = bypass.get_property("Master")?;
    let state: String = bypass.get_property("State")?;
    let waiting: u8 = bypass.get_property("WaitingLevel")?;
    let manual: String = bypass.get_property("Manual")?;
    let plugged: bool = bypass.get_property("Plugged")?;
    let level: u8 = bypass.get_property("Level")?;
    let floor: u8 = bypass.get_property("Floor")?;
    let limit_on: bool = bypass.get_property("ChargeLimitEnabled")?;
    let charge_limit: u8 = bypass.get_property("ChargeLimit")?;
    let margin: u8 = bypass.get_property("Margin")?;
    let backstop: u8 = bypass.get_property("Backstop")?;
    let open: Vec<String> = bypass.get_property("OpenApps")?;
    let mode: String = bypass.get_property("Mode")?;

    let bypass_line = match state.as_str() {
        "on" => "holding the charge".to_string(),
        "waiting-floor" => format!("waiting for {waiting}%, the floor"),
        "waiting-charge-limit" => format!("waiting for {waiting}%, the charge limit"),
        _ => "not holding".to_string(),
    };
    say!("master switch  {}", on(master));
    say!("bypass         {bypass_line}");
    say!("manual         {manual}");
    say!(
        "charger        {}, battery {level}%",
        if plugged {
            "connected"
        } else {
            "not connected"
        }
    );
    say!("floor          {floor}%");
    say!(
        "charge limit   {}",
        if limit_on {
            format!("{charge_limit}%")
        } else {
            format!("off ({charge_limit}%)")
        }
    );
    say!("margin         {margin} points");
    say!("kernel floor   {backstop}%");
    say!("mode           {mode}");
    say!(
        "open apps      {}",
        if open.is_empty() {
            "none".to_string()
        } else {
            open.join(", ")
        }
    );
    Ok(())
}
