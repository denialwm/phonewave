//! Tells charge-bypassd which windows are open.
//!
//! A rule of the bypass can name the app id of a window, for apps that live
//! inside another one, such as an Android app, which the compositor sees and
//! a process list cannot. The daemon runs for the whole phone and cannot see
//! the compositor of a user's session, so this runs in that session, lists
//! the windows and reports their app ids over the bus.
//!
//! Each app id is reported with whether one of its windows is shown
//! (`SetWindows`). A compositor that offers
//! `zwlr-foreign-toplevel-management-v1` says which windows are minimized,
//! and on a phone used alone the bypass counts an app only while it is
//! shown. Otherwise the windows come from `ext-foreign-toplevel-list-v1`,
//! which only says that they are open, and the report says that whether they
//! are shown is not known.
//!
//! It ends when the compositor does, and systemd starts it with the next
//! session. The daemon forgets what it said when it leaves the bus.

use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use charge_bypass::service::{INTERFACE, NAME, PATH};
use charge_bypass::windows::Windows;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::{
    self, ExtForeignToplevelHandleV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::{
    self, ExtForeignToplevelListV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::{
    self, ZwlrForeignToplevelHandleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::{
    self, ZwlrForeignToplevelManagerV1,
};

/// How long between tries to tell a daemon that did not answer.
const RETRY: Duration = Duration::from_secs(10);

/// What the daemon is told of the windows: each app id with whether one of
/// its windows is shown, and whether the compositor said which are.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Report {
    windows: Vec<(String, bool)>,
    shown_known: bool,
}

/// What the sender hears.
enum Event {
    /// The windows now.
    Windows(Report),
    /// The daemon came on the bus: it knows nothing of the windows.
    Daemon,
}

struct State {
    windows: Windows,
    /// What was last sent to the sender.
    sent: Option<Report>,
    events: mpsc::Sender<Event>,
    /// The compositor says it will list no more.
    finished: bool,
}

impl State {
    /// Passes on the windows when they are not those last passed on.
    fn tell(&mut self) {
        let now = Report {
            windows: self.windows.states(),
            shown_known: self.windows.knows_visibility(),
        };
        if self.sent.as_ref() != Some(&now) {
            eprintln!("charge-bypass-windows: windows: {now:?}");
            self.sent = Some(now.clone());
            let _ = self.events.send(Event::Windows(now));
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } => {
                state.windows.opened(toplevel.id().protocol_id());
            }
            ext_foreign_toplevel_list_v1::Event::Finished => state.finished = true,
            _ => {}
        }
    }

    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let window = handle.id().protocol_id();
        match event {
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                state.windows.app_id(window, app_id);
            }
            ext_foreign_toplevel_handle_v1::Event::Done => state.windows.done(window),
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                state.windows.closed(window);
                handle.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } => {
                state.windows.opened(toplevel.id().protocol_id());
            }
            zwlr_foreign_toplevel_manager_v1::Event::Finished => state.finished = true,
            _ => {}
        }
    }

    event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let window = handle.id().protocol_id();
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                state.windows.app_id(window, app_id);
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state: states } => {
                state.windows.visible(window, !minimized(&states));
            }
            zwlr_foreign_toplevel_handle_v1::Event::Done => state.windows.done(window),
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                state.windows.closed(window);
                handle.destroy();
            }
            _ => {}
        }
    }
}

/// Whether the `state` array of a window, which holds native-endian `u32`s,
/// has it minimized.
fn minimized(states: &[u8]) -> bool {
    let minimized = u32::from(zwlr_foreign_toplevel_handle_v1::State::Minimized);
    states
        .chunks_exact(4)
        .any(|chunk| u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) == minimized)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("charge-bypass-windows: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let (events, heard) = mpsc::channel();
    let bus = zbus::blocking::Connection::system()
        .map_err(|e| format!("cannot reach the system bus: {e}"))?;
    watch_daemon(&bus, events.clone());
    let sender_bus = bus.clone();
    std::thread::spawn(move || send(&sender_bus, &heard));

    let connection =
        Connection::connect_to_env().map_err(|e| format!("cannot reach the compositor: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)
        .map_err(|e| format!("cannot read the compositor's globals: {e}"))?;
    let handle = queue.handle();
    // The management protocol says which windows are shown. The list says
    // only that they are open, and is the fallback: asking for both would
    // count every window twice. Whichever is bound stays bound by being held.
    let manager = globals
        .bind::<ZwlrForeignToplevelManagerV1, _, _>(&handle, 1..=3, ())
        .ok();
    let list = match manager {
        Some(_) => None,
        None => match globals.bind::<ExtForeignToplevelListV1, _, _>(&handle, 1..=1, ()) {
            Ok(list) => Some(list),
            // A compositor that cannot list its windows never will: ending
            // cleanly keeps systemd from starting this again.
            Err(e) => {
                eprintln!("charge-bypass-windows: the compositor does not list its windows: {e}");
                return Ok(());
            }
        },
    };
    let windows = if manager.is_some() {
        eprintln!("charge-bypass-windows: the compositor says which windows are shown");
        Windows::with_visibility()
    } else {
        eprintln!("charge-bypass-windows: the compositor lists windows but not which are shown");
        Windows::default()
    };

    let mut state = State {
        windows,
        sent: None,
        events,
        finished: false,
    };
    // The compositor announces the windows it has, and then there is news
    // only when one comes or goes: say what there is now, also when it is
    // nothing.
    queue
        .roundtrip(&mut state)
        .map_err(|e| format!("lost the compositor: {e}"))?;
    state.tell();
    let _bound = (manager, list);
    loop {
        queue
            .blocking_dispatch(&mut state)
            .map_err(|e| format!("lost the compositor: {e}"))?;
        if state.finished {
            return Err("the compositor stopped listing windows".into());
        }
        state.tell();
    }
}

/// Tells the sender when the daemon comes on the bus.
fn watch_daemon(bus: &zbus::blocking::Connection, events: mpsc::Sender<Event>) {
    let bus = bus.clone();
    std::thread::spawn(move || {
        let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(&bus) else {
            return;
        };
        let Ok(owners) = dbus.receive_name_owner_changed_with_args(&[(0, NAME)]) else {
            return;
        };
        for owner in owners {
            let appeared = owner.args().is_ok_and(|args| args.new_owner().is_some());
            if appeared && events.send(Event::Daemon).is_err() {
                return;
            }
        }
    });
}

/// Reports the windows to the daemon, and again when it did not hear: it
/// was not running, or it came after.
fn send(bus: &zbus::blocking::Connection, heard: &mpsc::Receiver<Event>) {
    let mut latest: Option<Report> = None;
    let mut told = false;
    let mut complaint = String::new();
    loop {
        match heard.recv_timeout(RETRY) {
            Ok(Event::Windows(windows)) => {
                latest = Some(windows);
                told = false;
            }
            Ok(Event::Daemon) => told = false,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let Some(report) = latest.as_ref().filter(|_| !told) else {
            continue;
        };
        let sent = bus.call_method(
            Some(NAME),
            PATH,
            Some(INTERFACE),
            "SetWindows",
            &(&report.windows, report.shown_known),
        );
        match sent {
            Ok(_) => {
                told = true;
                complaint.clear();
            }
            Err(e) => {
                // Said once, not every try.
                let message = e.to_string();
                if message != complaint {
                    eprintln!("charge-bypass-windows: cannot tell charge-bypassd: {message}");
                    complaint = message;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn array(states: &[zwlr_foreign_toplevel_handle_v1::State]) -> Vec<u8> {
        states
            .iter()
            .flat_map(|state| u32::from(*state).to_ne_bytes())
            .collect()
    }

    #[test]
    fn minimized_is_read_from_the_state_array() {
        use zwlr_foreign_toplevel_handle_v1::State::{Activated, Maximized, Minimized};
        assert!(minimized(&array(&[Minimized])));
        assert!(minimized(&array(&[Maximized, Minimized, Activated])));
        assert!(!minimized(&array(&[Activated, Maximized])));
        assert!(!minimized(&[]));
        // A torn word is not a state.
        assert!(!minimized(&[1, 0, 0]));
    }
}
