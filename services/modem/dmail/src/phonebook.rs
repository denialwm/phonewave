//! The phone book on the SIM: names with one number each, in EF_ADN
//! (3GPP TS 31.102 4.4.2, TS 51.011 10.5.1). See DESIGN.md, SIM contacts.
//!
//! What a record holds and which files make up the phone book is the same
//! behind every modem; how a file is reached is the modem's, as a `Card`.

use std::fmt;

use async_channel::{Receiver, Sender};
use async_executor::{LocalExecutor, Task};

use crate::bus::{Bus, Error, Reply};
use crate::daemon::log;
use crate::sms::gsm7;

/// DF_PHONEBOOK under DF_TELECOM, where every application of the card
/// shares it, and the USIM's own. Phones use the first when a card has both.
const PHONEBOOKS: [&[u16]; 2] = [&[0x7f10, 0x5f3a], &[0x7fff, 0x5f3a]];
const EF_PBR: u16 = 0x4f30;
/// A card without EF_PBR keeps its phone book right under DF_TELECOM.
const DF_TELECOM: &[u16] = &[0x7f10];
const EF_ADN: u16 = 0x6f3a;
const EF_EXT1: u16 = 0x6f4a;

/// What follows the name in an EF_ADN record.
const TAIL: usize = 14;
/// Digits in an EF_ADN record; more go to EF_EXT1.
const DIGITS: usize = 20;
/// Unused bytes, and a link to no record.
const NONE: u8 = 0xff;

/// A file on the card: the directories from the MF, then its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct File {
    pub path: &'static [u16],
    pub id: u16,
}

impl fmt::Display for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for dir in self.path {
            write!(f, "{dir:04X}/")?;
        }
        write!(f, "{:04X}", self.id)
    }
}

/// The shape of a record file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Records {
    pub size: u8,
    pub count: u8,
}

/// Record files on the open SIM. Records count from 1. Errors are words for
/// the log.
#[allow(async_fn_in_trait)]
pub trait Card {
    /// None when the card has no such file.
    async fn records(&self, file: File) -> Result<Option<Records>, String>;
    async fn read(&self, file: File, record: u8, size: u8) -> Result<Vec<u8>, String>;
    async fn write(&self, file: File, record: u8, data: &[u8]) -> Result<(), String>;
    /// Nothing more to do for now: lets go of what the modem lends.
    async fn rest(&self) {}
}

/// Reads a file's shape from what SELECT answers: an FCP template (TS 102
/// 221 11.1.1.3) or the older response of a 2G card (TS 51.011 9.2.1).
pub fn parse_select(p: &[u8]) -> Option<Records> {
    if p.first() != Some(&0x62) {
        // File size, id, type (4, an EF), ... structure (1, linear fixed),
        // record length.
        let size = *p.get(14)?;
        if p[6] != 4 || p[13] != 1 || size == 0 {
            return None;
        }
        let total = u16::from_be_bytes([p[2], p[3]]);
        let count = u8::try_from(total / u16::from(size)).ok()?;
        return Some(Records { size, count });
    }
    let body = match p.get(1)? {
        0x81 => p.get(3..)?,
        _ => p.get(2..)?,
    };
    // File descriptor: structure (2, linear fixed, in the low bits), data
    // coding, record length, record count.
    match tlvs(body).find(|(tag, _)| *tag == 0x82)?.1 {
        &[kind, _, 0, size, count] if kind & 7 == 2 && size > 0 => Some(Records { size, count }),
        _ => None,
    }
}

/// Tag, length, value, up to padding or the end.
fn tlvs(mut p: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let (&tag, &len) = (p.first()?, p.get(1)?);
        if tag == NONE || tag == 0 {
            return None;
        }
        let value = p.get(2..2 + usize::from(len))?;
        p = &p[2 + usize::from(len)..];
        Some((tag, value))
    })
}

/// The files of one part of the phone book, as an EF_PBR record lists them.
/// Record N of EF_ADN goes with record N of `beside` and of `index`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Part {
    adn: File,
    ext1: Option<File>,
    /// More about a contact, record for record: its second name, more
    /// numbers, email.
    beside: Vec<File>,
    /// The same, in records that `index` (EF_IAP) names: byte N of it is
    /// the record in file N here.
    index: Option<File>,
    indexed: Vec<File>,
}

impl Part {
    fn parse(path: &'static [u16], record: &[u8]) -> Option<Self> {
        const ADN: u8 = 0xc0;
        const IAP: u8 = 0xc1;
        const EXT1: u8 = 0xc2;
        // Second name, more numbers, email.
        const MORE: [u8; 3] = [0xc3, 0xc4, 0xca];
        let mut part = Part {
            adn: File { path, id: 0 },
            ext1: None,
            beside: Vec::new(),
            index: None,
            indexed: Vec::new(),
        };
        for (kind, files) in tlvs(record) {
            for (tag, value) in tlvs(files) {
                let &[hi, lo, ..] = value else {
                    continue;
                };
                let id = u16::from_be_bytes([hi, lo]);
                let file = File { path, id };
                match (kind, tag) {
                    (0xa8, ADN) => part.adn = file,
                    (0xa8, IAP) => part.index = Some(file),
                    (0xa8, tag) if MORE.contains(&tag) => part.beside.push(file),
                    // Every file counts: its place is its byte in EF_IAP.
                    (0xa9, _) => part.indexed.push(file),
                    (0xaa, EXT1) => part.ext1 = Some(file),
                    _ => {}
                }
            }
        }
        (part.adn.id != 0).then_some(part)
    }
}

/// The text of an alpha field: the GSM default alphabet or one of three
/// UCS2 forms (TS 102 221 Annex A), padded with 0xff.
pub fn decode_alpha(field: &[u8]) -> String {
    // Characters of the GSM alphabet below 0x80, else an offset from `base`.
    let mixed = |chars: &[u8], base: u16| {
        let mut text = String::new();
        for run in chars.chunk_by(|a, b| (a ^ b) & 0x80 == 0) {
            if run[0] & 0x80 == 0 {
                text += &gsm7::decode(run);
            } else {
                let codes = run
                    .iter()
                    .map(|b| base.wrapping_add(u16::from(b & 0x7f)))
                    .collect::<Vec<_>>();
                text += &String::from_utf16_lossy(&codes);
            }
        }
        text
    };
    let some = |chars: &'_ [u8], count: u8| chars[..chars.len().min(count.into())].to_vec();
    let text = match field {
        [0x80, codes @ ..] => {
            let codes: Vec<u16> = codes
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .take_while(|&c| c != 0xffff)
                .collect();
            String::from_utf16_lossy(&codes)
        }
        [0x81, count, base, chars @ ..] => mixed(&some(chars, *count), u16::from(*base) << 7),
        [0x82, count, hi, lo, chars @ ..] => {
            mixed(&some(chars, *count), u16::from_be_bytes([*hi, *lo]))
        }
        _ => {
            let end = field.iter().position(|&b| b == NONE);
            gsm7::decode(&field[..end.unwrap_or(field.len())])
        }
    };
    text.trim().to_owned()
}

/// `text` in the shortest form an alpha field takes.
fn encode_alpha(text: &str) -> Vec<u8> {
    if let Some(septets) = gsm7::encode(text) {
        return septets;
    }
    let mut full = vec![0x80];
    full.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
    match one_page(text) {
        Some(short) if short.len() < full.len() => short,
        _ => full,
    }
}

/// The 0x81 form: characters outside the GSM alphabet are all from one page
/// of 128, such as Greek or Cyrillic.
fn one_page(text: &str) -> Option<Vec<u8>> {
    let mut page = None;
    let mut chars = Vec::new();
    for c in text.chars() {
        if let Some(septets) = gsm7::encode(c.encode_utf8(&mut [0; 4])) {
            chars.extend(septets);
            continue;
        }
        let code = u32::from(c);
        let its = u8::try_from(code >> 7).ok()?;
        if *page.get_or_insert(its) != its {
            return None;
        }
        chars.push(0x80 | (code & 0x7f) as u8);
    }
    let mut out = vec![0x81, u8::try_from(chars.len()).ok()?, page?];
    out.extend(chars);
    Some(out)
}

/// The digits of a number field (TS 24.008 10.5.4.7), low half first.
fn decode_digits(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|b| [b & 0xf, b >> 4])
        .filter_map(|half| match half {
            0..=9 => Some(char::from(b'0' + half)),
            0xa => Some('*'),
            0xb => Some('#'),
            // A pause.
            0xc => Some(','),
            _ => None,
        })
        .collect()
}

/// A number as typed, without the marks people write in it: whether it is
/// international, and the half byte of each digit. None if it is no number.
fn encode_digits(number: &str) -> Option<(bool, Vec<u8>)> {
    let number = number.trim();
    let digits = number.strip_prefix('+');
    let halves: Option<Vec<u8>> = digits
        .unwrap_or(number)
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '.' | '(' | ')' | '/' | '\u{a0}'))
        .map(|c| match c {
            '0'..='9' => Some(c as u8 - b'0'),
            '*' => Some(0xa),
            '#' => Some(0xb),
            ',' => Some(0xc),
            _ => None,
        })
        .collect();
    halves
        .filter(|halves| !halves.is_empty())
        .map(|halves| (digits.is_some(), halves))
}

/// A name and its number, as one EF_ADN record holds them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    number: String,
    /// The EF_EXT1 record with the rest of a long number.
    more: Option<u8>,
}

impl Entry {
    /// None for a free record.
    fn decode(record: &[u8]) -> Option<Self> {
        let (name, tail) = record.split_at_checked(record.len().checked_sub(TAIL)?)?;
        // The length counts the type byte; 0xff for no number.
        let used = match tail[0] {
            len @ 1..=11 => usize::from(len) - 1,
            _ => 0,
        };
        let mut number = decode_digits(&tail[2..2 + used]);
        if !number.is_empty() && tail[1] >> 4 & 7 == 1 {
            number.insert(0, '+');
        }
        let name = decode_alpha(name);
        if name.is_empty() && number.is_empty() {
            return None;
        }
        Some(Entry {
            name,
            number,
            more: (tail[13] != NONE && tail[13] != 0).then_some(tail[13]),
        })
    }
}

/// An EF_ADN record of `size` bytes with `name` and `number`.
fn encode(size: u8, name: &str, number: &str) -> Result<Vec<u8>, Error> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidArgs("no name".into()));
    }
    let (international, halves) =
        encode_digits(number).ok_or_else(|| Error::InvalidArgs("not a phone number".into()))?;
    if halves.len() > DIGITS {
        return Err(Error::TooLong(format!(
            "the SIM holds numbers of up to {DIGITS} digits"
        )));
    }
    let room = usize::from(size).saturating_sub(TAIL);
    let mut record = encode_alpha(name);
    if record.len() > room {
        return Err(Error::TooLong(format!(
            "the name takes {} bytes, the SIM has room for {room}",
            record.len()
        )));
    }
    record.resize(room, NONE);
    record.push(1 + halves.len().div_ceil(2) as u8);
    record.push(if international { 0x91 } else { 0x81 });
    record.extend(
        halves
            .chunks(2)
            .map(|pair| pair[0] | pair.get(1).unwrap_or(&0xf) << 4),
    );
    record.resize(room + TAIL, NONE);
    Ok(record)
}

/// A record of the phone book: what it holds, as read from the card.
struct Slot {
    part: usize,
    record: u8,
    raw: Vec<u8>,
    entry: Option<Entry>,
}

impl Slot {
    /// The contact's id on the bus.
    fn id(&self) -> u32 {
        (self.part as u32) << 8 | u32::from(self.record)
    }
}

/// Id, name, number.
pub type Contact = (u32, String, String);
/// The contacts, and how many the SIM has room for.
pub type Listing = (Vec<Contact>, u32);

/// The whole phone book, as read from the card.
struct Book {
    parts: Vec<Part>,
    slots: Vec<Slot>,
}

impl Book {
    async fn read<C: Card>(card: &C) -> Result<Self, String> {
        let parts = parts(card).await?;
        let mut slots = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            let Some(records) = card.records(part.adn).await? else {
                continue;
            };
            for record in 1..=records.count {
                let raw = card.read(part.adn, record, records.size).await?;
                let mut entry = Entry::decode(&raw);
                if let (Some(entry), Some(ext1)) = (&mut entry, part.ext1)
                    && let Some(more) = entry.more
                {
                    match rest_of_number(card, ext1, more).await {
                        Ok(rest) => entry.number += &rest,
                        Err(e) => log(format!("SIM contacts: {ext1}: {e}")),
                    }
                }
                slots.push(Slot {
                    part: index,
                    record,
                    raw,
                    entry,
                });
            }
        }
        Ok(Self { parts, slots })
    }

    fn list(&self) -> Listing {
        let contacts = self
            .slots
            .iter()
            .filter_map(|slot| {
                let entry = slot.entry.as_ref()?;
                Some((slot.id(), entry.name.clone(), entry.number.clone()))
            })
            .collect();
        (contacts, self.slots.len() as u32)
    }

    /// The slot of the contact with `id`, once the card is seen to still
    /// hold there what was read. Nothing is written over anything else.
    async fn held<C: Card>(&self, card: &C, id: u32) -> Result<usize, Failure> {
        let index = self
            .slots
            .iter()
            .position(|slot| slot.id() == id && slot.entry.is_some())
            .ok_or_else(|| Error::Failed(format!("no SIM contact {id}")))?;
        self.unchanged(card, index).await?;
        Ok(index)
    }

    async fn unchanged<C: Card>(&self, card: &C, index: usize) -> Result<(), Failure> {
        let slot = &self.slots[index];
        let adn = self.parts[slot.part].adn;
        let now = card.read(adn, slot.record, slot.raw.len() as u8).await?;
        if now == slot.raw {
            return Ok(());
        }
        Err(Failure::Stale)
    }

    /// Writes a contact over the one with `id`, or into a free record.
    async fn save<C: Card>(
        &mut self,
        card: &C,
        id: Option<u32>,
        name: &str,
        number: &str,
    ) -> Result<u32, Failure> {
        let index = match id {
            Some(id) => self.held(card, id).await?,
            None => {
                let free = self.slots.iter().position(|slot| slot.entry.is_none());
                let index = free.ok_or_else(|| Error::Full("the SIM has no room left".into()))?;
                self.unchanged(card, index).await?;
                index
            }
        };
        let slot = &self.slots[index];
        let part = &self.parts[slot.part];
        let raw = encode(slot.raw.len() as u8, name, number)?;
        card.write(part.adn, slot.record, &raw).await?;
        let old = slot.entry.as_ref().and_then(|entry| entry.more);
        if let (Some(ext1), Some(more)) = (part.ext1, old) {
            blank(card, ext1, more).await;
        }
        let slot = &mut self.slots[index];
        slot.entry = Entry::decode(&raw);
        slot.raw = raw;
        Ok(slot.id())
    }

    /// Frees the record of the contact with `id`, and those of its email
    /// and other numbers, which would else go to the next contact there.
    async fn delete<C: Card>(&mut self, card: &C, id: u32) -> Result<(), Failure> {
        let index = self.held(card, id).await?;
        let slot = &self.slots[index];
        let part = &self.parts[slot.part];
        if let Some(iap) = part.index {
            match whole_record(card, iap, slot.record).await {
                Ok(links) => {
                    for (&file, &record) in part.indexed.iter().zip(&links) {
                        if record != NONE && record != 0 {
                            blank(card, file, record).await;
                        }
                    }
                    blank(card, iap, slot.record).await;
                }
                Err(e) => log(format!("SIM contacts: {iap}: {e}")),
            }
        }
        for &file in &part.beside {
            blank(card, file, slot.record).await;
        }
        if let (Some(ext1), Some(more)) =
            (part.ext1, slot.entry.as_ref().and_then(|entry| entry.more))
        {
            blank(card, ext1, more).await;
        }
        let raw = vec![NONE; slot.raw.len()];
        card.write(part.adn, slot.record, &raw).await?;
        let slot = &mut self.slots[index];
        slot.entry = None;
        slot.raw = raw;
        Ok(())
    }
}

/// Finds the files the phone book is in.
async fn parts<C: Card>(card: &C) -> Result<Vec<Part>, String> {
    for path in PHONEBOOKS {
        let pbr = File { path, id: EF_PBR };
        let Some(records) = card.records(pbr).await? else {
            continue;
        };
        let mut parts = Vec::new();
        for record in 1..=records.count {
            let raw = card.read(pbr, record, records.size).await?;
            parts.extend(Part::parse(path, &raw));
        }
        if !parts.is_empty() {
            return Ok(parts);
        }
    }
    let file = |id| File {
        path: DF_TELECOM,
        id,
    };
    Ok(vec![Part {
        adn: file(EF_ADN),
        ext1: Some(file(EF_EXT1)),
        beside: Vec::new(),
        index: None,
        indexed: Vec::new(),
    }])
}

async fn whole_record<C: Card>(card: &C, file: File, record: u8) -> Result<Vec<u8>, String> {
    match card.records(file).await? {
        Some(records) if (1..=records.count).contains(&record) => {
            card.read(file, record, records.size).await
        }
        _ => Err(format!("no record {record}")),
    }
}

/// The digits an EF_EXT1 record adds: type 2 (additional data), a length,
/// the digits.
async fn rest_of_number<C: Card>(card: &C, ext1: File, record: u8) -> Result<String, String> {
    match whole_record(card, ext1, record).await?.as_slice() {
        [2, len @ 1..=10, digits @ ..] if digits.len() >= usize::from(*len) => {
            Ok(decode_digits(&digits[..usize::from(*len)]))
        }
        _ => Err(format!("record {record} is no number")),
    }
}

/// Empties a record that only served a contact. A failure leaves bytes no
/// one reads, so it is only logged.
async fn blank<C: Card>(card: &C, file: File, record: u8) {
    let blanked = async {
        match card.records(file).await? {
            Some(records) if (1..=records.count).contains(&record) => {
                let empty = vec![NONE; records.size.into()];
                card.write(file, record, &empty).await
            }
            _ => Ok(()),
        }
    };
    if let Err(e) = blanked.await {
        log(format!(
            "SIM contacts: emptying {file} record {record}: {e}"
        ));
    }
}

/// Why a change did not happen.
enum Failure {
    /// The caller's to know.
    Refused(Error),
    /// The card no longer holds what was read.
    Stale,
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Failure::Refused(e)
    }
}

impl From<String> for Failure {
    fn from(e: String) -> Self {
        Failure::Refused(card_error(e))
    }
}

fn card_error(e: String) -> Error {
    Error::Failed(format!("the SIM's phone book: {e}"))
}

pub enum Request {
    List(Sender<Result<Listing, Error>>),
    /// A new contact, or new words for the one with this id.
    Save(Option<u32>, String, String, Sender<Result<u32, Error>>),
    Delete(u32, Reply),
}

impl Request {
    /// Answers without a SIM to ask.
    pub fn refuse(self, e: Error) {
        let _ = match self {
            Request::List(reply) => reply.try_send(Err(e)).is_ok(),
            Request::Save(_, _, _, reply) => reply.try_send(Err(e)).is_ok(),
            Request::Delete(_, reply) => reply.try_send(Err(e)).is_ok(),
        };
    }

    pub fn refuse_closed(self) {
        self.refuse(Error::NotReady("no SIM is open".into()));
    }
}

/// The open SIM's phone book. A task of its own reads it once, as the SIM
/// opens, and keeps it: hundreds of records take seconds, and neither calls
/// nor the caller's name may wait for them. Dropped with the SIM.
pub struct Phonebook {
    requests: Sender<Request>,
    _task: Task<()>,
}

/// Set on the bus ids of the second SIM's contacts, whose records count from
/// the start again. No phone book has this many parts.
const SECOND: u32 = 1 << 31;

/// Takes a request to the SIM it is about, `main` or `second`, where open: a
/// new contact goes on the main one, and the list has both.
pub fn route(
    ex: &LocalExecutor<'static>,
    main: Option<&Phonebook>,
    second: Option<&Phonebook>,
    request: Request,
) {
    let (main, second) = match (main, second) {
        (Some(main), Some(second)) => (main, second),
        (Some(main), None) => return main.ask(request),
        (None, second) => {
            let held = match &request {
                Request::List(_) => true,
                Request::Save(id, ..) => id.is_none_or(|id| id & SECOND != 0),
                Request::Delete(id, _) => id & SECOND != 0,
            };
            return match second.filter(|_| held) {
                Some(second) => ask_second(ex, second, request),
                None => request.refuse_closed(),
            };
        }
    };
    match request {
        Request::List(reply) => {
            let (from_main, main_list) = async_channel::bounded(1);
            let (from_second, second_list) = async_channel::bounded(1);
            main.ask(Request::List(from_main));
            second.ask(Request::List(from_second));
            ex.spawn(async move {
                // Dropped unanswered when a SIM closes meanwhile.
                let closed = |_| Err(Error::NotReady("the SIM went away".into()));
                let main = main_list.recv().await.unwrap_or_else(closed);
                let second = second_list.recv().await.unwrap_or_else(closed);
                let _ = reply.try_send(join(main, second.map(of_second)));
            })
            .detach();
        }
        Request::Save(Some(id), ..) | Request::Delete(id, _) if id & SECOND != 0 => {
            ask_second(ex, second, request);
        }
        request => main.ask(request),
    }
}

/// Asks the second SIM's phone book, whose own ids lack `SECOND`.
fn ask_second(ex: &LocalExecutor<'static>, second: &Phonebook, request: Request) {
    match request {
        Request::List(reply) => {
            let (from, list) = async_channel::bounded(1);
            second.ask(Request::List(from));
            ex.spawn(async move {
                if let Ok(list) = list.recv().await {
                    let _ = reply.try_send(list.map(of_second));
                }
            })
            .detach();
        }
        Request::Save(id, name, number, reply) => {
            let (from, saved) = async_channel::bounded(1);
            let id = id.map(|id| id & !SECOND);
            second.ask(Request::Save(id, name, number, from));
            ex.spawn(async move {
                if let Ok(saved) = saved.recv().await {
                    let _ = reply.try_send(saved.map(|id| id | SECOND));
                }
            })
            .detach();
        }
        Request::Delete(id, reply) => second.ask(Request::Delete(id & !SECOND, reply)),
    }
}

/// The second SIM's list as it goes on the bus.
fn of_second((mut contacts, room): Listing) -> Listing {
    for contact in &mut contacts {
        contact.0 |= SECOND;
    }
    (contacts, room)
}

/// Both SIMs' lists; one that cannot be read leaves the other.
fn join(main: Result<Listing, Error>, second: Result<Listing, Error>) -> Result<Listing, Error> {
    match (main, second) {
        (Ok((mut contacts, room)), Ok((more, more_room))) => {
            contacts.extend(more);
            Ok((contacts, room + more_room))
        }
        (Ok(list), Err(_)) | (Err(_), Ok(list)) => Ok(list),
        (Err(e), Err(_)) => Err(e),
    }
}

impl Phonebook {
    pub fn open(ex: &LocalExecutor<'static>, bus: Bus, card: impl Card + 'static) -> Self {
        let (requests, queue) = async_channel::unbounded();
        Self {
            requests,
            _task: ex.spawn(serve(card, queue, move || bus.contacts_changed())),
        }
    }

    pub fn ask(&self, request: Request) {
        // Closed only with the task, and that with this.
        let _ = self.requests.try_send(request);
    }
}

async fn serve<C: Card>(card: C, queue: Receiver<Request>, changed: impl Fn()) {
    // A failure is tried again on the next request.
    let mut book = read(&card).await.ok();
    loop {
        if queue.is_empty() {
            card.rest().await;
        }
        let Ok(request) = queue.recv().await else {
            return;
        };
        answer(&card, &mut book, request, &changed).await;
    }
}

/// Reads the phone book; an error is logged, and an answer for the caller.
async fn read<C: Card>(card: &C) -> Result<Book, Error> {
    match Book::read(card).await {
        Ok(book) => {
            let (contacts, room) = book.list();
            log(format!("SIM contacts: {} of {room}", contacts.len()));
            Ok(book)
        }
        Err(e) => {
            log(format!("SIM contacts: {e}"));
            Err(card_error(e))
        }
    }
}

async fn answer<C: Card>(card: &C, book: &mut Option<Book>, request: Request, changed: &impl Fn()) {
    if book.is_none() {
        match read(card).await {
            Ok(read) => *book = Some(read),
            Err(e) => return request.refuse(e),
        }
    }
    let Some(open) = book else {
        return;
    };
    let stale = match request {
        Request::List(reply) => {
            let _ = reply.try_send(Ok(open.list()));
            return;
        }
        Request::Save(id, name, number, reply) => {
            let done = open.save(card, id, &name, &number).await;
            settle(done, &reply)
        }
        Request::Delete(id, reply) => {
            let done = open.delete(card, id).await;
            settle(done, &reply)
        }
    };
    match stale {
        Outcome::Changed => changed(),
        // Read again on the next request.
        Outcome::Stale => {
            *book = None;
            changed();
        }
        Outcome::Refused => {}
    }
}

enum Outcome {
    Changed,
    Stale,
    Refused,
}

fn settle<T>(done: Result<T, Failure>, reply: &Sender<Result<T, Error>>) -> Outcome {
    let (answer, outcome) = match done {
        Ok(value) => (Ok(value), Outcome::Changed),
        Err(Failure::Refused(e)) => (Err(e), Outcome::Refused),
        Err(Failure::Stale) => (
            Err(Error::Failed("the SIM's phone book changed".into())),
            Outcome::Stale,
        ),
    };
    let _ = reply.try_send(answer);
    outcome
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use futures_lite::future::block_on;

    use super::*;

    const DF: &[u16] = PHONEBOOKS[0];
    const ADN: File = File {
        path: DF,
        id: 0x4f3a,
    };
    const IAP: File = File {
        path: DF,
        id: 0x4f25,
    };
    const ANR: File = File {
        path: DF,
        id: 0x4f11,
    };
    const EMAIL: File = File {
        path: DF,
        id: 0x4f50,
    };
    const EXT1: File = File {
        path: DF,
        id: 0x4f4a,
    };

    type Name = (&'static [u16], u16);

    /// A card in memory.
    #[derive(Default)]
    struct Fake(RefCell<HashMap<Name, Vec<Vec<u8>>>>);

    impl Fake {
        fn with(self, file: File, records: Vec<Vec<u8>>) -> Self {
            self.0.borrow_mut().insert((file.path, file.id), records);
            self
        }

        fn record(&self, file: File, record: u8) -> Vec<u8> {
            self.0.borrow()[&(file.path, file.id)][usize::from(record) - 1].clone()
        }
    }

    impl Card for Fake {
        async fn records(&self, file: File) -> Result<Option<Records>, String> {
            let files = self.0.borrow();
            Ok(files.get(&(file.path, file.id)).map(|records| Records {
                size: records[0].len() as u8,
                count: records.len() as u8,
            }))
        }

        async fn read(&self, file: File, record: u8, size: u8) -> Result<Vec<u8>, String> {
            let data = self.record(file, record);
            assert_eq!(data.len(), usize::from(size));
            Ok(data)
        }

        async fn write(&self, file: File, record: u8, data: &[u8]) -> Result<(), String> {
            let mut files = self.0.borrow_mut();
            let records = files.get_mut(&(file.path, file.id)).ok_or("no file")?;
            let old = &mut records[usize::from(record) - 1];
            assert_eq!(old.len(), data.len());
            old.copy_from_slice(data);
            Ok(())
        }
    }

    /// EF_PBR's record: EF_ADN, EF_IAP and EF_ANR side by side, EF_EMAIL
    /// through the index, EF_EXT1.
    fn pbr() -> Vec<u8> {
        let mut record = vec![0xa8, 13, 0xc0, 3, 0x4f, 0x3a, 1, 0xc1, 2, 0x4f, 0x25];
        record.extend([0xc4, 2, 0x4f, 0x11]);
        // The first TLV is 5 bytes, the other two 4 each.
        assert_eq!(record.len() - 2, 13);
        record.extend([0xa9, 4, 0xca, 2, 0x4f, 0x50]);
        record.extend([0xaa, 4, 0xc2, 2, 0x4f, 0x4a]);
        record.extend([NONE; 6]);
        record
    }

    fn card() -> Fake {
        let empty = vec![NONE; 28];
        let pbr_file = File {
            path: DF,
            id: EF_PBR,
        };
        Fake::default()
            .with(pbr_file, vec![pbr()])
            .with(
                ADN,
                vec![
                    encode(28, "Ada", "+44 7700 900123").unwrap(),
                    empty.clone(),
                    encode(28, "Voicemail", "121").unwrap(),
                ],
            )
            .with(IAP, vec![vec![2], vec![NONE], vec![NONE]])
            .with(ANR, vec![vec![7; 15], vec![NONE; 15], vec![8; 15]])
            .with(EMAIL, vec![vec![1; 20], vec![2; 20]])
            .with(EXT1, vec![vec![NONE; 13]])
    }

    #[test]
    fn records_are_laid_out_as_the_standard_says() {
        let record = encode(20, "Bob", "+39123").unwrap();
        assert_eq!(&record[..6], [b'B', b'o', b'b', NONE, NONE, NONE]);
        // Three digit bytes and the type; international; 93 21 3f; no
        // capability record, no extension.
        assert_eq!(&record[6..11], [4, 0x91, 0x93, 0x21, 0xf3]);
        assert_eq!(&record[11..], [NONE; 9]);
        let entry = Entry::decode(&record).unwrap();
        assert_eq!((&*entry.name, &*entry.number), ("Bob", "+39123"));
        assert_eq!(Entry::decode(&[NONE; 20]), None);
    }

    #[test]
    fn numbers_lose_their_marks_and_keep_their_codes() {
        let round = |number| {
            Entry::decode(&encode(24, "x", number).unwrap())
                .unwrap()
                .number
        };
        assert_eq!(round("(0)20 7946-0000"), "02079460000");
        assert_eq!(round("*#06#"), "*#06#");
        assert_eq!(round("121,1"), "121,1");
        assert_eq!(round("12345678901234567890"), "12345678901234567890");
        let refused = |number| encode(24, "x", number).unwrap_err();
        assert!(matches!(refused("ada"), Error::InvalidArgs(_)));
        assert!(matches!(refused("+"), Error::InvalidArgs(_)));
        assert!(matches!(
            refused("123456789012345678901"),
            Error::TooLong(_)
        ));
    }

    #[test]
    fn names_take_the_shortest_form() {
        let round = |name| decode_alpha(&encode_alpha(name));
        for name in ["Zoë", "José", "Иван", "Ελένη K.", "李小龙", "Ana 🎉"] {
            assert_eq!(round(name), name);
        }
        assert_eq!(
            encode_alpha("Иван"),
            [0x81, 4, 0x08, 0x98, 0xb2, 0xb0, 0xbd]
        );
        assert_eq!(encode_alpha("李")[0], 0x80);
        assert!(matches!(encode(20, "Seven b", "1"), Err(Error::TooLong(_))));
    }

    #[test]
    fn reads_every_form_of_name() {
        // TS 102 221 Annex A: a base pointer over a page, then a full one.
        assert_eq!(
            decode_alpha(&[0x81, 3, 0x08, b'A', 0x98, 0xb2, NONE]),
            "AИв"
        );
        assert_eq!(decode_alpha(&[0x82, 2, 0x05, 0x30, 0x82, 0xb3, NONE]), "Բգ");
        assert_eq!(decode_alpha(&[0x80, 0x67, 0x4e, 0xff, 0xff]), "李");
        // Cut short by the card.
        assert_eq!(decode_alpha(&[0x81, 9, 0x08, 0x98]), "И");
        assert_eq!(decode_alpha(&[0x81]), decode_alpha(&[0x81]));
    }

    #[test]
    fn reads_file_shapes() {
        let fcp = [
            0x62, 0x0d, 0x82, 5, 0x42, 0x21, 0, 28, 250, 0x83, 2, 0x4f, 0x3a, 0x8a, 1, 5,
        ];
        let shape = Records {
            size: 28,
            count: 250,
        };
        assert_eq!(parse_select(&fcp), Some(shape));
        let old = [
            0, 0, 0x1b, 0x58, 0x6f, 0x3a, 4, 0, 0x11, 0, 0x22, 1, 2, 1, 28,
        ];
        assert_eq!(parse_select(&old), Some(shape));
        assert_eq!(parse_select(&[]), None);
    }

    #[test]
    fn finds_the_phone_book_files() {
        let part = Part::parse(DF, &pbr()).unwrap();
        assert_eq!(part.adn, ADN);
        assert_eq!(part.ext1, Some(EXT1));
        assert_eq!(part.index, Some(IAP));
        assert_eq!((part.beside, part.indexed), (vec![ANR], vec![EMAIL]));
        assert_eq!(Part::parse(DF, &[NONE; 30]), None);
    }

    #[test]
    fn lists_adds_changes_and_deletes() {
        block_on(async {
            let card = card();
            let mut book = Book::read(&card).await.unwrap();
            let names = |book: &Book| {
                let (contacts, _) = book.list();
                contacts.into_iter().map(|c| c.1).collect::<Vec<_>>()
            };
            assert_eq!(names(&book), ["Ada", "Voicemail"]);
            assert_eq!(book.list().1, 3);

            let id = book.save(&card, None, "Bea", "555").await.ok().unwrap();
            assert_eq!(id, 2);
            assert!(matches!(
                book.save(&card, None, "Cy", "556").await,
                Err(Failure::Refused(Error::Full(_)))
            ));
            book.save(&card, Some(id), "Bea B", "557")
                .await
                .ok()
                .unwrap();
            assert_eq!(names(&book), ["Ada", "Bea B", "Voicemail"]);

            book.delete(&card, 1).await.ok().unwrap();
            assert_eq!(names(&book), ["Bea B", "Voicemail"]);
            // Ada's other number and email went too, no one else's did.
            assert_eq!(card.record(ADN, 1), [NONE; 28]);
            assert_eq!(card.record(ANR, 1), [NONE; 15]);
            assert_eq!(card.record(EMAIL, 2), [NONE; 20]);
            assert_eq!(card.record(IAP, 1), [NONE]);
            assert_eq!(card.record(EMAIL, 1), [1; 20]);
            assert_eq!(card.record(ANR, 3), [8; 15]);

            // And a fresh reading agrees.
            let again = Book::read(&card).await.unwrap();
            assert_eq!(again.list(), book.list());
        });
    }

    #[test]
    fn never_writes_over_what_it_has_not_read() {
        block_on(async {
            let card = card();
            let mut book = Book::read(&card).await.unwrap();
            let other = encode(28, "Someone else", "999").unwrap();
            card.write(ADN, 1, &other).await.unwrap();
            card.write(ADN, 2, &other).await.unwrap();
            assert!(matches!(
                book.save(&card, Some(1), "Ada L", "1").await,
                Err(Failure::Stale)
            ));
            assert!(matches!(book.delete(&card, 1).await, Err(Failure::Stale)));
            assert!(matches!(
                book.save(&card, None, "New", "2").await,
                Err(Failure::Stale)
            ));
            assert_eq!(card.record(ADN, 1), other);
            assert_eq!(card.record(ADN, 2), other);
        });
    }

    #[test]
    fn long_numbers_are_read_whole() {
        block_on(async {
            let mut record = encode(28, "Card", "12345678901234567890").unwrap();
            record[27] = 1;
            let mut more = vec![2, 2, 0x21, 0xf3];
            more.resize(13, NONE);
            let card = card().with(ADN, vec![record]).with(EXT1, vec![more]);
            let mut book = Book::read(&card).await.unwrap();
            assert_eq!(book.list().0[0].2, "12345678901234567890123");
            book.save(&card, Some(1), "Card", "5").await.ok().unwrap();
            assert_eq!(card.record(EXT1, 1), [NONE; 13]);
        });
    }

    #[test]
    fn a_card_without_a_file_list_uses_the_telecom_folder() {
        block_on(async {
            let adn = File {
                path: DF_TELECOM,
                id: EF_ADN,
            };
            let card = Fake::default().with(adn, vec![encode(24, "Old", "1").unwrap()]);
            let book = Book::read(&card).await.unwrap();
            assert_eq!(book.list(), (vec![(1, "Old".into(), "1".into())], 1));
        });
    }

    #[test]
    fn a_change_is_announced_and_a_refusal_is_not() {
        block_on(async {
            let (card, mut book) = (card(), None);
            let told = std::cell::Cell::new(0);
            let changed = || told.set(told.get() + 1);
            let (tx, rx) = async_channel::bounded(1);
            let save = |name: &str| Request::Save(None, name.into(), "1".into(), tx.clone());
            answer(&card, &mut book, save("Bea"), &changed).await;
            assert_eq!(rx.recv().await.unwrap().ok(), Some(2));
            answer(&card, &mut book, save("Cy"), &changed).await;
            assert!(rx.recv().await.unwrap().is_err());
            assert_eq!(told.get(), 1);
        });
    }
}
