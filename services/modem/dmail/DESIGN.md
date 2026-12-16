# dmail design

MVP on `aston`: SMS, mobile data with a toggle and the network type (2G to
5G), and calls over 2G/3G.

Approved on 2026-10-21. Sources: the hand-run bring-up on devices23 (QMI
sequences below) and checks on devices39 on 2026-10-21. "To verify" marks what
needs the modem running.

## Inside

One process, in Rust 2024 with zbus 5 and async-io, like hapticd.

| Module | Job |
|---|---|
| `qrtr` | AF_QIPCRTR sockets, service lookup, services appearing and leaving |
| `qmi` | 7-byte header and TLV codec, one client per service, transaction ids, indications |
| `modem` | the device's `modem-setup`, crash-loop guard, DMS online |
| `sim` | UIM card status, provisioning sessions, PIN |
| `network` | NAS registration, network type, signal, operator |
| `data` | DPM, WDA, WDS, reconnect, rmnet link, addresses, routes and DNS |
| `sms` | WMS, PDU codec, multipart, delivery reports, message store |
| `voice` | call events, dial, answer, end, DTMF |
| `bus` | the D-Bus interfaces |
| `config` | device file, settings |
| `clock` | when something happened, whatever the clock is set to later |

Message layouts are written by hand for the messages dmail uses, with libqmi's
definitions as the reference, the way `qmi-tools` does it. No libqmi, no
libqrtr.

Indications drive everything. No polling loops: the modem wakes the SoC only
for registration changes, signal crossing a threshold, data status, SMS and
calls. The one exception is the short wait while a modem that just
started is not ready yet (Boot).

The MVP runs as root under systemd sandboxing: `modem-setup`
needs it, the rmnet link needs CAP_NET_ADMIN, and it opens QRTR sockets.

## Boot

1. If `/usr/lib/dmail/modem-setup` exists, dmail runs it and waits. It comes
   with dmail (`packaging/modem-setup`) and does what a modem needs before
   it answers, first waiting up to 30 s for the modem's driver to bind.
   Exit 0 means the services will appear. A failure, or no
   exit within 60 s, sets State to `failed`; its output goes to the journal.
   No script: dmail goes straight on. Aston has one, roadstr has none.
   On SM7250 it also keeps the ADSP offline while the modem boots the
   WCN3990's WLAN firmware and starts it once WLFW is up (Pixel 5a,
   issue #10).
2. dmail waits for the QRTR services it uses: DMS, UIM, NAS, WDS, WMS, DPM,
   WDA, Voice. Not all of them within 30 s: `failed`.
3. DMS: operating mode online.
4. NAS: usage data-centric, voice over 2G/3G preferred, until the modem
   restarts. The carrier profile the modem picks (Iliad's VoLTE one on aston)
   makes it voice-centric with VoLTE preferred. While IMS is not running, the
   network then rejects packet service with cause 7 about a minute after each
   LTE attach. Data-centric it stays attached (aston, 2026-10-21). The profile
   loads only once the SIM opens, after the PIN, and sets VoLTE preferred
   again, so dmail follows NAS selection preference indications and sets
   data-centric whenever the modem changes it. With the profile's setting a
   circuit-switched call's return to LTE drew cause 7 45 s later; data-centric
   it did not, and the call rang after 4 s instead of 12 (aston, 2026-10-21).
   While IMS is registered dmail sets voice-centric with VoLTE preferred
   instead: see VoLTE.
5. UIM: open the primary provisioning session on the chosen slot's SIM
   (`Modem1.SimSlot`, see Dual SIM). If PIN1 is enabled and not verified,
   State is `locked` until `UnlockPin`. One attempt per call, retries
   reported, the PIN never stored. dmail follows the modem's card status
   indications, so a PIN entered elsewhere, or a SIM taken out or put in,
   shows too. A card the modem has not detected yet, or a session that does
   not open yet, waits for the next indication.
6. NAS registers by itself. dmail registers for the indications it needs.

**Not ready yet.** Right after its services appear, the modem answers some
requests with "not ready": QMI errors InformationUnavailable (0x4a),
DeviceNotReady (0x34) and UimUninitialized (0x25). dmail asks again every
0.5 s, for at most 20 s. Any other error, no answer within 10 s, or the modem
going away ends the wait. Steps 3 and 4 and the indication requests repeat as
one: each is safe to repeat. On aston after a cold boot (2026-10-21): the
operating mode answered 0x4a 1.5 s after the modem came up and was ready
0.5 s later; listing the SIM's stored SMS as the SIM became ready answered 0x34
for 2.5 s. Before this, dmail took the first 0x4a as fatal and stayed
`failed` until restarted by hand.

**Failed.** `failed` is for what waiting does not fix: `modem-setup`
failing, services missing after 30 s, any other QMI error, the modem going
away 3 times in 10 minutes. The cause goes to the journal. dmail stays on the
bus and follows the name service: when one of its services registers again,
because the modem restarted by kernel recovery or by hand, it starts over
from step 1.

`modem-setup` must be safe to run again with the modem up: it then exits 0 and
changes nothing. Daemons it needs, such as rmtfs and tqftpserv, run as their
own units that it starts. Started from the script itself they would live in
dmail's cgroup and die with dmail, taking the modem down.

The script turns remoteproc recovery and coredumps off, stopping a crashed
modem first. Where the device tree has an IPA, it waits for its driver,
binding it once more where it probed before its firmware was there: IPA
coming up after the modem reset the Xiaomi 17. Where the kernel's
project-info gives a `feature_map`, it writes the record the device file
names (`[modem.feature_map]`, below) there before a modem start; without it
the OnePlus 15's modem has no IMEI. Where the device tree gives the modem
rmtfs memory it starts rmtfs, read-only on the phone's own EFS partitions,
and tqftpserv, and waits until rmtfs serves. Then it starts the modem.

Modem crash: QRTR reports the services gone, also while the modem is still
coming up. With recovery off the kernel leaves a crashed modem's services
registered, so dmail also waits on the modem remoteproc's `state`, which the
kernel notifies when it changes (poll() for POLLPRI, no timer), and takes
`crashed` for the modem going away. dmail runs `modem-setup` again, if there
is one, and rebuilds its clients from step 2. Without a script, kernel
recovery restarts the modem.
After 3 crashes in 10 minutes dmail stops restarting it and reports `failed`
until the services come back. Coredumps stay off.

## Network type

From the NAS system info indication, read once at start. Signal from signal
info with thresholds, not polling.

| Shows | When |
|---|---|
| `2g` | GSM service |
| `3g` | WCDMA service, HSPA included |
| `4g` | LTE service on a cell that offers no NR5G leg |
| `5g` | NR5G service (SA), or an LTE cell that offers an NR5G leg (NSA) and does not restrict it |
| `none` | no service |

`5g` on LTE follows Android: it shows while the cell offers the leg, idle or
not. System Info says so: EUTRA with NR5G availability (TLV 0x4e) set, DCNR
restriction (0x4f) not set. The leg itself joins only while data moves.

Signal is 0–100, from RSRP on LTE and NR, RSSI on 2G and 3G.

Aston has no 5G: it tops out at `4g`.

## Mobile data

One internet session on mux 1. The proven sequence:

1. DPM open port: embedded endpoint 1, rx 2, tx 24 (device config).
2. WDA data format: raw IP, QMAPv5 both ways, 16 datagrams of 8192 bytes
   (device config). An IPA older than v4.5 has no QMAPv5: `qmap = "v4"`
   asks for QMAPv4 instead (QMAP with MAPv4 checksums).
3. rmnet: `rmnet_data0` on `rmnet_ipa0`, mux 1, deaggregation and MAPv5
   checksums on (MAPv4 with `qmap = "v4"`).
4. WDS: bind the mux port, IPv4, start network with the APN, read the current
   settings.
5. dmail sets address, MTU and routes on `rmnet_data0` over rtnetlink.

**dmail owns `rmnet_data0`.** NetworkManager passes rmnet links only to its
ModemManager plugin. Tested on aston (NetworkManager 1.56.1): it logged
"Device factory NMWwanFactory ignores device rmnet_test0" and never created a
device. NetworkManager will not touch the link, and will not take settings for
it either.

**Default route metric 10000.** NetworkManager gives Wi-Fi 600 by default
(aston's profile sets 3015), so Wi-Fi wins. NetworkManager adds 20000 to the
default route of a device without internet (`NetworkManager.conf`,
connectivity section), so behind a captive portal or on dead Wi-Fi, cellular
wins. No extra routing tables.

**DNS through systemd-resolved.** NetworkManager gives resolved the Wi-Fi DNS;
dmail gives it the carrier DNS for `rmnet_data0` (`SetLinkDNS`). resolved sends
lookups to every link marked as a default route, in parallel, and that would
wake the modem for each lookup on Wi-Fi. So dmail marks `rmnet_data0` as a DNS
default route (`SetLinkDefaultRoute`) only while its default route is the best
one, following the routing table over rtnetlink. LLMNR and mDNS stay off on
the link. Without resolved running, cellular has no DNS: NetworkManager's
resolv.conf holds Wi-Fi's servers only.

**Toggle.** `Data1.SetEnabled`, saved in `/var/lib/dmail/`. When on, the
session is up whenever the modem is registered with packet service attached,
Wi-Fi or not: failover is instant, and IMS will need the link later. When off:
stop the network, remove the link and routes.

**Reconnect.** When the WDS packet service status reports a disconnect, remove
the address and route, then retry after 2 s, 4 s, 8 s and so on, up to 60 s.
Retry at once when NAS reports packet service attached again. Log the end
reason. After a reject with cause 7, 8 or 14 dmail stops retrying until packet
service attaches again, and Data1 shows `failed` (Open, 1).

**Recovery by hand.** For when the network goes away and stays away, three
steps, each bigger than the last: `Data1.Reconnect` (new session, also after
a refusal), `Modem1.RestartRadio` (radio off and on: the modem registers anew
and forgets a refused domain) and `Modem1.Restart` (dmail starts the modem
over from `modem-setup`, the way out of `failed`). Settings' Mobile network
page offers them, next to what Modem1 and Data1 report about the session,
the last drop and the last reject. dmail never takes them by itself.

**APN.** `/etc/dmail/apn.toml` if present, else mobile-broadband-provider-info
(installed on aston) by the SIM's home network, else the modem's default
profile.

IPv4 only in the MVP.

## SMS

Receive:

1. WMS routes: new messages go to dmail. On aston the routes are "transfer
   only", so dmail acks; class 2 messages still go to the SIM.
2. On the event report, dmail writes the PDU to its store, then acks. If dmail
   dies before the ack, the network sends the message again.
3. At start, and when the SIM unlocks, dmail reads what the modem or SIM
   stored while it was down. It leaves the messages there: deleting is
   irreversible, and the store skips a PDU it already has.
4. Decode GSM 7-bit, 8-bit and UCS-2. Join multipart messages by sender,
   reference and total. Parts still missing after 24 hours show as they are.

Send: GSM 7-bit when every character fits, else UCS-2. Long texts are split
with concatenation headers. The SMSC comes from the SIM. State goes
`sending`, then `sent` or `failed`, the cause in the journal.

Delivery reports: off by default, `Messages1.SetDeliveryReports` turns them
on. Each report is an SMS from the network. When on:

1. Every part asks for a status report (TP-SRR). The modem gives each part
   its message reference (TP-MR) and returns it from the send; dmail records
   it per part.
2. The SMS-STATUS-REPORT arrives like a received message (aston's routes
   transfer status reports to clients) and is acked the same way. dmail
   matches it to the newest part still waiting with that reference whose
   message's peer matches the recipient by the conversation rule; references
   wrap at 256.
3. TP-Status 0x00–0x1f is delivered, 0x20–0x3f means the service centre keeps
   trying and another report follows, 0x46 is expired, anything else
   undelivered.
4. Once every part has an outcome, the message goes from `sent` to
   `delivered` if all were, else to the first other outcome, `undelivered` or
   `expired`. A message that failed to send keeps `failed`.

Checked on aston, 2026-10-21, to the SIM's own number: `sent` after 1.1 s,
the copy received after 1.2 s, `delivered` after 6.7 s; the modem's reference
matched the report's.

Store: SQLite in `/var/lib/dmail/store/messages.db`, readable by dmail only,
with the call log, and MMS parts in `store/mms/`. Apps read it through D-Bus. Schema steps are counted in `PRAGMA user_version` and
only ever added: each runs once, at start, in a transaction of its own. Step
1 is the first schema, which stores from before the count already have; step
2 adds blocked messages, the archive, the block list, delivery reports and
search, and indexes the text already stored; step 3 adds the call log; step
4 deletes application data that older versions stored as text; step 5 adds
MMS; step 6 keeps the parts of a WAP push split over several SMS until the
last one comes (they are acked as they come, so memory alone would lose
them) and drops a group whose last part has not come within a day. An
older dmail on a newer store still runs and ignores what it does not know. Before a phone's store takes a
step for the first time, a copy goes beside it as `messages.db.before-<date>`.

Locked phone: where the phone encrypts its data, `store/` is under the key
of the person's PIN (dmail names it in phonewave-encryption's `folders.d`), so
after a restart it stays closed until the PIN. dmail starts all the same, as
calls and SMS come in before anyone unlocks, with an empty store in place of
the real one. Each received SMS, status report, MMS notice and ended call is
sealed to the inbox key (an X25519 sealed box) and written to `inbox/`, a
file each, as it comes: the modem acks what it hands over, so memory alone
would lose it to a restart. The public half of the key is `inbox.pub`,
beside the store; the secret half is `store/inbox.key`, made at the first
start that opens the store. Sending refuses until the PIN and nothing
fetches MMS. Once the PIN opened the key, phonewave-encryption reloads dmail
(SIGHUP): dmail opens the store, takes the sealed files in, in the order
they came and as they would have gone then (the block list applies here),
sends `MessageReceived`, `MessageChanged` and `CallLogged` for them, and on a
SIT modem fetches the MMS notices among them. A start with the phone
unlocked takes in what a locked start that never saw the PIN left. A dmail
from before kept the store in `/var/lib/dmail/` itself: the first start that
opens the store moves it into `store/`, the MMS parts' paths with it.
Settings stay beside the store, readable while locked.

Conversations: one per peer. Phone numbers match on their last 9 digits, as
on Android (whole numbers when shorter than 7 digits): the network sends
+39 333…, the SIM's own number has no plus, people type 333…. The first form
seen names the conversation.

Archive: a flag per conversation in the store. `ListConversations` leaves
archived conversations out, `ListArchivedConversations` lists them. A new
message in an archived conversation, received or sent, brings it back, as on
Android. Deleting the conversation clears the flag.

Blocking: a list of numbers and sender names in the store, matched like
conversations. A blocked sender's message is still stored and acked, so the
network stops resending it, but goes to the blocked folder: read, in no
conversation, without `MessageReceived`, left out of unread counts and
search. `ListBlockedMessages` lists the folder; `Delete` takes its ids.
Blocking leaves the conversation as it is. `Unblock` brings that sender's
messages from the folder back into its conversation, read. Messages to a
blocked number go out as usual.

Search: SQLite FTS5 over message text (the bundled SQLite has it), kept in
step by triggers. Each word typed matches words starting with it, case and
accents ignored. Newest first; the blocked folder is left out.

## Dual SIM

A phone with two SIM slots and two IMEIs runs both SIMs on Qualcomm modems:
each is registered, rings and takes SMS (dual SIM, dual standby). One is the
main SIM, `Modem1.SimSlot`, slot 1 by default: it has the modem's primary
subscription, mobile data and VoLTE, and everything in `Modem1` and `Data1`
is about it. The other one has the secondary subscription, for calls and SMS.
`Sims1` lists both.

Which SIMs run (`arrange` in `src/daemon.rs`): the chosen main one, or the
other when its slot has none, and beside it the other one unless the user
turned it off (`Sims1.SetEnabled`). The only SIM cannot be turned off. dmail
decides again when a SIM is put in or taken out and when the user chooses; a
call is never cut for it, dmail waits for its end.

A QMI client is one socket and speaks for one subscription, the first until
it is bound (`src/subscription.rs`):

| Service | Bind | Value of TLV 0x01 |
|---|---|---|
| NAS | `0x45` | `u8`: 0, 1 |
| WMS | `0x4C` | `u8`: 0, 1 |
| Voice | `0x44` | `u8`: 0, 1 |
| DMS | `0x54` | `u32`: 1, 2 |

So each SIM has a `Line` with NAS, WMS and Voice clients of its own. The
modem registers a second SIM only in dual standby: NAS `0x4B` with TLV 0x14,
a mask of the subscriptions, 3 for both (`0x5C` reads it, TLV 0x15). With the
standby preference in TLV 0x10 beside it both tested modems refuse it. The
second SIM starts in this order: its clients are bound, then the main SIM's,
to 0, so that nothing of theirs is about both; dual standby; its voice
preference and indications; and only then its provisioning session (UIM
session 2), as registration starts from what is set by then. With one SIM
dual standby is off, as a second radio searching costs power. A modem without
dual standby, one that refuses a step, or one without a second IMEI runs the
main SIM alone.

Serving System (NAS `0x24`) answers with the first subscription's registration
on every client, also one bound to the second: a SIM still waiting for its PIN
read as registered. So the second SIM's comes from System Info (`0x4d`), which
is each subscription's own, and its network's name from `0x44`.

Changing the main SIM. The modem sets its own network mode as a SIM opens:
0x5c, with 5G, becomes 0x1c, and does so again as the other SIM opens beside
it. The new main SIM then registers first where it last was, and as the second
SIM that is 3G, for its calls: mobile data came back 8 to 18 s after the
change, over 3G, LTE after 14 to 55 s, and 5G not until dmail set the mode. So
from the change until the new main SIM attached, dmail allows 4G and 5G alone
(0x50) and writes that again on each selection preference indication; then,
or after 10 s without either, the user's mode. Data and 5G are back 3.2 to
3.7 s after dmail moves to the SIM, 4.4 to 5.3 s after `SetSimSlot` (three
changes). A 4G-only mode set once does nothing: the modem drops it 0.6 s
later. Nor did a radio off and on around the change help (3G, data after 15.5 s), being data-centric with 2G/3G voice until
attached, or opening the other SIM only then. Restarting the modem itself
resets an SM8850 phone. The SIM that becomes the second one has no service for
about 30 s (pudding, 2026-12-29).

The two SIMs' calls can have the same id on the modem. On the bus the second
SIM's have the high bit set, and so do the ids of the contacts on it.

What goes out where:

- `Dial` takes the SIM for calls, `CallSlot`; `Send` the one the
  conversation's last message went over, else the SIM for new conversations,
  `MessageSlot`. Both follow the main SIM until chosen, and while the chosen
  SIM cannot be used.
- `DialFrom` and `SendFrom` name a SIM, and fail rather than take another.
- Each message and logged call keeps its slot. What dmail stored before has
  0, unknown.

Limits:

- VoLTE runs on the main SIM only. The second one is kept data-centric with
  voice over 2G or 3G preferred, so its calls need a network that still has
  one of those. A second IMS stack needs its own IMSA client, its own bearer
  on subscription 2, and the bearer requests told apart.
- Call audio: the kernel opens one voice session, the main SIM's
  (`VOICEMMODE1`). A call on the second SIM is expected to connect without
  sound until it opens that SIM's own and callaudio picks it by
  `Voice1.CallSlots`.
- Two calls at once, one on each SIM, are left to the modem, which in dual
  standby has one radio: while one SIM is in a call the other one cannot be
  reached.
- MediaTek (AT) and the Pixel 6 (SIT) run the SIM in slot 1. Choosing another
  one answers `NotSupported`.

Checked on a 12R and an Edge 70, 2026-12-26, without a SIM: the binds above,
and on the Edge 70 dual standby turned on, read back and turned off again. On
a Xiaomi 17 with two Iliad SIMs, 2026-12-29: both registered, one on LTE with
VoLTE and the other on 3G or LTE, each unlocked with its own PIN, and mobile
data moved from one to the other and back.

## SIM contacts

`Contacts1` reads and changes the phone book on the open SIM: names with one
number each (`src/phonebook.rs`). They live on the SIM only. dmail keeps no
copy on the phone, and the contacts apps show them beside the vCard folder.

EF_PBR in DF_PHONEBOOK lists the files (TS 31.102 4.4.2): the one under
DF_TELECOM first, then the USIM's own. A card without it has one EF_ADN right
under DF_TELECOM. A record of EF_ADN is a contact; its id on the bus is the
part of the phone book in the high bits and the record in the low 8.

With two SIMs `List` has the contacts of both and their room together. A new
contact goes on the main SIM.

A SIM opening starts a task that reads every record, hundreds of requests over
seconds, and keeps them until the SIM closes. Calls and data go on meanwhile,
and a caller's name is there when the phone rings. The files are reached as
the modem lets them be:

| Modem | How |
|---|---|
| QMI | UIM Get File Attributes, Read Record, Write Record on the SIM's session |
| AT | `AT+CRSM`, one command at a time with the rest of dmail |
| SIT | APDUs on a logical channel, closed when nothing is asked |

Before it writes, dmail reads the record again. If it is not what was read
before, nothing is written, the caller gets `Failed`, and the phone book is
read anew. Deleting a contact also empties its email, second name and other
numbers where the SIM has them, or they would go to the next contact in that
record. dmail does not show those fields, and an edit leaves them alone.

A name must fit the SIM's record, often 14 to 30 bytes; a number has at most
20 digits. What does not fit is refused, never cut.

With one SIM in use (Dual SIM, above), only its contacts are reachable.

Checked on nx809j over QMI, 2026-12-23: a contact added, changed and deleted,
read back from the card after each restart of dmail. AT and SIT are unproven.

## Voice

dmail follows the modem's All Call Status indications and publishes the calls
in `Voice1.Calls`; a call that ends or leaves the list goes out as
`CallEnded`. Dial, Answer and Hangup are the voice service's own requests, by
the modem's call id. DTMF plays each digit as a continuous tone for 120 ms.
Data-centric (Boot, step 4), the modem places calls over 2G/3G: on aston a
call from 4G moved to UMTS and rang after 4 s, with AMR-WB at 16 kHz.

dmail keeps the call log, in the message store, as Android's telephony keeps
its own: apps come and go, calls come in whether one runs or not. Each call
that ends goes in with its number, direction, outcome and the times it
started (first listed), connected and ended, and `CallLogged` announces it.
Outcomes: `answered`; `missed`, an incoming call that was never answered;
`declined`, one turned down here with Hangup while it rang; `unanswered`, an
outgoing call that never connected. `ListCallLog` pages by id, newest first,
and `DeleteLoggedCall` takes one off.

Call audio is not dmail's: the modem hands speech to the ADSP, which plays
and records it once the host has started its voice graph. Until then calls
connect silent on both sides (aston, 2026-10-21). callaudio
(services/audio/callaudio) follows `Calls` and puts the sound card on its
voice call profile, which starts the graphs. The first call with speech
both ways, to a mobile, did the same by hand (aston, 2026-10-21). DTMF went out without an
error, but a mobile on the other side heard nothing; to check against a
menu that answers to tones.

## VoLTE

The modem runs IMS itself: SIP, the call media and the codecs. Before it
registers it wants four things from this side, which Android's IMS data
connection manager gives it. dmail gives them when device.toml has an `[ims]`
section, and the facts below are from the Android traces of the phone. Each
step waits on the one before it, never on a timer.

1. A link-local session. WDS on mux 4 with no subscription, IPv6, APN
   `linklocal`, embedded call type. On the host the rmnet link `rmnet_ims0`
   sits on that mux. Its address is an `fe80::/64` that dmail draws and adds
   with duplicate address detection off, so the link can be used as soon as
   it is up; the kernel adds none of its own.
2. The connection manager. dmail offers QRTR service 0x302, version 1, and
   answers every request the modem sends it. Link Address (0x23) names the
   modem's end of the link: its address, a UDP port and a handshake id.
3. The handshake, over UDP on that link. dmail says hello; the modem answers;
   dmail sends the phone's properties: manufacturer, model, build id, Android
   release and SDK level, from `[ims]`, as the stock firmware's Android has
   them. Then the two probes Android sends, to ports 9099 and 9098. On Iliad
   the modem registered without answering the hello (nx809j, 2026-11-02).
4. The IMS bearer. The modem asks to activate one for APN `ims` (0x20). dmail
   starts it on WDS: mux 3, the SIM's subscription, the modem profile whose
   APN is `ims`, else profile 2; IPv6
   first, IPv4 if the network refuses that. Iliad's profile is IPv4v6 but the
   network refuses IPv4 (call end reason 208).
   Once it runs, dmail replies with success, then an indication with its
   address as text after its family (0 IPv4, 1 IPv6). When it drops: an
   indication saying so. Deactivate (0x21) stops
   it. Any other APN, and a bearer that does not start, get a plain error
   reply: a success reply followed by a failure indication reset the whole
   phone (nx809j, 2026-11-02). There is no bearer for emergency calls; they
   go over 2G/3G.

dmail follows IMSA's registration indications and publishes them in
`Modem1.Ims`. The modem only starts IMS while it is voice-centric with VoLTE
preferred: data-centric it never asked for the bearer (nx809j, 2026-11-02).
So VoLTE is preferred while IMS is registered and during an attempt to
register: 10 minutes from the start, and again whenever registration drops.
An attempt ends early when the network refuses packet service (causes 7, 8,
14). After an attempt that failed, the modem is data-centric with 2G/3G
preferred (Boot, step 4) and dmail tries again 10 minutes later, then 20, 40
and every 60. From a fresh start the modem asked for the bearer at once and
registered 0.6 s after it came up. After a refused bearer or a dmail restart
it waited 2, 3, then 5 minutes, longer each time. VoLTE preferred while it
waited drew no reject.
A step that fails ends the run, and dmail starts again from step 1 a minute
later.

## Location

The GNSS engine is in the modem: QMI LOC, service 16, beside the services
above. dmail uses it when the modem lists it and works without it. Some
modems list it only after the services dmail waits for (the 12R's, at some
starts), so dmail keeps following the name service until it comes. A phone
with a GNSS receiver of its own, the Pixel 6, has its location from that
instead (Broadcom receiver, below).

- The engine stays locked (lock `all`) while nobody wants location, as stock
  Android keeps it with location off. `Location1.Start` from the first client
  unlocks it (lock `none`) and starts one session reporting every second;
  `Stop` from the last client, or the last client leaving the bus, stops the
  session and locks the engine again. A modem life that finds the engine
  unlocked with no client locks it.
- SM7250 reports the engine lock as a bitmask in TLV 0x12 (0 none,
  1 mobile-initiated, 2 network-initiated, 3 all) and omits the standard
  0x10; dmail maps the mask back to a lock type.
- Most LOC requests answer twice: a response that the request was taken,
  then an indication with the same id carrying the outcome. dmail sends those
  on a short-lived client of their own, so the session's client only carries
  reports. The modem ends a session whose client closes.
- Registering for events needs TLV 0x11, the client type, else
  InvalidArgument. dmail registers as 1, the platform's framework, with stock
  Android's HAL's string id `MHAL` (TLV 0x10), as stock Android does; where
  the modem turns that down with InvalidArgument, as 3, privileged; then as
  1 without the string id. The OnePlus 15 (SM8850) registers a privileged
  client but refuses its sessions with GeneralError; the RedMagic 11 Pro
  (SM8850) turned 1 without the id down and takes 3; barbet (SM7250) turns
  3 down and takes 1; the 12R takes both types. Starting a session with the
  engine locked also fails with GeneralError.
- The lock is set for all subscriptions (TLV 0x10, 3) and no client in
  particular (TLV 0x12, 0), as stock Android sets it; before a session dmail
  asks for standalone positions (SET_OPERATION_MODE), as stock Android does.
- dmail gives the engine the time when the kernel says the clock is
  synchronized, at the start and when the engine asks.
- Predicted orbits (XTRA): Qualcomm's `xtra3grcej.bin` (GPS, GLONASS,
  BeiDou, Galileo, QZSS) from `path1`–`path3.xtracloud.net`, the servers of
  stock Android's xtra-daemon. When a session starts or the engine asks, and
  the engine's data began more than a day ago, dmail injects
  `/var/lib/dmail/xtra.bin` if it is younger than a day, else fetches it anew
  with curl. A failed refresh waits 10 minutes. The 12R refuses the older
  inject request (0x35, not supported) and takes the newer one (0xA7), 1 KiB
  parts each acknowledged: 49 KB in 0.3 s, covering 168 h. With all other
  assistance data wiped (DELETE_ASSIST_DATA, all), the first fix came after
  191 s at ±10 m on 11 satellites; with stale data on 2026-11-16 it took
  4.7 min at ±535 m. Both without a coarse position.
- Coarse position: orbits and time only help an engine that knows roughly
  where it is, so dmail gives it a place (INJECT_POSITION, 0x39), always as
  good to 50 km. First the area of the last fix, which dmail keeps rounded to
  a tenth of a degree in `/var/lib/dmail/store/place` (closed until the PIN,
  like the messages). When 90 s bring no fix, a city of the country whose
  network the phone is on (mobile-broadband-provider-info names the country,
  tzdata's `zone1970.tab` the city), or of the time zone without a network;
  then the first again, in turns. Without a kept place it starts with the
  city. An engine that had a fix in the session, or says it knows its place to
  40 km, is left alone.
  Xiaomi 17 (SM8850) by a window, 2026-12-28, all assistance data but time
  and orbits wiped: no fix in 137 s without a place; with the right one 8 to
  15 s; with one 555 km off 14 s, as long as it is given as good to 50 km (as
  good to 300 km the right place gave none in 60 s). With one on another
  continent none in 4.5 minutes: the engine then listens only for the
  satellites up there and never doubts the place. A new place replaces the old
  at once; deleting the position (0x44, mask 0x400) in a session does nothing.
- The session asks for low accuracy: every position the engine computes is
  final and improves report by report. Asking for high accuracy kept every
  report "in progress" for 8 minutes by a window (12R, 2026-11-18: 4
  satellites, about ±180 m).
- Location1 publishes final fixes only (report status 0). Reports while
  searching carry a coarse prior, kilometres wide, which it leaves out.
- Position report TLVs on the 12R: 0x10/0x11 latitude/longitude, 0x12
  horizontal uncertainty, 0x16 its confidence (39%), 0x18 speed, 0x19 speed
  uncertainty, 0x1A altitude (ellipsoid), 0x1C vertical uncertainty, 0x20
  heading, 0x21 heading uncertainty (absent while still), 0x25 UTC time in
  ms, 0x26 leap seconds, 0x2C satellites used, 0x36 the same in the
  expanded list, 0x37 the signals each used satellite gave the fix.
- Location1 gives the horizontal radius at 68%, as Android and GeoClue mean
  accuracy: the 12R's 39% radius times 1.52, for a circular normal error.
  Vertical, speed and heading uncertainties are one standard deviation.
- Satellites: the 12R lists them in the expanded list (TLV 0x11, 29 bytes
  each), not the classic one (0x10, 28 bytes), with each entry's signal
  beside it (0x12, a u64 mask each), so a satellite heard on two bands is
  two entries (2026-11-18: 59 entries, 25 satellites). Status 3 means
  tracked. GLONASS entries carry the orbital slot (1–24) as id, where the
  used list says 65–96, and the frequency channel plus 8 in the last byte.
  Location1 names each satellite as receivers and Android do: PRN within
  its constellation, GLONASS by slot.

### NMEA for GeoClue

The 12R's engine makes no NMEA (its NMEA type requests answer not
supported), so dmail writes `$GPGGA` and `$GPRMC` from each fix to
`/run/dmail/nmea.sock`, group `geoclue`, mode 0660. The socket exists only
where group `geoclue` does: installed GeoClue turns it on. A connection is a
location client like `Location1.Start` until it closes. dmail ships
`/etc/geoclue/conf.d/90-dmail.conf` with `nmea-socket` pointing there.
GeoClue reads it as an exact source and connects only while one of its
clients wants location (12R, 2026-11-18: engine on with GeoClue's demo
client, off 60 s later as it ended). GeoClue derives accuracy from HDOP in
coarse steps, so it reports 1 m where Location1 says about 10 m. GeoClue
serves no app until an agent of the app's user approves it: Denial's is in
denial-portal.

### Broadcom receiver (Pixel 6)

The Pixel 6's GNSS receiver is a Broadcom BCM47765 on SPI, beside the
modem. linux-perpetua's driver gives it as a GNSS device of type `BRCM`
(`/dev/gnssN`), powered while the device is open and in standby once it
closes; dmail's `bcm` module drives it. Where such a device exists, it
takes all location commands, `Location1` and the NMEA socket are its alone,
and the modem's lives leave them be.

- Firmware: Broadcom's `SensorHub.patch` and the ESW patch
  `gll-patch-4776_A0.bin`, under `brcm/bcm4776/` in the running release's
  firmware (the Pixel 6's boot image tail) or in `/usr/lib/firmware`. Both
  come from the phone's own stock vendor image; dmail ships neither.
  Without them `Location1` is `unavailable`.
- The receiver's own engine computes the fixes ("micro-nav"); there is no
  host engine and no assistance data. dmail boots it on every start: the
  SensorHub patch as memory writes, then the ESW patch through the
  receiver's ROM loader (skipped when its byte sums show the receiver kept
  it), then the session, given the time when the clock is synchronized.
  A flush every second returns one position report (MeIf 0x8101).
- The session runs while anyone wants location and 10 s after the last
  client leaves, so a client that comes back at once skips the cold start.
  A start that fails is tried again after 2 s, doubling up to a minute; a
  receiver silent for 15 s is started anew.
- Accuracy is the receiver's own horizontal error estimate, which states
  no confidence; Location1 gives it as the 68% radius. There are no
  vertical, speed or heading accuracies, and no ephemeris or almanac flags.
- Satellites: one entry per signal, the receiver's first band (GPS and
  QZSS L1 C/A, Galileo E1, BeiDou B1I, GLONASS G1, SBAS L1, NavIC L5) or
  its second (L5, E5a, B2a). GLONASS entries have no carrier frequency: the
  report does not give their channel.
- The layers, outside in: SSI frames (`b0 00 … b0 01`, escaped, CRC-8 0x4d
  nibble-swapped), with a counter on reliable ones that the receiver acks;
  TLVs in their payload; and MeIf messages (`c0 c1 … c0 c4`) in the stream
  TLVs 0x1e and 0x1f carry. The receiver drops what comes during a state
  change and then resets the link, so dmail waits for each state report
  and leaves 5 ms between session messages, as stock `gpsd` does.
- Writes to `/dev/gnssN` are synchronous: the driver holds the write until
  the receiver's ring has room, up to a second without progress, and dmail
  runs on one thread. A stalled receiver can therefore hold calls and SMS
  for up to a second per write before the write fails. That is accepted
  for now; moving the writes off dmail's thread would end it.
- The facts come from the pixel6-mainline-nura port's `bcm4776-gnssd` and
  its README (GPL; facts only, no code from it), which found them in
  captures and in stock `lhd` and `gpsd`.

### Wi-Fi location

GeoClue's Wi-Fi source finds the phone in seconds, indoors too, where a
cold GNSS start takes 40 s or more under open sky: it sends the IDs (BSSIDs)
and signal levels of the access points it sees to an online service that
answers with a position. That tells the service where the phone is, so it
is the user's choice, off by default. `90-dmail.conf` turns the source off;
GeoClue's own default would send to beaconDB on every request.
`Location1.SetWifiLocation(true)` saves `wifi-location` and writes
`/run/dmail/geoclue-wifi.conf`, which `91-dmail-wifi.conf` links to, with
the source on and Positon's service, the key GeoClue's configuration
carries (Positon allows it for non-commercial distributions). GeoClue reads
its configuration only as it starts, so dmail restarts it (systemd
`TryRestartUnit`) when what it reads changes, and at start when the saved
choice is on. Submitting data stays off. The unit keeps `/run/dmail` while
dmail is stopped, so the choice holds then too; before dmail first writes
the file after a boot the link dangles, which GeoClue logs and reads as off.
Measured on the Pixel 6, 2026-12-08: Positon gave ±28 m about 5 s after
the request, 34–40 m from the GNSS fix; beaconDB knew none of the access
points there and fell back to the IP address (±25 km).

## SIT (Samsung Shannon)

The Pixel 6 (`oriole`) has a Samsung Shannon 5123 modem on PCIe. Its kernel
driver (`shannon`, linux-perpetua) boots the CP and gives its channels as
WWAN ports; dmail talks the CP's own protocol, SIT, on the first SIT port.
A `[sit]` section in the device file picks this path (Device config); the D-Bus
API, the store and the settings are the same as on QMI.

Done: SIM, carrier config, radio, registration, network type, signal,
operator, mobile data, IMS registration and SMS (over IMS checked on the
Pixel 6, Verizon; the CS path untested: Verizon has no CS SMS). Next: calls,
which until then answer "not supported".
Location comes from the Pixel 6's own GNSS receiver, not the modem
(Location, Broadcom receiver).

Message layouts are written by hand in `sit/msg.rs`. The ids and offsets are
facts from the stock RIL's SIT library, each named after its builder or
adapter there, found and checked live for a ModemManager plugin for this
modem (the pixel6-mainline-nura port, GPL; facts only, no code from it).

| Module | Job |
|---|---|
| `sit::port` | the port: framing, tokens, timeouts, indications, the port going away |
| `sit::msg` | the messages dmail uses |
| `sit::carrier` | the confpack's `cfg.db`: SIM to carrier to manifest |
| `sit::life` | one life of the modem: boot order, registration, signal |
| `sit::data` | the internet data call and its WWAN link |
| `sit::aims` | the messages for the CP's IMS stack |
| `sit::ims` | IMS: its PDN, the stack's bring-up, registration |
| `sit::sms` | SMS: the layouts of both paths, and the sender |
| `sit/carriers.toml` | what dmail knows about carriers beyond the defaults, built in |

**The port.** `/dev/wwan0sit0` is the CP's FMT channel for logical SIM slot
0. One read or write is one SIT frame, little endian: `u16` type (0 request,
1 response, 2 indication), `u16` id, `u16` length with the header, `u16`
token; a response then has a `u32` error, and a request a zero there. A
response goes to the request with its token, else to the oldest request
with its id. The port goes away when the CP leaves ONLINE, crashed or
stopped: reads answer ENODEV or EIO, and that ends the life as QRTR services
leaving do on QMI.

**Boot.** Every step is safe to repeat, so dmail always runs all of them;
a carrier config the CP already has answers "already loaded".

1. `modem-setup`: it waits up to 30 s for the control device to bind on
   SPI, then, with no `/dev/wwan0sit0`, starts `run-persist.mount` (the CP
   reads its cpsha there) and a devlink reload of the control device boots
   the CP (3.5 s on the Pixel 6); it waits up to 20 s for the port. The
   stock partitions the CP's file server (rfsd) and the carrier database
   need are the boot image's to mount, read-only (`stock-firmware.conf`).
2. Slot map: the tray SIM (physical 0) to logical slot 0. Without it the
   card never shows its applications. A cold CP does not answer it but takes
   it.
3. SIM: card status, followed by its indication, asked again every 3 s for
   up to 45 s: after the slot map the card reads absent for a while, and its
   applications take up to about 30 s. Absent after that: `no-sim`. Locked:
   `locked`; the PIN message is not known yet, so `UnlockPin` answers "not
   supported" (Open).
4. Carrier config, with the SIM ready: IMSI, and ICCID and GID1 read on a
   logical channel opened on the USIM, which leaves the CP's own selection
   alone. The SIM is matched in the confpack's `cfg.db` as the stock RIL
   does: MCC/MNC a prefix of the IMSI, the IMSI pattern, GID1 by prefix
   (either case; the database pads with `0`, SIMs with `F`) and the ICCID
   prefix, most specific row first. The first match whose carrier, or an
   ancestor, has a confpack entry wins; none: the default entry. dmail turns
   the radio off (a fresh CP's radio is in no state yet), sends the entry's
   manifest and waits up to 40 s for the CP to load it over RFS. The CP
   reads the confpack only as SIT requests come in, so dmail asks the radio
   power every 200 ms meanwhile (about 7 s for Verizon's ten files). Then
   5 s more: just loaded, it still refuses packet service, and asked
   then it never registers. Without a SIM, or when anything here fails, the
   CP keeps its default config.
5. Radio: off, all indications on, NR mode and preferred network type from
   the device file, the IMS profile with a SIM (profile 2: the carrier's IMS
   APN, type IMS, and initial attach where the carrier attaches on it: the
   carriers on Verizon's network do not attach without it), the attach APN (the network's
   unless `apn.toml` names one), allow data (retried while the CP is busy
   after a carrier config), radio on. Only radio on is fatal.
6. Registration follows the network state, registration failed and radio
   state indications, 500 ms after a burst: CS and PS registration states
   and the operator. Signal follows its indication: 0–100 from LTE RSRP.

7. Mobile data, with the switch on, the SIM ready and packet service
   attached: the data call on cid 2. Not cid 1: that is the attach APN's
   context, and on Verizon the attach PDN is IMS's; asked for on cid 1, the
   CP hands back that IMS call. A call the
   CP lists as active already (dmail restarted) is adopted; else a setup
   (the v2 frame: the v1 frame fails on Verizon's URSP rules), IPv4v6, on
   the APN from `apn.toml`, else the provider database for the registered
   PLMN, passing over the carrier's IMS APN (the database marks `vzwims`
   as internet), else the network's. A refused setup deactivates cid 2 once and
   tries again: after the network drops a call the CP can refuse every new
   one on that cid until it is. The call's link is the kernel's WWAN link
   with the cid as its link id, made by dmail as `wwan0data2` on `wwan0`:
   raw IP, no addresses of the kernel's own, the call's MTU (1500 if it
   gives none), IPv4 as a /32 and IPv6 as a /64, a default route for each
   with metric 10000, the call's DNS servers to resolved as on QMI. On the
   data call list indication dmail asks the list again; the call gone, the
   link goes and dmail tries again after 2 s, doubling up to a minute.
   The link goes when the life ends; the call stays with the CP.
8. IMS, with `[ims]` in the device file, the SIM ready and packet service
   attached. The CP runs the IMS stack (AIMS) itself: SIP, media, codecs.
   dmail gives it a PDN and settings, as the stock ShannonIms app does:
   - The IMS PDN on cid 3: adopted when the CP lists it up, else a setup
     (v2 frame, APN type IMS, P-CSCFs asked for) on the carrier's IMS APN.
     The CP lists only the calls this side set up: the attach PDN never
     shows by itself. On carriers that attach on the IMS APN, the setup
     gets that attach PDN back; elsewhere it opens a new one. A PDN without
     P-CSCFs cannot register. A refused setup deactivates cid 3 once and
     tries again; dmail never deactivates the PDN otherwise, as on Verizon's
     network that would be the attach PDN.
   - Reset (DEL_PDN_INFO, STACK_STOP) before a start from off: the stack
     keeps its registration across a dmail restart and a radio cycle, and
     then sends no indication (Pixel 6: after a radio cycle it stayed
     silent until reset, then registered in 1.2 s).
   - STACK_START, SET_VOICE_OPERATION 1, HIDDEN_MENU twice (the phone's
     identity and SIP user agent; voice-only media), ADD_PDN_INFO (the
     PDN's addresses, P-CSCFs, DNS). Registered about a second later
     (Pixel 6, Verizon).
   - Registration indication: `Modem1.Ims`. No indication in 60 s, a
     refusal, a lost registration or the PDN gone: reset and try again
     after 30 s, doubling to 10 minutes. The data call list indication is
     checked by asking the list again: the one it carries can be older
     than the setup. New addresses or P-CSCFs go to the stack again.
   - No link on this side: the CP carries SIP and media itself, and posts
     nothing for the IMS PDN to the AP (the kernel's no-link count stays 0).
   - Carriers: the IMS APN is `ims` (459 of 518 carriers with an IMS APN in
     stock's CarrierSettings) and the user agent `#MANUFACTURE# #MODEL#
     #BUILD#`, unless `sit/carriers.toml` says otherwise (the Verizon
     network's attach-on-IMS carriers, a few other IMS APNs, the Verizon and
     T-Mobile user agents, from stock's CarrierSettings and ShannonIms). A
     device file's `[sit.carrier.<entry>]` adds to it.
9. SMS. After radio on, SEND_SMS_MEM_STATUS says there is room, for the CP
   to hand over what it held (the Pixel 6's CP has answered 0x10000 right
   after radio on; messages came anyway). New messages and status reports
   come in on two paths, SIT's own and the IMS stack's; each is stored as
   on QMI, then acked on the path it came by. One sender task sends the
   messages in turn, so the parts of two never interleave: over IMS
   (AIMS_SEND_SMS) while IMS is registered, else SEND_SMS, on the SIM's
   SMSC (GET_SMSC_ADDR, read at the first send). A message keeps the path
   its first part took. Layouts: `sit/sms.rs`.

`RestartRadio` turns the radio off for 2 s and runs step 5 again.
`Restart` starts over from `modem-setup`. After `failed`, dmail waits for the
port to be created again.

| SIT RAT | Shows |
|---|---|
| 1, 2, 16 (GPRS, EDGE, GSM) | `2g` |
| 3, 9–11, 15, 17, 19 (UMTS, HSPA, TD-SCDMA) | `3g` |
| 14, 20 (LTE, LTE CA) | `4g` |
| 21 (NR) | `5g` |

SIM slot 2 is the eSIM, which needs an LPA: `SetSimSlot(2)` answers
`NotSupported`.

## D-Bus API

System bus, name `org.dmail`, object `/org/dmail`. States are strings.
Changes go out as PropertiesChanged.

Times are Unix time. A phone that lost the date starts in 1970, and the clock
is set once the network gives the time, often after mobile data came up. So
dmail keeps `Since`, `RetryAt`, `LastFailure`, `LastReject` and the times in
`Calls` on the clock that counts from boot, sleep included, and gives them
out again when the clock was set (`src/clock.rs`). What is in the store keeps
the time it was stored with.

| Interface | Member | Type |
|---|---|---|
| `org.dmail.Modem1` | `State` | `s`: off, starting, no-sim, locked, searching, registered, failed |
| | `Technology` | `s`: none, 2g, 3g, 4g, 5g |
| | `Signal` | `y`: 0–100 |
| | `Operator` | `s` |
| | `Roaming` | `b` |
| | `PinRetries` | `u` |
| | `SimSlot` | `y`: 1 or 2, the main SIM, which data goes over |
| | `Number` | `s`: the SIM's own number as it holds it, empty if none |
| | `Attached` | `b`: registered with packet service attached |
| | `Ims` | `s`: off, registering, registered. Off without `[ims]`, and between attempts |
| | `LastReject` | `(sx)`: the last refused registration in words, and when; empty and 0 for none. Kept across `Restart` |
| | `UnlockPin(s pin)` | the main SIM's |
| | `SetSimSlot(y slot)` | saved, applied at once; turns that SIM on. Refused during a call and for a slot without a SIM |
| | `RestartRadio()` | radio off and on, about 2 s; refused during a call |
| | `Restart()` | start over from `modem-setup`; refused during a call |
| `org.dmail.Sims1` | `Sims` | `aa{sv}`: the SIMs by slot, rows below |
| | `CallSlot` | `y`: the slot `Dial` calls on now |
| | `MessageSlot` | `y`: the slot new conversations go out on now |
| | `SetCallSlot(y slot)`, `SetMessageSlot(y slot)` | saved; 0 follows the main SIM |
| | `SetEnabled(y slot, b enabled)` | saved: whether the SIM is used. Turning the main one off makes the other one the main SIM. Refused during a call, and for the only SIM |
| | `UnlockPin(y slot, s pin)` | |
| `org.dmail.Data1` | `Enabled` | `b` |
| | `State` | `s`: off, connecting, connected, failed |
| | `Interface` | `s` |
| | `Apn` | `s`: in use or being tried |
| | `Address` | `s`: `10.0.0.2/30`, while connected |
| | `Dns` | `as`: the carrier's servers, while connected |
| | `Mtu` | `u`, while connected |
| | `Since` | `x`: when the session came up, 0 unless connected |
| | `RetryAt` | `x`: when dmail tries again, 0 for no waiting try |
| | `Drops` | `u`: sessions the network ended since dmail started |
| | `LastFailure` | `(sx)`: why the last session ended or failed to start, and when |
| | `SetEnabled(b enabled)` | |
| | `Reconnect()` | new session at once; mobile data must be on |
| `org.dmail.Messages1` | `DeliveryReports` | `b`, default false |
| | `SetDeliveryReports(b enabled)` | saved, for messages sent from then on |
| | `ListConversations()` | `a(ssxbu)`: peer, last text, time, last outgoing, unread; archived left out |
| | `ListArchivedConversations()` | `a(ssxbu)`: the same, archived only |
| | `ListMessages(s peer, x before, u limit)` | `a(tbsxs)`: id, outgoing, text, time, state |
| | `ListMessageSlots(s peer, x before, u limit)` | `a(ty)`: id and SIM slot of the messages `ListMessages` has for the same arguments; 0 unknown |
| | `Send(s peer, s text)` | `t`: id |
| | `SendFrom(y slot, s peer, s text)` | `t`: `Send` on this SIM. `NotReady` when it cannot be used |
| | `SendSlot(s peer)` | `y`: the slot `Send` would take |
| | `MarkRead(s peer)` | then `ConversationRead` |
| | `Delete(t id)` | its MMS files go too |
| | `ListParts(t id)` | `a(sst)`: an MMS's attachments, in order: content type, file name, size; empty for SMS |
| | `ListConversationParts(s peer)` | `a(tusst)`: every attachment in the conversation: message id, index, content type, file name, size |
| | `OpenPart(t id, u index)` | `h`: the attachment, read-only (the files are root's alone) |
| | `DeleteConversation(s peer)` | then `ConversationDeleted` |
| | `SetArchived(s peer, b archived)` | then `ConversationArchived` |
| | `Search(s text, u limit)` | `a(stbsxs)`: peer, id, outgoing, text, time, state; newest first |
| | `Block(s number)`, `Unblock(s number)` | then `BlockedChanged` |
| | `ListBlocked()` | `as` |
| | `ListBlockedMessages(x before, u limit)` | `a(tssx)`: id, sender, text, time |
| | signal `MessageReceived(t id, s peer)` | |
| | signal `MessageChanged(t id, s state)` | |
| | signal `ConversationRead(s peer)` | |
| | signal `ConversationDeleted(s peer)` | |
| | signal `ConversationArchived(s peer, b archived)` | |
| | signal `BlockedChanged()` | |
| `org.dmail.Voice1` | `Calls` | `a(ysssx)`: id, number (empty when withheld), direction (`in`, `out`), state, connected time (0 until then) |
| | `CallSlots` | `a{yy}`: the SIM slot of each call by its id. Announced just before `Calls` |
| | `Dial(s number)` | `y`: the call id; digits, `+`, `*` and `#` |
| | `DialFrom(y slot, s number)` | `y`: `Dial` on this SIM. `NotReady` when it cannot be used |
| | `Answer(y id)` | |
| | `Hangup(y id)` | ends a call or turns down an incoming one |
| | `SendDtmf(y id, s digits)` | returns once the digits have sounded |
| | `Hold(y id)`, `Resume(y id)` | an active call goes on hold, a held one comes back; `Calls` shows when the network has done it. Refused while a call waits (on QMI the same request would answer it) |
| | signal `CallEnded(y id, s number, s direction, x connected)` | `connected` 0: never answered |
| | `ListCallLog(t before, u limit)` | `a(tsssxxx)`, rows below; ids below `before` (0 for the newest), newest first |
| | `ListCallLogSlots(t before, u limit)` | `a(ty)`: id and SIM slot of the calls `ListCallLog` has for the same arguments; 0 unknown |
| | `DeleteLoggedCall(t id)` | `CallLogDeleted` follows |
| | signal `CallLogged(t id)` | a call that ended went into the log |
| | signal `CallLogDeleted(t id)` | |
| `org.dmail.Contacts1` | `List()` | `a(uss)`, `u`: id, name and number of each contact on the open SIM, and how many it has room for, 0 without a phone book. Waits for the reading right after the SIM opens. `NotReady` without an open SIM |
| | `Add(s name, s number)` | `u`: id. `TooLong` when either does not fit, `Full` when no contact does |
| | `Update(u id, s name, s number)` | `TooLong` as for `Add` |
| | `Delete(u id)` | |
| | signal `Changed()` | a contact changed, or another SIM, or none, is open |
| `org.dmail.Location1` | `State` | `s`: off (nobody asks), searching, fixed, unavailable (no GNSS engine, the modem failed, or the receiver's firmware is missing) |
| | `Position` | `(ddddddx)`: latitude, longitude (degrees), accuracy (m, radius of 68%), altitude above the WGS 84 ellipsoid (m), speed (m/s), heading (degrees from true north), fix time (Unix ms). NaN for what the fix lacks; all NaN and 0 before the first fix of a session |
| | `Accuracies` | `(ddd)`: vertical (m), speed (m/s) and heading (degrees) accuracy of `Position`, one standard deviation; NaN for what the fix lacks. Announced just before `Position` changes |
| | `Satellites` | `a(sqsddddbbbb)`: every signal the engine lists, one entry per satellite and band: constellation (`gps`, `glonass`, `galileo`, `beidou`, `qzss`, `sbas`, `navic`), number within it, band (`L1 C/A`, `L5`, `G1`, `E1`, `E5a`, `B1I`, `B1C`, `B2a` …, empty if unknown), carrier frequency (Hz), C/N0 (dB-Hz, NaN while not heard), elevation, azimuth (degrees), tracked, used in the last fix, has ephemeris, has almanac |
| | `SatellitesUsed` | `u`: in the last fix |
| | `SatellitesTracked` | `u`: heard now, each satellite once |
| | `Start()` | the caller wants location until `Stop` or until it leaves the bus |
| | `Stop()` | |
| | `WifiLocation` | `b`: GeoClue may send the access points around the phone to Positon for a position (Wi-Fi location, below). Off by default |
| | `SetWifiLocation(b enabled)` | saved; restarts GeoClue if it runs |

A SIM is `Slot` (`y`), `Main` (`b`), and as in `Modem1` `State`, `Technology`,
`Signal`, `Operator`, `Roaming`, `PinRetries`, `Number`, `Ims` and
`LastReject`. `State` is `disabled` for a SIM in the phone that is not used.
The main slot is listed even when it is empty.

A call log row is `(t id, s number, s direction, s outcome, x started, x
connected, x ended)`: the number is empty when withheld, direction `in` or
`out`, outcome `answered`, `missed`, `declined` or `unanswered`, the times in
Unix seconds, connected 0 if it never did.

Call states: `dialing`, `alerting` (the other phone rings), `incoming`,
`waiting` (incoming during another call), `active`, `held`, `ending`.

Message states: `sending`, `sent`, `failed`, `delivered`, `undelivered` and
`expired` going out; `received` coming in. Peers in signals are conversation
peers, as `ListConversations` names them. `before` 0 means the newest.

Access: root and the `dmail` group. Device config puts the phone's user in it.

Settings belong to dmail, one number per file in `/var/lib/dmail/`:
`data-enabled` (default 1), `delivery-reports` (0), `sim-slot` (1),
`sim-off` (the slot not used, 0 for none), `call-slot` and `message-slot` (0
follows the main SIM) and `wifi-location` (0). Apps change them with the setters; access to the bus is the permission.

## Device config

`dmail/device.toml` in the boot image's tail, from
`devices/<codename>/boot/tail/`, which the phone mounts at
`/usr/lib/modules/<release>/`: the data path is the kernel's, and `[ims]`
names the stock release the tail's firmware comes from, so they change
together. `/etc/dmail/device.toml` overrides it. A phone with neither has no
modem set up: dmail says so once, stays off the bus and waits to be stopped.

```toml
[data]
ipa_netdev = "rmnet_ipa0"
dpm = { ep_type = "embedded", iface = 1, rx = 2, tx = 24 }
qmap = "v5"
dl_datagrams = 16
dl_datagram_size = 8192
mtu_max = 1492
```

`qmap` is `"v5"` for an IPA v4.5 or later, `"v4"` before that (WDA QMAPv4:
QMAP with the MAPv4 checksum header and trailer).

With VoLTE or, on a Shannon modem, IMS, `[ims]` names the phone as its
stock Android does, from the stock build's properties (`device`, the code
name, only for SIT):

```toml
[ims]
manufacturer = "nubia"
model = "NX809J"
build = "BQ2A.250705.001-BP2A.250605.031.A3"
release = "16"
sdk = "36"
```

Where the modem reads a feature map from SMEM at start (OnePlus, through
the kernel's `project-info`), `[modem.feature_map]` names the partition, by
its label, and the byte offset of the XML `<Feature>` record in it. dmail
passes them to `modem-setup`, which only reads the partition:

```toml
[modem]
feature_map = { partition = "oplusreserve1", offset = 0x493000 }
```

A Shannon modem has a `[sit]` section instead of `[data]`:

```toml
[sit]
port = "wwan0sit0"
# the confpack as the CP sees it (over RFS) and as dmail reads it
confpack = "/mnt/vendor/modem_img/images/default/confpack"
cfg_db = "/run/stock-firmware/modem/images/default/confpack/cfg.db"
nr_mode = 1                 # 5G NSA only
preferred_network_type = 9  # LTE, WCDMA, GSM

# per-carrier extras, by confpack entry name, over the built-in
# sit/carriers.toml (ims_apn, ims_attach, ims_user_agent)
[sit.carrier.us_example]
ims_apn = "ims.example.net"
```

`modem-setup` and the rmtfs and tqftpserv units live in the same device tree.
They point at the phone's EFS copy, installed from `device-vault/<codename>/`;
the copy never enters this repo.

The device tree also enables systemd-resolved and links `/etc/resolv.conf` to
its stub; NetworkManager then hands Wi-Fi DNS to resolved by itself. On aston
the image masked resolved on 28 May, with no reason recorded; the mask was
removed on 2026-10-25.

## Denial and apps

- Denial's shell gets a dmail backend next to its ModemManager one, picked by
  which bus name exists, the way `NetworkService` picks NetworkManager or iwd.
  `MobileNetworkSnapshot` gains the network type; the ModemManager backend
  fills it from `AccessTechnologies`. The data tile calls `Data1.SetEnabled`,
  the SIM PIN panel calls `Modem1.UnlockPin`.
- Phone (denial-apps `apps/phone`) shows and sends the messages of
  `org.dmail.Messages1`. With two SIMs used it names the SIM of each message
  and call, and lets the user pick one per message and per call.
- Settings turns SIMs on and off, unlocks them, and chooses the ones for
  data, calls and new conversations. Denial's shell shows the main SIM only.
- New-SMS notifications come from Phone, as on Android, where the default
  SMS app posts them. Phone ships a small background service: a second
  binary in its crate, zbus only, no GPUI, started by a systemd user unit at
  login. It sleeps on D-Bus, wakes on `MessageReceived`, and posts the
  notification through `org.freedesktop.Notifications`. Tapping it opens
  Phone. dmail itself never notifies.
- Phone places and follows calls with
  `org.dmail.Voice1` and shows its call log. Another background
  service, calls-manager (`services/modem/calls-manager`), rings on an
  incoming call and posts it as a notification.
- The contacts apps show the SIM's contacts from `org.dmail.Contacts1` with
  the ones in the vCard folder. Phone also adds, changes and deletes them.

## Open

1. Why the network answers VoLTE-preferred-without-IMS with cause 7 is not
   known; boot step 4 avoids it. Should a cause 7 still come, the modem stops
   trying packet service until the radio goes off and on. Retrying goes against
   3GPP, so dmail reports it on Data1 and does not cycle the radio by itself;
   the user can, from Settings (`Modem1.RestartRadio`).
   Checked live on 2026-10-21: SMS routes are "transfer only", so dmail acks.
   NSA reporting still to check on roadstr.
2. Dual SIM with two SIMs in is untested: registration and calls on the
   second subscription, a SIM moving between the two sessions when the main
   one changes, and whether the modem keeps the second SIM's data-centric
   preference. VoLTE and call audio on the second SIM are not started (Dual
   SIM, limits).
3. SIT: the PIN message, the 2G/3G/NR signal blocks and 5G (type 9 and NR
   mode 1 are the tested values) are still to find. Without a SIM the CP
   leaves PS registration state unanswered. Whether the SIM status
   indication fires as the application turns ready is to see with a SIM;
   until then dmail asks every 3 s while it waits. The Pixel 6's firmware
   (`modem.bin` and NV) comes from the phone's own partitions: packaging
   still to do.
4. Location: in a country larger than about 1000 km the city may be too far
   off for a phone's very first fix (the serving cell could give a nearer
   place). `Location1` has no per-app permission: anyone in group `dmail` can
   start the engine; GeoClue's apps go through Denial's agent, and Android's
   ask inside Android.
