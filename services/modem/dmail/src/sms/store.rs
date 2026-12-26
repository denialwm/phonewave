//! The message store: every received PDU as it came, and the messages apps
//! see, multipart ones joined; the archive, the block list and the delivery
//! reports of sent parts. The call log is kept here too.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

use super::inbox::{Event, Inbox};
use super::pdu::{Deliver, Part, PortData};

/// Parts still missing after this long are shown as they are.
const PART_WAIT: i64 = 24 * 60 * 60;
/// Phone numbers name the same conversation when this many last digits match,
/// as on Android: the network sends +39 333…, the SIM's own number can lack
/// the plus, and people type 333…. Fewer digits than `MIN_DIGITS` must match
/// whole.
const MATCH_DIGITS: usize = 9;
const MIN_DIGITS: usize = 7;

/// The schema, one step per version. `PRAGMA user_version` counts the steps a
/// store has taken. New steps go at the end; shipped ones never change.
const MIGRATIONS: [&str; 7] = [
    // 1: messages and received PDUs. Stores from before versions were counted
    // have these tables already.
    "CREATE TABLE IF NOT EXISTS messages (
         id INTEGER PRIMARY KEY,
         peer TEXT NOT NULL,
         outgoing INTEGER NOT NULL,
         text TEXT NOT NULL,
         time INTEGER NOT NULL,
         state TEXT NOT NULL,
         read INTEGER NOT NULL
     );
     CREATE INDEX IF NOT EXISTS messages_by_peer ON messages (peer, time);
     CREATE TABLE IF NOT EXISTS received (
         pdu BLOB PRIMARY KEY,
         arrived INTEGER NOT NULL,
         peer TEXT NOT NULL,
         reference INTEGER,
         total INTEGER,
         sequence INTEGER,
         text TEXT NOT NULL,
         time INTEGER NOT NULL,
         message INTEGER
     );",
    // 2: blocked senders' messages kept apart, the archive, the block list,
    // a delivery report per sent part, and search over the text.
    "ALTER TABLE messages ADD COLUMN blocked INTEGER NOT NULL DEFAULT 0;
     CREATE TABLE archived (peer TEXT PRIMARY KEY);
     CREATE TABLE blocked_numbers (number TEXT PRIMARY KEY);
     CREATE TABLE reports (
         message INTEGER NOT NULL,
         reference INTEGER NOT NULL,
         outcome TEXT
     );
     CREATE INDEX reports_by_message ON reports (message);
     CREATE INDEX reports_by_reference ON reports (reference);
     CREATE VIRTUAL TABLE messages_text USING fts5 (
         text,
         content = 'messages',
         content_rowid = 'id',
         tokenize = 'unicode61 remove_diacritics 2'
     );
     INSERT INTO messages_text (messages_text) VALUES ('rebuild');
     CREATE TRIGGER messages_added AFTER INSERT ON messages BEGIN
         INSERT INTO messages_text (rowid, text) VALUES (new.id, new.text);
     END;
     CREATE TRIGGER messages_deleted AFTER DELETE ON messages BEGIN
         INSERT INTO messages_text (messages_text, rowid, text)
             VALUES ('delete', old.id, old.text);
         DELETE FROM reports WHERE message = old.id;
     END;",
    // 3: the call log.
    "CREATE TABLE calls (
         id INTEGER PRIMARY KEY,
         number TEXT NOT NULL,
         incoming INTEGER NOT NULL,
         outcome TEXT NOT NULL,
         started INTEGER NOT NULL,
         connected INTEGER NOT NULL,
         ended INTEGER NOT NULL
     );",
    // 4: application data stored as text, before dmail told it apart. A NUL
    // in a string breaks the bus connection of whoever sends it.
    "DELETE FROM messages WHERE instr(CAST(text AS BLOB), x'00') > 0;
     DELETE FROM received WHERE instr(CAST(text AS BLOB), x'00') > 0;",
    // 5: MMS. A notice waits in mms_notices until its message is fetched,
    // and stays, fetched, so a resent notice is known; the fetched message
    // is a row of messages (its text parts joined) with its parts' files.
    "CREATE TABLE mms_notices (
         transaction_id TEXT PRIMARY KEY,
         location TEXT NOT NULL,
         sender TEXT NOT NULL,
         size INTEGER,
         arrived INTEGER NOT NULL,
         expires INTEGER NOT NULL,
         attempts INTEGER NOT NULL DEFAULT 0,
         next_try INTEGER NOT NULL,
         message INTEGER
     );
     CREATE TABLE message_parts (
         message INTEGER NOT NULL,
         sequence INTEGER NOT NULL,
         content_type TEXT NOT NULL,
         name TEXT NOT NULL,
         path TEXT NOT NULL,
         size INTEGER NOT NULL,
         PRIMARY KEY (message, sequence)
     );
     CREATE TRIGGER message_parts_deleted AFTER DELETE ON messages BEGIN
         DELETE FROM message_parts WHERE message = old.id;
     END;",
    // 6: parts of application data split over several SMS (a long WAP push),
    // kept until the last one comes, as the SMS that carry them are acked.
    "CREATE TABLE port_parts (
         pdu BLOB PRIMARY KEY,
         arrived INTEGER NOT NULL,
         peer TEXT NOT NULL,
         port INTEGER NOT NULL,
         reference INTEGER NOT NULL,
         total INTEGER NOT NULL,
         sequence INTEGER NOT NULL,
         data BLOB NOT NULL
     );",
    // 7: the slot of the SIM each message, PDU and call went over; 0 where
    // that was not kept.
    "ALTER TABLE messages ADD COLUMN slot INTEGER NOT NULL DEFAULT 0;
     ALTER TABLE received ADD COLUMN slot INTEGER NOT NULL DEFAULT 0;
     ALTER TABLE calls ADD COLUMN slot INTEGER NOT NULL DEFAULT 0;",
];

pub struct Store {
    db: Connection,
    /// While the phone is locked the store is closed: this one is empty and
    /// keeps what comes in sealed for the unlock. See `super::inbox`.
    inbox: Option<Inbox>,
}

/// One row of `ListConversations`: peer, and of its last message the text,
/// time and whether it was outgoing; then the unread count.
pub type Conversation = (String, String, i64, bool, u32);
/// One row of `ListMessages`: id, outgoing, text, time, state.
pub type Entry = (u64, bool, String, i64, String);
/// One row of `Search`: the conversation's peer, then a `ListMessages` row.
pub type Found = (String, u64, bool, String, i64, String);
/// One row of `ListBlockedMessages`: id, sender, text, time.
pub type Blocked = (u64, String, String, i64);
/// An outgoing message to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub peer: String,
    pub text: String,
    /// The slot of the SIM it goes out on.
    pub slot: u8,
}

/// An MMS notice whose message is still to fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MmsNotice {
    pub transaction_id: String,
    pub location: String,
    pub sender: String,
    pub attempts: u32,
}

/// A part of a fetched MMS, its file written: content type, name, path,
/// size in octets.
pub type MmsPart = (String, String, String, u64);
/// One row of `ListConversationParts`: message id, index, content type,
/// name, size.
pub type PartRow = (u64, u32, String, String, u64);

/// One row of `ListCallLog`: id, number (empty when withheld), direction (`in`
/// or `out`), outcome, and the Unix times it started, connected (0 if it
/// never did) and ended.
pub type LoggedCall = (u64, String, String, String, i64, i64, i64);
/// The id of a message or a logged call, and the slot of the SIM it went
/// over; 0 where that was not kept.
pub type SlotRow = (u64, u8);

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> rusqlite::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    /// An empty store in place of the real one while the phone is locked:
    /// what would change the real one goes to `inbox`.
    pub fn locked(inbox: Inbox) -> rusqlite::Result<Self> {
        Ok(Self {
            inbox: Some(inbox),
            ..Self::in_memory()?
        })
    }

    pub fn is_locked(&self) -> bool {
        self.inbox.is_some()
    }

    /// What came while locked that has no sealed file.
    pub fn held(&self) -> &[(u8, Event)] {
        self.inbox.as_ref().map_or(&[], Inbox::held)
    }

    /// Keeps the event for the unlock when the store is locked.
    fn sealed(&mut self, slot: u8, event: impl FnOnce() -> Event) -> bool {
        match &mut self.inbox {
            Some(inbox) => {
                inbox.keep(slot, event());
                true
            }
            None => false,
        }
    }

    /// Takes the schema steps the store has not taken yet, each in a
    /// transaction of its own.
    fn init(mut db: Connection) -> rusqlite::Result<Self> {
        db.execute_batch("PRAGMA journal_mode = WAL")?;
        let done: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (version, sql) in (1u32..).zip(MIGRATIONS).skip(done as usize) {
            let tx = db.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", version)?;
            tx.commit()?;
        }
        Ok(Self { db, inbox: None })
    }

    /// Stores a PDU received on the SIM in `slot`. Returns the new message's
    /// id and conversation peer once it is complete; nothing for a part still waiting for the
    /// others, for a PDU stored before (the network resends what was not
    /// acked), or for a message from a blocked sender.
    pub fn receive(
        &mut self,
        pdu: &[u8],
        m: &Deliver,
        slot: u8,
        now: i64,
    ) -> rusqlite::Result<Option<(u64, String)>> {
        let arrived = now;
        if self.sealed(slot, || Event::Pdu {
            tpdu: pdu.to_vec(),
            arrived,
        }) {
            return Ok(None);
        }
        let time = m.time.unwrap_or(now);
        let tx = self.db.transaction()?;
        let added = tx.execute(
            "INSERT OR IGNORE INTO received
                 (pdu, arrived, peer, reference, total, sequence, text, time, slot)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                pdu,
                now,
                m.sender,
                m.part.map(|p| p.reference),
                m.part.map(|p| p.total),
                m.part.map(|p| p.sequence),
                m.text,
                time,
                slot
            ],
        )?;
        if added == 0 {
            return Ok(None);
        }
        let done = match m.part {
            None => {
                let (id, peer) = insert_incoming(&tx, &m.sender, &m.text, slot, time)?;
                tx.execute(
                    "UPDATE received SET message = ?1 WHERE pdu = ?2",
                    params![id as i64, pdu],
                )?;
                peer.map(|peer| (id, peer))
            }
            Some(p) => {
                let have: u32 = tx.query_row(
                    "SELECT COUNT(DISTINCT sequence) FROM received
                     WHERE peer = ?1 AND reference = ?2 AND total = ?3 AND slot = ?4
                         AND message IS NULL",
                    params![m.sender, p.reference, p.total, slot],
                    |r| r.get(0),
                )?;
                if have >= u32::from(p.total) {
                    join_parts(&tx, &m.sender, p.reference, p.total, slot)?
                } else {
                    None
                }
            }
        };
        tx.commit()?;
        Ok(done)
    }

    /// Keeps a part of application data split over several SMS. Returns the
    /// data joined once every part is here, and forgets the parts; nothing
    /// while some are missing, or for a PDU stored before. Groups whose last
    /// part never came are dropped after `PART_WAIT`.
    pub fn port_part(
        &mut self,
        pdu: &[u8],
        p: &PortData,
        part: Part,
        now: i64,
    ) -> rusqlite::Result<Option<Vec<u8>>> {
        if part.sequence == 0 || part.sequence > part.total {
            return Ok(None);
        }
        if self.sealed(0, || Event::Pdu {
            tpdu: pdu.to_vec(),
            arrived: now,
        }) {
            return Ok(None);
        }
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM port_parts WHERE arrived < ?1",
            [now - PART_WAIT],
        )?;
        let added = tx.execute(
            "INSERT OR IGNORE INTO port_parts
                 (pdu, arrived, peer, port, reference, total, sequence, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                pdu,
                now,
                p.sender,
                p.port,
                part.reference,
                part.total,
                part.sequence,
                p.data
            ],
        )?;
        if added == 0 {
            return Ok(None);
        }
        let group = params![p.sender, p.port, part.reference, part.total];
        let parts: Vec<(u8, Vec<u8>)> = tx
            .prepare(
                "SELECT sequence, data FROM port_parts
                 WHERE peer = ?1 AND port = ?2 AND reference = ?3 AND total = ?4
                 ORDER BY sequence, arrived",
            )?
            .query_map(group, |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut data = Vec::new();
        // Wider than a sequence number, so that 255 parts can complete.
        let mut next: u16 = 1;
        for (sequence, bytes) in parts {
            // A resent part under another PDU: the first copy counts.
            if u16::from(sequence) == next {
                data.extend_from_slice(&bytes);
                next += 1;
            }
        }
        if next <= u16::from(part.total) {
            tx.commit()?;
            return Ok(None);
        }
        tx.execute(
            "DELETE FROM port_parts
             WHERE peer = ?1 AND port = ?2 AND reference = ?3 AND total = ?4",
            group,
        )?;
        tx.commit()?;
        Ok(Some(data))
    }

    /// Keeps an MMS notice until its message is fetched. False when the
    /// notice was here already (the network resends what it thinks lost).
    pub fn mms_notice(
        &mut self,
        transaction_id: &str,
        location: &str,
        sender: &str,
        size: Option<u64>,
        now: i64,
        expires: i64,
    ) -> rusqlite::Result<bool> {
        if self.sealed(0, || Event::Notice {
            transaction_id: transaction_id.into(),
            location: location.into(),
            sender: sender.into(),
            size,
            arrived: now,
            expires,
        }) {
            return Ok(true);
        }
        Ok(self.db.execute(
            "INSERT OR IGNORE INTO mms_notices
                 (transaction_id, location, sender, size, arrived, expires, next_try)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5)",
            params![
                transaction_id,
                location,
                sender,
                size.map(|s| s as i64),
                now,
                expires
            ],
        )? > 0)
    }

    /// The notices to fetch at `now`, oldest first; expired ones are dropped.
    pub fn mms_due(&self, now: i64) -> rusqlite::Result<Vec<MmsNotice>> {
        self.db.execute(
            "DELETE FROM mms_notices WHERE message IS NULL AND expires <= ?1",
            [now],
        )?;
        let mut q = self.db.prepare(
            "SELECT transaction_id, location, sender, attempts FROM mms_notices
             WHERE message IS NULL AND next_try <= ?1 ORDER BY arrived",
        )?;
        q.query_map([now], |r| {
            Ok(MmsNotice {
                transaction_id: r.get(0)?,
                location: r.get(1)?,
                sender: r.get(2)?,
                attempts: r.get(3)?,
            })
        })?
        .collect()
    }

    /// When the next notice falls due, if any is waiting.
    pub fn mms_next(&self) -> rusqlite::Result<Option<i64>> {
        self.db.query_row(
            "SELECT MIN(next_try) FROM mms_notices WHERE message IS NULL",
            [],
            |r| r.get(0),
        )
    }

    /// A fetch failed: try again at `next_try`.
    pub fn mms_retry(&self, transaction_id: &str, next_try: i64) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE mms_notices SET attempts = attempts + 1, next_try = ?2
             WHERE transaction_id = ?1",
            params![transaction_id, next_try],
        )?;
        Ok(())
    }

    /// Stores a fetched MMS as a message with its parts, the files written
    /// already. Returns its id and conversation peer, as `receive`.
    pub fn mms_fetched(
        &mut self,
        transaction_id: &str,
        sender: &str,
        text: &str,
        slot: u8,
        time: i64,
        parts: &[MmsPart],
    ) -> rusqlite::Result<(u64, Option<String>)> {
        let tx = self.db.transaction()?;
        let (id, peer) = insert_incoming(&tx, sender, text, slot, time)?;
        for (sequence, (content_type, name, path, size)) in parts.iter().enumerate() {
            tx.execute(
                "INSERT INTO message_parts (message, sequence, content_type, name, path, size)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id as i64,
                    sequence as i64,
                    content_type,
                    name,
                    path,
                    *size as i64
                ],
            )?;
        }
        tx.execute(
            "UPDATE mms_notices SET message = ?2 WHERE transaction_id = ?1",
            params![transaction_id, id as i64],
        )?;
        tx.commit()?;
        Ok((id, peer))
    }

    /// A message's parts, in order; none for a text message.
    pub fn parts(&self, id: u64) -> rusqlite::Result<Vec<MmsPart>> {
        let mut q = self.db.prepare(
            "SELECT content_type, name, path, size FROM message_parts
             WHERE message = ?1 ORDER BY sequence",
        )?;
        q.query_map([id as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? as u64))
        })?
        .collect()
    }

    /// The attachments of a conversation's messages: message id, index in
    /// its parts, content type, name, size; by message, then index.
    pub fn conversation_parts(&self, peer: &str) -> rusqlite::Result<Vec<PartRow>> {
        let peer = conversation_peer(&self.db, peer)?;
        let rows: Vec<(u64, String, String, u64)> = self
            .db
            .prepare(
                "SELECT p.message, p.content_type, p.name, p.size
                 FROM message_parts p JOIN messages m ON m.id = p.message
                 WHERE m.peer = ?1 AND m.blocked = 0
                 ORDER BY p.message, p.sequence",
            )?
            .query_map([peer], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get(1)?,
                    r.get(2)?,
                    r.get::<_, i64>(3)? as u64,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::with_capacity(rows.len());
        let mut index = 0;
        for (i, (id, kind, name, size)) in rows.into_iter().enumerate() {
            index = if i > 0 && out.last().is_some_and(|r: &PartRow| r.0 == id) {
                index + 1
            } else {
                0
            };
            out.push((id, index, kind, name, size));
        }
        Ok(out)
    }

    /// Every part's file, and the transaction ids of notices still to fetch:
    /// what the MMS directory must keep.
    pub fn mms_kept(&self) -> rusqlite::Result<(Vec<String>, Vec<String>)> {
        let paths = self
            .db
            .prepare("SELECT path FROM message_parts")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let pending = self
            .db
            .prepare("SELECT transaction_id FROM mms_notices WHERE message IS NULL")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((paths, pending))
    }

    /// Ids of messages that have parts, for clearing away files whose
    /// message is gone.
    pub fn messages_with_parts(&self) -> rusqlite::Result<Vec<u64>> {
        let mut q = self
            .db
            .prepare("SELECT DISTINCT message FROM message_parts")?;
        q.query_map([], |r| r.get::<_, i64>(0).map(|v| v as u64))?
            .collect()
    }

    /// Shows multipart messages whose missing parts never came. Returns the new
    /// messages' ids and peers, blocked senders' left out.
    pub fn flush_stale_parts(&mut self, now: i64) -> rusqlite::Result<Vec<(u64, String)>> {
        let tx = self.db.transaction()?;
        let groups: Vec<(String, u16, u8, u8)> = tx
            .prepare(
                "SELECT peer, reference, total, slot FROM received
                 WHERE message IS NULL AND total IS NOT NULL
                 GROUP BY peer, reference, total, slot HAVING MIN(arrived) < ?1",
            )?
            .query_map([now - PART_WAIT], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut shown = Vec::new();
        for (peer, reference, total, slot) in groups {
            shown.extend(join_parts(&tx, &peer, reference, total, slot)?);
        }
        tx.commit()?;
        Ok(shown)
    }

    /// Adds an outgoing message in state `sending`, for the SIM in `slot`.
    /// Its conversation leaves the archive.
    pub fn add_outgoing(
        &mut self,
        peer: &str,
        text: &str,
        slot: u8,
        now: i64,
    ) -> rusqlite::Result<u64> {
        let tx = self.db.transaction()?;
        let peer = conversation_peer(&tx, peer)?;
        tx.execute(
            "INSERT INTO messages (peer, outgoing, text, time, state, read, slot)
             VALUES (?1, 1, ?2, ?3, 'sending', 1, ?4)",
            params![peer, text, now, slot],
        )?;
        let id = tx.last_insert_rowid() as u64;
        tx.execute("DELETE FROM archived WHERE peer = ?1", [peer])?;
        tx.commit()?;
        Ok(id)
    }

    /// An outgoing message.
    pub fn outgoing(&self, id: u64) -> rusqlite::Result<Option<Outgoing>> {
        self.db
            .query_row(
                "SELECT peer, text, slot FROM messages WHERE id = ?1 AND outgoing = 1",
                [id as i64],
                |r| {
                    Ok(Outgoing {
                        peer: r.get(0)?,
                        text: r.get(1)?,
                        slot: r.get(2)?,
                    })
                },
            )
            .optional()
    }

    /// The slot the newest message with `peer` went over; 0 for a new
    /// conversation, or where it was not kept.
    pub fn last_slot(&self, peer: &str) -> rusqlite::Result<u8> {
        let peer = conversation_peer(&self.db, peer)?;
        let slot = self
            .db
            .query_row(
                "SELECT slot FROM messages WHERE peer = ?1 AND blocked = 0
                 ORDER BY time DESC, id DESC LIMIT 1",
                [peer],
                |r| r.get(0),
            )
            .optional()?;
        Ok(slot.unwrap_or(0))
    }

    /// The slots the messages `messages` returns went over.
    pub fn message_slots(
        &self,
        peer: &str,
        before: i64,
        limit: u32,
    ) -> rusqlite::Result<Vec<SlotRow>> {
        let peer = conversation_peer(&self.db, peer)?;
        self.db
            .prepare(
                "SELECT id, slot FROM messages
                 WHERE peer = ?1 AND blocked = 0 AND time < ?2
                 ORDER BY time DESC, id DESC LIMIT ?3",
            )?
            .query_map(params![peer, before, limit], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get(1)?))
            })?
            .collect()
    }

    pub fn set_state(&self, id: u64, state: &str) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE messages SET state = ?2 WHERE id = ?1",
            params![id as i64, state],
        )?;
        Ok(())
    }

    /// Outgoing messages a restart cut off while sending.
    pub fn fail_unsent(&self) -> rusqlite::Result<Vec<u64>> {
        let ids = self
            .db
            .prepare("SELECT id FROM messages WHERE state = 'sending'")?
            .query_map([], |r| r.get::<_, i64>(0))?
            .map(|id| id.map(|id| id as u64))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        self.db.execute(
            "UPDATE messages SET state = 'failed' WHERE state = 'sending'",
            [],
        )?;
        Ok(ids)
    }

    /// Records that a sent part waits for its status report.
    pub fn await_report(&self, id: u64, reference: u16) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO reports (message, reference) VALUES (?1, ?2)",
            params![id as i64, reference],
        )?;
        Ok(())
    }

    /// Takes a status report's outcome, which came to the SIM in `slot`, for
    /// the newest part sent from it to `recipient` with `reference` and still
    /// waiting: each SIM counts its references by itself. Once every part of its
    /// message has one, a `sent` message becomes `delivered` if all parts
    /// were, else takes the first other outcome. Returns the message's id and
    /// new state then.
    pub fn report(
        &mut self,
        recipient: &str,
        reference: u8,
        outcome: &str,
        slot: u8,
    ) -> rusqlite::Result<Option<(u64, String)>> {
        if self.sealed(slot, || Event::Report {
            recipient: recipient.into(),
            reference,
            outcome: outcome.into(),
        }) {
            return Ok(None);
        }
        let tx = self.db.transaction()?;
        let waiting: Vec<(i64, i64, String)> = tx
            .prepare(
                "SELECT r.rowid, r.message, m.peer FROM reports r
                 JOIN messages m ON m.id = r.message
                 WHERE r.reference = ?1 AND r.outcome IS NULL
                     AND (m.slot = ?2 OR m.slot = 0 OR ?2 = 0)
                 ORDER BY r.rowid DESC",
            )?
            .query_map(params![reference, slot], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let Some((part, id, _)) = waiting
            .into_iter()
            .find(|(_, _, peer)| same_peer(peer, recipient))
        else {
            return Ok(None);
        };
        tx.execute(
            "UPDATE reports SET outcome = ?2 WHERE rowid = ?1",
            params![part, outcome],
        )?;
        let outcomes: Vec<Option<String>> = tx
            .prepare("SELECT outcome FROM reports WHERE message = ?1 ORDER BY rowid")?
            .query_map([id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let state: String =
            tx.query_row("SELECT state FROM messages WHERE id = ?1", [id], |r| {
                r.get(0)
            })?;
        let done = if state == "sent" && outcomes.iter().all(Option::is_some) {
            let state = outcomes
                .into_iter()
                .flatten()
                .find(|o| o != "delivered")
                .unwrap_or_else(|| "delivered".into());
            tx.execute(
                "UPDATE messages SET state = ?2 WHERE id = ?1",
                params![id, state],
            )?;
            Some((id as u64, state))
        } else {
            None
        };
        tx.commit()?;
        Ok(done)
    }

    /// MMS part files that moved from the folder `from` to `to`: their
    /// paths follow. Returns how many moved.
    pub fn move_parts(&self, from: &str, to: &str) -> rusqlite::Result<usize> {
        self.db.execute(
            "UPDATE message_parts SET path = ?2 || substr(path, length(?1) + 1)
             WHERE substr(path, 1, length(?1) + 1) = ?1 || '/'",
            params![from, to],
        )
    }

    /// Newest conversation first: the archived ones, or the others.
    pub fn conversations(&self, archived: bool) -> rusqlite::Result<Vec<Conversation>> {
        self.db
            .prepare(
                "SELECT m.peer, m.text, m.time, m.outgoing,
                     (SELECT COUNT(*) FROM messages u
                      WHERE u.peer = m.peer AND u.read = 0 AND u.blocked = 0)
                 FROM messages m
                 WHERE m.id = (SELECT id FROM messages l WHERE l.peer = m.peer AND l.blocked = 0
                               ORDER BY time DESC, id DESC LIMIT 1)
                     AND (m.peer IN (SELECT peer FROM archived)) = ?1
                 ORDER BY m.time DESC",
            )?
            .query_map([archived], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect()
    }

    /// Up to `limit` messages with `peer` older than `before`, newest first.
    pub fn messages(&self, peer: &str, before: i64, limit: u32) -> rusqlite::Result<Vec<Entry>> {
        let peer = conversation_peer(&self.db, peer)?;
        self.db
            .prepare(
                "SELECT id, outgoing, text, time, state FROM messages
                 WHERE peer = ?1 AND blocked = 0 AND time < ?2
                 ORDER BY time DESC, id DESC LIMIT ?3",
            )?
            .query_map(params![peer, before, limit], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            })?
            .collect()
    }

    /// Marks a conversation read. Returns its peer.
    pub fn mark_read(&self, peer: &str) -> rusqlite::Result<String> {
        let peer = conversation_peer(&self.db, peer)?;
        self.db.execute(
            "UPDATE messages SET read = 1 WHERE peer = ?1 AND blocked = 0",
            [&peer],
        )?;
        Ok(peer)
    }

    /// Deletes a message. The PDUs it came from stay, so the network resending
    /// one does not bring it back.
    pub fn delete(&self, id: u64) -> rusqlite::Result<bool> {
        Ok(self
            .db
            .execute("DELETE FROM messages WHERE id = ?1", [id as i64])?
            > 0)
    }

    /// Deletes a conversation's messages, as `delete` does, and its archive
    /// flag. Returns its peer; nothing if there was no such conversation.
    pub fn delete_conversation(&mut self, peer: &str) -> rusqlite::Result<Option<String>> {
        let tx = self.db.transaction()?;
        let peer = conversation_peer(&tx, peer)?;
        let deleted = tx.execute(
            "DELETE FROM messages WHERE peer = ?1 AND blocked = 0",
            [&peer],
        )?;
        tx.execute("DELETE FROM archived WHERE peer = ?1", [&peer])?;
        tx.commit()?;
        Ok((deleted > 0).then_some(peer))
    }

    /// Archives a conversation or brings it back. Returns its peer; nothing
    /// if there is no such conversation.
    pub fn set_archived(&self, peer: &str, archived: bool) -> rusqlite::Result<Option<String>> {
        let peer = conversation_peer(&self.db, peer)?;
        let exists: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE peer = ?1 AND blocked = 0)",
            [&peer],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        let sql = if archived {
            "INSERT OR IGNORE INTO archived (peer) VALUES (?1)"
        } else {
            "DELETE FROM archived WHERE peer = ?1"
        };
        self.db.execute(sql, [&peer])?;
        Ok(Some(peer))
    }

    /// Up to `limit` messages whose text has, for each word of `text`, a word
    /// starting with it; newest first, blocked senders' left out.
    pub fn search(&self, text: &str, limit: u32) -> rusqlite::Result<Vec<Found>> {
        // Each word becomes a quoted prefix, so FTS5 syntax in it stays text.
        let query: Vec<String> = text
            .split_whitespace()
            .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
            .collect();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        self.db
            .prepare(
                "SELECT m.peer, m.id, m.outgoing, m.text, m.time, m.state
                 FROM messages_text JOIN messages m ON m.id = messages_text.rowid
                 WHERE messages_text MATCH ?1 AND m.blocked = 0
                 ORDER BY m.time DESC, m.id DESC LIMIT ?2",
            )?
            .query_map(params![query.join(" "), limit], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect()
    }

    /// Blocks a number or sender name, unless an entry matching it is there.
    pub fn block(&self, number: &str) -> rusqlite::Result<()> {
        if !is_blocked(&self.db, number)? {
            self.db
                .execute("INSERT INTO blocked_numbers (number) VALUES (?1)", [number])?;
        }
        Ok(())
    }

    /// Removes every entry that matches `number`. What senders no longer
    /// blocked sent goes back to their conversations, read.
    pub fn unblock(&mut self, number: &str) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        for blocked in blocked_numbers(&tx)? {
            if same_peer(&blocked, number) {
                tx.execute("DELETE FROM blocked_numbers WHERE number = ?1", [blocked])?;
            }
        }
        let senders: Vec<String> = tx
            .prepare("SELECT DISTINCT peer FROM messages WHERE blocked = 1")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for sender in senders {
            if !is_blocked(&tx, &sender)? {
                let peer = conversation_peer(&tx, &sender)?;
                tx.execute(
                    "UPDATE messages SET blocked = 0, peer = ?2 WHERE blocked = 1 AND peer = ?1",
                    params![sender, peer],
                )?;
            }
        }
        tx.commit()
    }

    /// The block list, as the numbers were given.
    pub fn blocked(&self) -> rusqlite::Result<Vec<String>> {
        blocked_numbers(&self.db)
    }

    /// Up to `limit` messages from blocked senders older than `before`,
    /// newest first.
    pub fn blocked_messages(&self, before: i64, limit: u32) -> rusqlite::Result<Vec<Blocked>> {
        self.db
            .prepare(
                "SELECT id, peer, text, time FROM messages
                 WHERE blocked = 1 AND time < ?1 ORDER BY time DESC, id DESC LIMIT ?2",
            )?
            .query_map(params![before, limit], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect()
    }

    /// Adds a call on the SIM in `slot` that ended to the log; returns its id, none while the
    /// store is locked. Outcomes: answered, missed, declined (turned down
    /// here), unanswered (out).
    pub fn log_call(
        &mut self,
        number: &str,
        incoming: bool,
        outcome: &str,
        slot: u8,
        times: (i64, i64, i64),
    ) -> rusqlite::Result<Option<u64>> {
        if self.sealed(slot, || Event::Call {
            number: number.into(),
            incoming,
            outcome: outcome.into(),
            times,
        }) {
            return Ok(None);
        }
        let (started, connected, ended) = times;
        self.db.execute(
            "INSERT INTO calls (number, incoming, outcome, started, connected, ended, slot)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![number, incoming, outcome, started, connected, ended, slot],
        )?;
        Ok(Some(self.db.last_insert_rowid() as u64))
    }

    /// Up to `limit` logged calls with ids below `before` (0 for the newest),
    /// newest first.
    pub fn call_log(&self, before: u64, limit: u32) -> rusqlite::Result<Vec<LoggedCall>> {
        let before = if before == 0 { i64::MAX } else { before as i64 };
        self.db
            .prepare(
                "SELECT id, number, incoming, outcome, started, connected, ended FROM calls
                 WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
            )?
            .query_map(params![before, limit], |r| {
                let direction = if r.get(2)? { "in" } else { "out" };
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get(1)?,
                    direction.into(),
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect()
    }

    /// The slots the calls `call_log` returns went over.
    pub fn call_log_slots(&self, before: u64, limit: u32) -> rusqlite::Result<Vec<SlotRow>> {
        let before = if before == 0 { i64::MAX } else { before as i64 };
        self.db
            .prepare("SELECT id, slot FROM calls WHERE id < ?1 ORDER BY id DESC LIMIT ?2")?
            .query_map(params![before, limit], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get(1)?))
            })?
            .collect()
    }

    /// Whether there was such a logged call.
    pub fn delete_logged_call(&self, id: u64) -> rusqlite::Result<bool> {
        Ok(self
            .db
            .execute("DELETE FROM calls WHERE id = ?1", [id as i64])?
            == 1)
    }
}

/// The digits of a phone number, without its plus; None for a sender name.
fn phone_digits(peer: &str) -> Option<&str> {
    let digits = peer.strip_prefix('+').unwrap_or(peer);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

fn same_number(a: &str, b: &str) -> bool {
    if a.len().min(b.len()) < MIN_DIGITS {
        return a == b;
    }
    let n = a.len().min(b.len()).min(MATCH_DIGITS);
    a[a.len() - n..] == b[b.len() - n..]
}

/// Phone numbers match by `same_number`, sender names whole.
fn same_peer(a: &str, b: &str) -> bool {
    match (phone_digits(a), phone_digits(b)) {
        (Some(a), Some(b)) => same_number(a, b),
        _ => a == b,
    }
}

/// The conversation `peer` belongs to: the peer itself if it has one, else
/// one with the same number, else a new one named `peer`.
fn conversation_peer(db: &Connection, peer: &str) -> rusqlite::Result<String> {
    let peers: Vec<String> = db
        .prepare("SELECT DISTINCT peer FROM messages WHERE blocked = 0")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if peers.iter().any(|p| p == peer) {
        return Ok(peer.to_owned());
    }
    Ok(peers
        .into_iter()
        .find(|p| same_peer(p, peer))
        .unwrap_or_else(|| peer.to_owned()))
}

fn blocked_numbers(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT number FROM blocked_numbers ORDER BY number")?
        .query_map([], |r| r.get(0))?
        .collect()
}

fn is_blocked(db: &Connection, sender: &str) -> rusqlite::Result<bool> {
    Ok(blocked_numbers(db)?.iter().any(|b| same_peer(b, sender)))
}

/// Inserts an incoming message: unread into its conversation, which leaves
/// the archive, or, from a blocked sender, read into the blocked folder.
/// Returns its id, and its conversation peer unless the sender is blocked.
fn insert_incoming(
    tx: &rusqlite::Transaction,
    sender: &str,
    text: &str,
    slot: u8,
    time: i64,
) -> rusqlite::Result<(u64, Option<String>)> {
    let blocked = is_blocked(tx, sender)?;
    let peer = if blocked {
        sender.to_owned()
    } else {
        conversation_peer(tx, sender)?
    };
    tx.execute(
        "INSERT INTO messages (peer, outgoing, text, time, state, read, blocked, slot)
         VALUES (?1, 0, ?2, ?3, 'received', ?4, ?4, ?5)",
        params![peer, text, time, blocked, slot],
    )?;
    let id = tx.last_insert_rowid() as u64;
    if blocked {
        return Ok((id, None));
    }
    tx.execute("DELETE FROM archived WHERE peer = ?1", [&peer])?;
    Ok((id, Some(peer)))
}

/// Joins the waiting parts of one multipart message to one SIM, in order. Returns the
/// message's id and conversation peer, unless the sender is blocked.
fn join_parts(
    tx: &rusqlite::Transaction,
    sender: &str,
    reference: u16,
    total: u8,
    slot: u8,
) -> rusqlite::Result<Option<(u64, String)>> {
    let parts: Vec<(String, i64)> = tx
        .prepare(
            "SELECT text, time FROM received
             WHERE peer = ?1 AND reference = ?2 AND total = ?3 AND slot = ?4
                 AND message IS NULL
             GROUP BY sequence ORDER BY sequence",
        )?
        .query_map(params![sender, reference, total, slot], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let text: String = parts.iter().map(|(t, _)| t.as_str()).collect();
    let time = parts.iter().map(|&(_, t)| t).min().unwrap_or_default();
    let (id, peer) = insert_incoming(tx, sender, &text, slot, time)?;
    tx.execute(
        "UPDATE received SET message = ?1
         WHERE peer = ?2 AND reference = ?3 AND total = ?4 AND slot = ?5
             AND message IS NULL",
        params![id as i64, sender, reference, total, slot],
    )?;
    Ok(peer.map(|peer| (id, peer)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sms::pdu::Part;

    fn deliver(text: &str, part: Option<(u8, u8)>) -> Deliver {
        Deliver {
            sender: "+3900".into(),
            time: Some(100),
            text: text.into(),
            part: part.map(|(sequence, total)| Part {
                reference: 7,
                total,
                sequence,
            }),
        }
    }

    #[test]
    fn stores_once_and_joins_parts() {
        let mut s = Store::in_memory().unwrap();
        let (id, peer) = s
            .receive(b"a", &deliver("hi", None), 1, 200)
            .unwrap()
            .unwrap();
        assert_eq!(peer, "+3900");
        assert_eq!(s.receive(b"a", &deliver("hi", None), 1, 201).unwrap(), None);

        assert_eq!(
            s.receive(b"p2", &deliver(" world", Some((2, 2))), 1, 300)
                .unwrap(),
            None
        );
        let (joined, _) = s
            .receive(b"p1", &deliver("hello", Some((1, 2))), 1, 301)
            .unwrap()
            .unwrap();
        let all = s.messages("+3900", i64::MAX, 10).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|m| m.0 == joined && m.2 == "hello world"));
        assert!(all.iter().any(|m| m.0 == id && m.2 == "hi"));
        assert_eq!(s.conversations(false).unwrap()[0].4, 2);
        s.mark_read("+3900").unwrap();
        assert_eq!(s.conversations(false).unwrap()[0].4, 0);
    }

    #[test]
    fn shows_incomplete_parts_after_a_day() {
        let mut s = Store::in_memory().unwrap();
        assert_eq!(
            s.receive(b"p1", &deliver("half", Some((1, 2))), 1, 0)
                .unwrap(),
            None
        );
        assert!(s.flush_stale_parts(60).unwrap().is_empty());
        assert_eq!(s.flush_stale_parts(PART_WAIT + 1).unwrap().len(), 1);
        assert_eq!(s.messages("+3900", i64::MAX, 10).unwrap()[0].2, "half");
    }

    #[test]
    fn one_conversation_per_number() {
        let mut s = Store::in_memory().unwrap();
        s.add_outgoing("393331234567", "to self", 1, 1).unwrap();
        let mut m = deliver("back", None);
        m.sender = "+393331234567".into();
        let (_, peer) = s.receive(b"x", &m, 1, 2).unwrap().unwrap();
        assert_eq!(peer, "393331234567");
        s.add_outgoing("3331234567", "typed", 1, 3).unwrap();
        s.add_outgoing("Iliad", "name", 1, 4).unwrap();
        s.add_outgoing("+447700900123", "abroad", 1, 5).unwrap();
        assert_eq!(s.conversations(false).unwrap().len(), 3);
        assert_eq!(s.messages("+393331234567", i64::MAX, 9).unwrap().len(), 3);
        assert!(!same_number("12345", "912345"));
    }

    /// The schema and rows of a store from before versions were counted.
    const UNVERSIONED: &str = "
        CREATE TABLE messages (
            id INTEGER PRIMARY KEY, peer TEXT NOT NULL, outgoing INTEGER NOT NULL,
            text TEXT NOT NULL, time INTEGER NOT NULL, state TEXT NOT NULL,
            read INTEGER NOT NULL
        );
        CREATE INDEX messages_by_peer ON messages (peer, time);
        CREATE TABLE received (
            pdu BLOB PRIMARY KEY, arrived INTEGER NOT NULL, peer TEXT NOT NULL,
            reference INTEGER, total INTEGER, sequence INTEGER, text TEXT NOT NULL,
            time INTEGER NOT NULL, message INTEGER
        );
        INSERT INTO messages VALUES (1, '393331234567', 1, 'ciao a te', 10, 'sent', 1);
        INSERT INTO messages VALUES (2, '393331234567', 0, 'ciao di nuovo', 10, 'received', 0);
        INSERT INTO received VALUES (x'00', 10, '+393331234567', NULL, NULL, NULL,
                                     'ciao di nuovo', 10, 2);";

    fn version(s: &Store) -> usize {
        s.db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap() as usize
    }

    #[test]
    fn joins_port_data_parts() {
        let mut s = Store::in_memory().unwrap();
        let part = |reference, total, sequence| Part {
            reference,
            total,
            sequence,
        };
        let data = |b: &[u8]| PortData {
            sender: "+15550001111".into(),
            time: None,
            port: 2948,
            part: None,
            data: b.to_vec(),
        };
        // Out of order, one resent: joined in sequence once both are here
        assert_eq!(
            s.port_part(b"b", &data(b"BB"), part(7, 2, 2), 10).unwrap(),
            None
        );
        assert_eq!(
            s.port_part(b"b", &data(b"BB"), part(7, 2, 2), 11).unwrap(),
            None
        );
        assert_eq!(
            s.port_part(b"a", &data(b"A"), part(7, 2, 1), 12).unwrap(),
            Some(b"ABB".to_vec())
        );
        // The group is gone: its reference can come back
        assert_eq!(
            s.port_part(b"c", &data(b"C"), part(7, 2, 1), 13).unwrap(),
            None
        );
        // A part that never got its partner is dropped after a day
        assert_eq!(
            s.port_part(b"d", &data(b"D"), part(7, 2, 2), 14 + PART_WAIT)
                .unwrap(),
            None
        );
        // Nonsense sequences are not kept
        assert_eq!(
            s.port_part(b"e", &data(b"E"), part(8, 1, 0), 20).unwrap(),
            None
        );
        assert_eq!(
            s.port_part(b"f", &data(b"F"), part(8, 1, 2), 20).unwrap(),
            None
        );
        let left: u32 =
            s.db.query_row("SELECT COUNT(*) FROM port_parts", [], |r| r.get(0))
                .unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn joins_255_port_data_parts() {
        let mut s = Store::in_memory().unwrap();
        let data = PortData {
            sender: "+15550001111".into(),
            time: None,
            port: 2948,
            part: None,
            data: b"x".to_vec(),
        };
        for sequence in 1..=255u8 {
            let part = Part {
                reference: 9,
                total: 255,
                sequence,
            };
            let joined = s.port_part(&[sequence], &data, part, 10).unwrap();
            assert_eq!(joined.is_some(), sequence == 255);
        }
    }

    #[test]
    fn keeps_mms_notices_until_fetched() {
        let mut s = Store::in_memory().unwrap();
        assert!(
            s.mms_notice("T1", "http://m/1", "+15550001111", Some(10), 100, 1000)
                .unwrap()
        );
        // Resent: known
        assert!(
            !s.mms_notice("T1", "http://m/1", "+15550001111", Some(10), 105, 1000)
                .unwrap()
        );
        assert!(
            s.mms_notice("T2", "http://m/2", "+15550001111", None, 101, 150)
                .unwrap()
        );
        assert_eq!(s.mms_next().unwrap(), Some(100));
        let due = s.mms_due(120).unwrap();
        assert_eq!(
            due.iter()
                .map(|n| n.transaction_id.as_str())
                .collect::<Vec<_>>(),
            ["T1", "T2"]
        );
        s.mms_retry("T1", 200).unwrap();
        // T2 expired at 150
        assert!(s.mms_due(160).unwrap().is_empty());
        let due = s.mms_due(200).unwrap();
        assert_eq!((due.len(), due[0].attempts), (1, 1));
        let part = (
            "image/jpeg".to_owned(),
            "a.jpg".to_owned(),
            "/x/a.jpg".to_owned(),
            3,
        );
        let (id, peer) = s
            .mms_fetched(
                "T1",
                "+15550001111",
                "hi",
                1,
                90,
                std::slice::from_ref(&part),
            )
            .unwrap();
        assert_eq!(peer.as_deref(), Some("+15550001111"));
        assert_eq!(s.parts(id).unwrap(), [part]);
        assert_eq!(s.mms_next().unwrap(), None);
        assert_eq!(s.messages_with_parts().unwrap(), [id]);
        // A resent notice of a fetched message is still known
        assert!(
            !s.mms_notice("T1", "http://m/1", "+15550001111", None, 300, 1000)
                .unwrap()
        );
        assert!(s.delete(id).unwrap());
        assert!(s.parts(id).unwrap().is_empty());
    }

    #[test]
    fn migrates_an_unversioned_store() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(UNVERSIONED).unwrap();
        let mut s = Store::init(db).unwrap();
        assert_eq!(version(&s), MIGRATIONS.len());
        let conversations = s.conversations(false).unwrap();
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].4, 1);
        assert_eq!(s.messages("+393331234567", i64::MAX, 10).unwrap().len(), 2);
        // Old messages are searchable, and the store still knows the old PDU.
        assert_eq!(s.search("nuov", 10).unwrap()[0].1, 2);
        let m = Deliver {
            sender: "+393331234567".into(),
            time: Some(10),
            text: "ciao di nuovo".into(),
            part: None,
        };
        assert_eq!(s.receive(&[0], &m, 1, 20).unwrap(), None);
        // Opening it again takes no step twice.
        let s = Store::init(s.db).unwrap();
        assert_eq!(version(&s), MIGRATIONS.len());
    }

    #[test]
    fn drops_application_data_stored_as_text() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(MIGRATIONS[0]).unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        db.execute(
            "INSERT INTO messages (peer, outgoing, text, time, state, read)
             VALUES ('1234', 0, 'hello', 1, 'received', 0),
                    ('5678', 0, ?1, 2, 'received', 0)",
            ["\u{1}\u{6}\0\0data"],
        )
        .unwrap();
        let s = Store::init(db).unwrap();
        let conversations = s.conversations(false).unwrap();
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].0, "1234");
    }

    #[test]
    fn a_new_store_takes_every_step() {
        let s = Store::in_memory().unwrap();
        assert_eq!(version(&s), MIGRATIONS.len());
        assert!(s.conversations(false).unwrap().is_empty());
    }

    #[test]
    fn blocked_senders_go_to_their_own_folder() {
        let mut s = Store::in_memory().unwrap();
        s.add_outgoing("3331234567", "before", 1, 1).unwrap();
        s.block("3331234567").unwrap();
        s.block("+393331234567").unwrap();
        assert_eq!(s.blocked().unwrap(), ["3331234567"]);
        let mut m = deliver("spam", None);
        m.sender = "+393331234567".into();
        assert_eq!(s.receive(b"b1", &m, 1, 2).unwrap(), None);
        // Left out of the conversation, its unread count and search.
        let conversations = s.conversations(false).unwrap();
        assert_eq!(
            (conversations[0].1.as_str(), conversations[0].4),
            ("before", 0)
        );
        assert_eq!(s.messages("3331234567", i64::MAX, 9).unwrap().len(), 1);
        assert!(s.search("spam", 9).unwrap().is_empty());
        let blocked = s.blocked_messages(i64::MAX, 9).unwrap();
        assert_eq!(
            (blocked[0].1.as_str(), blocked[0].2.as_str()),
            ("+393331234567", "spam")
        );
        // Unblocking matches like conversations do, and brings the blocked
        // messages back into the conversation, read.
        s.unblock("+39 333").unwrap();
        assert_eq!(s.blocked().unwrap().len(), 1);
        s.unblock("00393331234567").unwrap();
        assert!(s.blocked().unwrap().is_empty());
        assert!(s.blocked_messages(i64::MAX, 9).unwrap().is_empty());
        let conversations = s.conversations(false).unwrap();
        assert_eq!(
            (conversations[0].1.as_str(), conversations[0].4),
            ("spam", 0)
        );
        assert_eq!(s.messages("3331234567", i64::MAX, 9).unwrap().len(), 2);
        m.text = "hello".into();
        let (_, peer) = s.receive(b"b2", &m, 1, 3).unwrap().unwrap();
        assert_eq!(peer, "3331234567");
    }

    #[test]
    fn new_messages_leave_the_archive() {
        let mut s = Store::in_memory().unwrap();
        s.receive(b"a1", &deliver("one", None), 1, 1).unwrap();
        assert_eq!(
            s.set_archived("+3900", true).unwrap().as_deref(),
            Some("+3900")
        );
        assert_eq!(s.set_archived("+3911", true).unwrap(), None);
        assert!(s.conversations(false).unwrap().is_empty());
        assert_eq!(s.conversations(true).unwrap()[0].0, "+3900");
        s.receive(b"a2", &deliver("two", None), 1, 2).unwrap();
        assert_eq!(s.conversations(false).unwrap().len(), 1);
        assert!(s.conversations(true).unwrap().is_empty());
        s.set_archived("+3900", true).unwrap();
        s.add_outgoing("+3900", "reply", 1, 3).unwrap();
        assert!(s.conversations(true).unwrap().is_empty());
    }

    #[test]
    fn deletes_and_searches_conversations() {
        let mut s = Store::in_memory().unwrap();
        s.add_outgoing("393331234567", "Città di Roma", 1, 1)
            .unwrap();
        s.add_outgoing("393331234567", "il codice è 1234", 1, 2)
            .unwrap();
        s.add_outgoing("+447700900123", "citta \"quoted\" OR", 1, 3)
            .unwrap();
        let found = s.search("citta", 9).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].0, "+447700900123");
        assert_eq!(s.search("CITT rom", 9).unwrap()[0].3, "Città di Roma");
        assert_eq!(s.search("\"quoted\" OR", 9).unwrap().len(), 1);
        assert!(s.search("  ", 9).unwrap().is_empty());
        assert!(s.search("!!", 9).unwrap().is_empty());
        assert_eq!(s.search("citta", 1).unwrap().len(), 1);

        assert_eq!(s.mark_read("3331234567").unwrap(), "393331234567");
        assert_eq!(
            s.delete_conversation("+393331234567").unwrap().as_deref(),
            Some("393331234567")
        );
        assert_eq!(s.delete_conversation("393331234567").unwrap(), None);
        assert_eq!(s.search("citta", 9).unwrap().len(), 1);
        assert_eq!(s.conversations(false).unwrap().len(), 1);
    }

    #[test]
    fn delivery_reports_settle_the_state() {
        let mut s = Store::in_memory().unwrap();
        let two = s.add_outgoing("393331234567", "long", 1, 1).unwrap();
        s.await_report(two, 5).unwrap();
        s.await_report(two, 6).unwrap();
        s.set_state(two, "sent").unwrap();
        assert_eq!(s.report("+393331234567", 5, "delivered", 1).unwrap(), None);
        // The same reference to someone else, or a report seen before.
        assert_eq!(s.report("+447700900123", 6, "delivered", 1).unwrap(), None);
        assert_eq!(s.report("+393331234567", 5, "delivered", 1).unwrap(), None);
        assert_eq!(
            s.report("+393331234567", 6, "delivered", 1).unwrap(),
            Some((two, "delivered".into()))
        );
        assert_eq!(
            s.messages("393331234567", i64::MAX, 1).unwrap()[0].4,
            "delivered"
        );

        // References wrap: the newest waiting part takes the report.
        let old = s.add_outgoing("393331234567", "old", 1, 2).unwrap();
        s.await_report(old, 7).unwrap();
        s.set_state(old, "sent").unwrap();
        let new = s.add_outgoing("393331234567", "new", 1, 3).unwrap();
        s.await_report(new, 7).unwrap();
        s.set_state(new, "sent").unwrap();
        assert_eq!(
            s.report("393331234567", 7, "expired", 1).unwrap(),
            Some((new, "expired".into()))
        );

        // A message that failed keeps its state.
        let failed = s.add_outgoing("393331234567", "half", 1, 4).unwrap();
        s.await_report(failed, 8).unwrap();
        s.set_state(failed, "failed").unwrap();
        assert_eq!(s.report("393331234567", 8, "delivered", 1).unwrap(), None);
        assert!(s.delete(failed).unwrap());
        let left: i64 =
            s.db.query_row("SELECT COUNT(*) FROM reports", [], |r| r.get(0))
                .unwrap();
        assert_eq!(left, 4);
    }

    #[test]
    fn outgoing_states() {
        let mut s = Store::in_memory().unwrap();
        let id = s.add_outgoing("+3901", "yo", 1, 5).unwrap();
        assert_eq!(s.fail_unsent().unwrap(), [id]);
        assert_eq!(s.messages("+3901", i64::MAX, 1).unwrap()[0].4, "failed");
        assert!(s.delete(id).unwrap());
    }

    #[test]
    fn logs_calls_newest_first() {
        let mut s = Store::in_memory().unwrap();
        let out = s
            .log_call("+3901", false, "answered", 1, (10, 14, 70))
            .unwrap()
            .unwrap();
        let missed = s
            .log_call("", true, "missed", 2, (100, 0, 130))
            .unwrap()
            .unwrap();
        let log = s.call_log(0, 10).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(
            log[0],
            (missed, "".into(), "in".into(), "missed".into(), 100, 0, 130)
        );
        assert_eq!(log[1].0, out);
        assert_eq!(log[1].2, "out");
        assert_eq!(s.call_log(missed, 10).unwrap().len(), 1);
        assert!(s.delete_logged_call(out).unwrap());
        assert!(!s.delete_logged_call(out).unwrap());
        assert_eq!(s.call_log(0, 10).unwrap().len(), 1);
    }

    #[test]
    fn keeps_the_sim_of_each_message() {
        let mut s = Store::in_memory().unwrap();
        assert_eq!(s.last_slot("+3900").unwrap(), 0);
        s.receive(b"a", &deliver("one", None), 1, 1).unwrap();
        s.receive(b"b", &deliver("two", None), 2, 2).unwrap();
        // Told apart by their time in the network, here the same.
        assert_eq!(s.last_slot("+3900").unwrap(), 2);
        let id = s.add_outgoing("+3900", "reply", 1, 200).unwrap();
        assert_eq!(s.outgoing(id).unwrap().unwrap().slot, 1);
        assert_eq!(s.last_slot("+3900").unwrap(), 1);
        let slots: Vec<u8> = s
            .message_slots("+3900", i64::MAX, 10)
            .unwrap()
            .into_iter()
            .map(|(_, slot)| slot)
            .collect();
        assert_eq!(slots, [1, 2, 1]);
    }

    #[test]
    fn parts_to_two_sims_are_two_messages() {
        let mut s = Store::in_memory().unwrap();
        let first = deliver("hello", Some((1, 2)));
        let second = deliver(" world", Some((2, 2)));
        assert_eq!(s.receive(b"1a", &first, 1, 1).unwrap(), None);
        assert_eq!(s.receive(b"2b", &second, 2, 2).unwrap(), None);
        assert!(s.receive(b"1b", &second, 1, 3).unwrap().is_some());
        assert!(s.receive(b"2a", &first, 2, 4).unwrap().is_some());
        let slots = s.message_slots("+3900", i64::MAX, 10).unwrap();
        assert_eq!(slots.iter().map(|r| r.1).collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn a_report_is_for_the_sim_it_came_to() {
        let mut s = Store::in_memory().unwrap();
        let ids = [1, 2].map(|slot| {
            let id = s.add_outgoing("+3901", "hi", slot, 1).unwrap();
            s.await_report(id, 9).unwrap();
            s.set_state(id, "sent").unwrap();
            id
        });
        for (slot, id) in [(1, ids[0]), (2, ids[1])] {
            assert_eq!(
                s.report("+3901", 9, "delivered", slot).unwrap(),
                Some((id, "delivered".into()))
            );
        }
    }
}
