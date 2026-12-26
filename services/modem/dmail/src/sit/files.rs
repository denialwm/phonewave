//! The SIM's record files, over a logical channel opened on the USIM, as
//! `life` reads its transparent ones: the CP's own selection on the basic
//! channel is left alone.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use super::msg::{self, id};
use super::port::Port;
use crate::daemon::log;
use crate::phonebook::{Card, File, Records, parse_select};

const ASK: Duration = Duration::from_secs(10);
const SELECT: u8 = 0xa4;
const GET_RESPONSE: u8 = 0xc0;
const READ_RECORD: u8 = 0xb2;
const UPDATE_RECORD: u8 = 0xdc;
/// READ and UPDATE RECORD's P2: the record P1 names.
const ABSOLUTE: u8 = 0x04;

pub struct SimFiles {
    port: Rc<Port>,
    channel: Cell<Option<u32>>,
    selected: Cell<Option<File>>,
}

impl SimFiles {
    pub fn new(port: Rc<Port>) -> Self {
        Self {
            port,
            channel: Cell::new(None),
            selected: Cell::new(None),
        }
    }

    async fn open(&self) -> Result<u32, String> {
        if let Some(channel) = self.channel.get() {
            return Ok(channel);
        }
        let open = self
            .port
            .request(id::OPEN_SIM_CHANNEL_WITH_P2, &msg::open_usim_channel(), ASK)
            .await
            .map_err(|e| format!("SIM channel: {e}"))?;
        let channel = msg::channel(&open).ok_or("malformed SIM channel")?;
        self.channel.set(Some(channel));
        Ok(channel)
    }

    async fn apdu(
        &self,
        ins: u8,
        p1: u8,
        p2: u8,
        p3: u8,
        data: &[u8],
    ) -> Result<(u16, Vec<u8>), String> {
        let apdu = msg::apdu(self.open().await?, ins, p1, p2, p3, data);
        let answer = self
            .port
            .request(id::TRANSMIT_SIM_APDU_CHANNEL, &apdu, ASK)
            .await
            .map_err(|e| e.to_string())?;
        let (status, data) = msg::apdu_answer(&answer).ok_or("malformed APDU answer")?;
        Ok((status, data.to_vec()))
    }

    /// Selects `file`; its FCP, or None when the card has no such file.
    async fn select(&self, file: File) -> Result<Option<Vec<u8>>, String> {
        self.selected.set(None);
        let path: Vec<u8> = file
            .path
            .iter()
            .chain([&file.id])
            .flat_map(|dir| dir.to_be_bytes())
            .collect();
        // By path from the MF, returning the FCP.
        let (status, data) = self
            .apdu(SELECT, 0x08, 0x04, path.len() as u8, &path)
            .await?;
        let fcp = match status {
            0x6a82 => return Ok(None),
            0x9000 => data,
            // The FCP waits, this many bytes of it.
            _ if status >> 8 == 0x61 && data.is_empty() => {
                match self.apdu(GET_RESPONSE, 0, 0, status as u8, &[]).await? {
                    (0x9000, data) => data,
                    (status, _) => return Err(format!("card status {status:04X}")),
                }
            }
            _ if status >> 8 == 0x61 => data,
            _ => return Err(format!("card status {status:04X}")),
        };
        self.selected.set(Some(file));
        Ok(Some(fcp))
    }

    async fn on(&self, file: File) -> Result<(), String> {
        if self.selected.get() == Some(file) {
            return Ok(());
        }
        match self.select(file).await? {
            Some(_) => Ok(()),
            None => Err("no such file".into()),
        }
    }
}

impl Card for SimFiles {
    async fn records(&self, file: File) -> Result<Option<Records>, String> {
        let fcp = self
            .select(file)
            .await
            .map_err(|e| format!("{file}: {e}"))?;
        Ok(fcp.as_deref().and_then(parse_select))
    }

    async fn read(&self, file: File, record: u8, size: u8) -> Result<Vec<u8>, String> {
        let read = async {
            self.on(file).await?;
            match self.apdu(READ_RECORD, record, ABSOLUTE, size, &[]).await? {
                (0x9000, data) if data.len() == usize::from(size) => Ok(data),
                (status, _) => Err(format!("card status {status:04X}")),
            }
        };
        read.await
            .map_err(|e: String| format!("reading {file} record {record}: {e}"))
    }

    async fn write(&self, file: File, record: u8, data: &[u8]) -> Result<(), String> {
        let write = async {
            self.on(file).await?;
            let size = data.len() as u8;
            match self
                .apdu(UPDATE_RECORD, record, ABSOLUTE, size, data)
                .await?
            {
                (0x9000, _) => Ok(()),
                // Done, and the card has something else to say.
                (status, _) if status >> 8 == 0x91 => Ok(()),
                (status, _) => Err(format!("card status {status:04X}")),
            }
        };
        write
            .await
            .map_err(|e: String| format!("writing {file} record {record}: {e}"))
    }

    /// Closes the channel: a card has few.
    async fn rest(&self) {
        self.selected.set(None);
        if let Some(channel) = self.channel.take()
            && let Err(e) = self
                .port
                .request(id::CLOSE_SIM_CHANNEL, &channel.to_le_bytes(), ASK)
                .await
        {
            log(format!("closing SIM channel {channel}: {e}"));
        }
    }
}
