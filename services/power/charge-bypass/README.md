# charge-bypass

The charging bypass of a phone whose kernel can hold the battery's charge
while a charger powers the system: the battery stops charging, USB carries
the load. It saves the battery's wear while the phone is plugged in, for
example under a game, or at a chosen charge level.

This directory holds the decision engine, the kernel's side of it, the daemon
that applies it, the command-line tool, the window agent and the packaging.

## The decision engine

`src/lib.rs` does no I/O and keeps no clock. It is given what the daemon saw
(a charger is connected, the charge level, a chosen app is open) and answers whether the kernel should hold now and what the switch
shows. `make check` runs its cases.

### Two modes

In automatic mode the chosen apps and the charge limit decide. A manual switch
pins the answer instead: ON holds, OFF never holds, whatever the apps or the
charge limit say. A pin ends with the reset, with an unplug, or when the master
switch is turned off.

### Triggers

A hold needs a connected charger and the master switch on, and starts at the first look after the conditions are met. There is no wait for the charger: the kernel negotiates its voltage (9 V where the charger offers it) at the plug event itself, and holding the battery does not stop it.

| Trigger | Holds | Lets go |
|---|---|---|
| a manual ON, or a chosen app open (the floor, 25 by default) | at the floor or above | below the floor less the margin; holds again at the floor |
| the charge limit, when on (80 by default) | at the limit or above | below the limit less the margin |

The margin is 5 by default. The switch shows waiting, with the level, while
a trigger that wants to hold is below its level.

While the master switch is off nothing can be changed but the master switch:
the engine refuses the other values, also in the call that turns it on, and
a manual switch. The interface disables the same fields.

The kernel releases every hold below its own backstop level (15 %, the
driver's `charge_hold_floor`), whatever userspace says, so a hold that outlives
its service cannot drain the battery. The configuration keeps the floor and
the charge limit a margin above it.

## Which phones

Nothing here knows a device. A battery can be held when the kernel offers what
a hold needs, and says so by its files (`src/sysfs.rs`):

1. the supply is of type `Battery`, found by type and not by name;
2. its `charge_behaviour` lists `inhibit-charge` and can be written;
3. its `charge_hold_floor` exists and reads 1 to 100: the level below which the
   kernel ignores a hold. The kernel creates the file only on a battery that
   does this, so a hold that outlives its service cannot drain the battery. The
   engine keeps its floor and its charge limit a margin above that level.

A phone that fails any of them is not supported, and the reason is said in
words. The first battery that passes is used; when none does, the reason is the
first battery's.

A charger is connected when a supply that is not a battery is online, by its
`online` file. The supply directory is a parameter, so that the tests use a made
up tree.

## Which apps are open

An app is a rule with up to three ways of being seen, and it is open when any of them is. Focus does not matter at a desk: a game in the background still draws power. On a phone used alone it does, as the next section says.

| Way | Matches | For |
|---|---|---|
| Unit | an active systemd unit, with `*` and `?` (`steam-gamescope@*.service`) | sessions that run as a service, such as the Steam session |
| Process | the kernel's name or the program of the command line, exactly | anything started by anything |
| Window | an app id, ignoring case | apps inside another one, such as an Android app, which only the compositor sees |

Kernel threads and zombies have no command line, so they never match. A unit that is still starting counts as active.

An app with a launcher needs no pattern: its desktop entry gives the program of `Exec` and the app ids (the file name and `StartupWMClass`). A program that only starts another one (`sh`, `env`, `flatpak`) is not used as the process, since it says nothing of what runs afterwards, and the app ids stay. An entry that runs `systemctl start NAME.service` watches that unit instead, since `systemctl` ends at once and the unit is what stays (a `--user` unit is not seen: the daemon asks the system manager). The daemon lists the launchers of every user (`/home/*/.local/share/applications`) before the system ones.

Systemd is asked over D-Bus for the units that match the rules, and no others.

### Alone or with a monitor

Denial runs its mobile shell on the phone's own panel and shows one app at a time: the others are minimized, and a minimized window is paused. With a monitor connected (HDMI, or DisplayPort over USB-C) the phone is used at a desk, where apps stay open and keep drawing whether or not they show. The daemon tells which it is from the display connectors in `/sys/class/drm`: any connector that is not `DSI`, `eDP` or `LVDS` and is `connected` makes it a desk, and it looks again every time it looks at the charger. The bus shows the answer as `Mode` (`mobile` or `desktop`) and `bypassctl status` prints it.

| | Alone (`mobile`) | With a monitor (`desktop`) |
|---|---|---|
| App with a window app id | open while one of its windows is shown; hidden, it is as if it had closed, and the bypass looks again | open while its program runs or a window is open |
| App with only a program | as with a monitor: nothing tells whether it is shown | open while its program runs |
| Unit | open while the unit is active | open while the unit is active |

A unit is never judged by a window, in either mode: a session that runs as a service (Steam's) is not paused with a window, and ends when the service does. An app is judged by its windows only when the compositor says which are shown. When it does not, or the agent is not running, an app is open as at a desk. A phone that turns out to have no display connector at all is taken for a desk too, which is the way that does not end the bypass early.

## The daemon

`charge-bypassd` looks again at every uevent of a power supply or a display connector, which the kernel sends when a charger comes or goes, the charge level or the charge behaviour changes, or a monitor is plugged in. While a charger is connected it also looks every 2 s, which catches what an event would miss and sees the programs and units that nothing announces, at no cost to a battery that the charger powers. Without a charger it waits for the charger's event and does not wake otherwise: nothing else can change what it decides then. Where the uevents cannot be heard it looks every 5 s instead. It asks the engine, writes `charge_behaviour` when the kernel does not already say what the engine wants, and tells its clients what changed.

A phone that fails the capability checks gets a message in the journal and a clean exit, so that systemd does not start the daemon again.

The daemon always leaves charging as usual: when it stops, when it cannot read the battery or the charger, and when systemd cannot be asked about units (the apps that need it are then not seen). A crash cannot do that, so the kernel's own floor stays as the last guard.

The configuration and the chosen apps live in `/var/lib/charge-bypass/settings.conf`, which the daemon writes whole or not at all. A line that cannot be read is skipped and named in the journal.

### On the bus

`org.chargebypass` on the system bus, `/org/chargebypass`, interface `org.chargebypass.Bypass1`.

| | |
|---|---|
| Properties | `Master`, `Floor`, `ChargeLimitEnabled`, `ChargeLimit`, `Margin`, `Manual` (`automatic`, `on`, `off`), `State` (`off`, `waiting-floor`, `waiting-charge-limit`, `on`), `WaitingLevel`, `Plugged`, `Level`, `OpenApps`, `Mode` (`mobile`, `desktop`), `Apps`, `Backstop`. They send `PropertiesChanged`. |
| Settings | `SetMaster`, `SetFloor`, `SetChargeLimitEnabled`, `SetChargeLimit`, `SetMargin`. With the master switch off, only `SetMaster` is accepted: the others fail with `Disabled`. |
| Manual switch | `SetManual(on)`, `Reset()`. `SetManual` fails with `Unplugged` when no charger is connected. |
| Apps | `ListLaunchers()`, `AddDesktopApp(id)`, `AddApp(name, units, processes, app_ids)`, `RemoveApp(name)`. |
| Windows | `SetWindows(windows, shown_known)`, for the agent in the user's session: an array of `(app_id, shown)`, and whether its compositor says which windows are shown. The daemon forgets the windows when the agent leaves the bus, which the bus tells it. |

Reading is open. Every call that changes something asks polkit for `org.chargebypass.configure`, for the caller's bus name.

`bypassctl` is the command line client: `bypassctl status`, `bypassctl master on`, `bypassctl now on`, `bypassctl add-launcher org.example.Game`, and so on. `bypassctl` without arguments lists them all.

### The window agent

An app can be seen by its window, for apps that live inside another one, such as an Android app, which the compositor sees and a process list cannot. The daemon runs for the whole phone and cannot see a user's compositor, so `charge-bypass-windows` runs in the session (`charge-bypass-windows.service`, part of `denial-session.target`) and reports the windows over the bus.

It asks the compositor for `zwlr-foreign-toplevel-management-v1`, which says for each window its app id and whether it is minimized, and reports each app id with whether one of its windows is shown (`SetWindows`): that is what lets the daemon count an app on a phone used alone only while it is shown. A window that has not said is taken as shown. A compositor without that protocol is asked for `ext-foreign-toplevel-list-v1`, which only says that windows are open, and the agent reports them with `shown_known` false: the daemon then takes every open app as shown, as at a desk. The agent tells the daemon again when the daemon comes on the bus, and when the daemon did not answer. A window shows its app id and state as of the compositor's last `done`, so a change told in part is never reported. It ends with the compositor, and a compositor that cannot list windows makes it end cleanly, so systemd does not start it again. The daemon forgets the windows when the agent leaves the bus.

The windows of one session are reported: on a phone with several users, the last agent to report is the one heard.

### Testing it on another machine

`charge-bypassd --bus session --no-polkit --sysfs DIR --proc DIR --state-dir DIR --launchers DIR --homes DIR --drm DIR` serves the session bus from fake trees. `bypassctl --bus session` talks to it.

## Packaging

`make install` puts the three programs (the daemon, `bypassctl` and the window agent), `charge-bypassd.service`, the bus policy, the polkit action and its rule in place, and `image/recipes/charge-bypass` packages them. The service is in the image's preset for every phone and carries `ConditionPathExistsGlob=/sys/class/power_supply/*/charge_hold_floor`, so it starts only where the kernel offers the hold, and `bypassctl` says so when it is not running. The polkit rule lets the members of the `wheel` group change the bypass without a password, from Settings or over ssh. A login over ssh belongs to no logind session, so the rule cannot ask for an active one. The unit keeps `CAP_DAC_READ_SEARCH` to read the launchers in the home directories, which are closed to others.

## License

MIT, as the rest of Phonewave.
