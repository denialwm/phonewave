# phonewave-pushd

UnifiedPush v2 session D-Bus distributor for Phonewave and Denial, written from
scratch in Rust with no GNOME or KDE dependencies.

`phonewave-pushd` maintains a single persistent WebSocket connection for all
registered apps and wakes them over D-Bus activation when push notifications
arrive. When no apps are registered or push is disabled, it holds no open
network socket.

## D-Bus interfaces

### UnifiedPush v2 (`org.unifiedpush.Distributor2`)

- Bus name: `org.unifiedpush.Distributor.phonewave`
- Object path: `/org/unifiedpush/Distributor`
- Methods: `Register(a{sv}) -> a{sv}`, `Unregister(a{sv}) -> a{sv}`
- Calls `org.unifiedpush.Connector2` (`NewEndpoint`, `Message`, `Unregistered`)
  at `/org/unifiedpush/Connector` on each registered connector's bus name.

Only the modern `Distributor2` / `Connector2` (`DBUS_0.3.0`) interfaces are
implemented.

### Denial Settings management (`org.denialwm.Push1`)

- Bus name: `org.denialwm.Push`
- Object path: `/org/denialwm/Push`
- Properties (read-only, emitting `PropertiesChanged`):
  - `Enabled` (`b`)
  - `Backend` (`s`): `"autopush"` or `"ntfy"`
  - `ServerUrl` (`s`)
  - `HasAuthToken` (`b`)
  - `Connected` (`b`)
  - `Status` (`s`): `"disabled"`, `"idle"`, `"connecting"`, `"connected"`, `"reconnecting"`, `"error"`
  - `LastError` (`s`)
  - `RegistrationCount` (`u`)
  - `Registrations` (`aa{sv}`): `token`, `service`, `description`, `endpoint`, `created_at`, `last_message_at`, `message_count`
- Methods:
  - `Configure(a{sv})`: updates `enabled`, `backend`, `server_url`, `auth_token`, `clear_auth_token`
  - `Revoke(s)`: unregisters a token and notifies its connector
  - `Reconnect()`: forces an upstream reconnect

## Backends

- **Mozilla Autopush** (default, zero-config): `wss://push.services.mozilla.com/`.
  Supports VAPID keys, session `uaid` recovery with automatic endpoint refresh,
  and post-delivery `ack`.
- **ntfy**: `https://ntfy.sh` or any self-hosted server, with optional Bearer
  or Basic auth, random 96-bit topics (`?up=1`), and a single multiplexed
  WebSocket (`?since=` on reconnect).

## Mobile power and network handling

- Sets `TCP_USER_TIMEOUT` and TCP keepalive probes on the upstream socket.
- Watches `org.freedesktop.login1.Manager.PrepareForSleep` to verify the socket
  immediately after `s2idle` resume and takes a short `delay` sleep lock during
  message delivery.
- Watches `org.freedesktop.NetworkManager` state and primary connection changes
  to reconnect immediately across Wi-Fi and cellular (`dmail`) handoffs.

## Files

- Config: `$XDG_CONFIG_HOME/phonewave-pushd/config.toml` (mode `0600`)
- State: `$XDG_STATE_HOME/phonewave-pushd/state.json` (mode `0600`)

## Build and check

```sh
make
make check
```
