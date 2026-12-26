//! The modem's two subscriptions. A modem with two SIM slots can keep two
//! SIMs on the network at once (dual standby): each runs as a subscription,
//! on a provisioning session of its own, and a client speaks for one of them
//! once it is bound to it. An unbound client speaks for the first. See
//! DESIGN.md, Dual SIM.

use std::time::Duration;

use crate::qmi::{Client, Error, Message, service};
use crate::{modem, sim};

const NAS_BIND: u16 = 0x45;
const WMS_BIND: u16 = 0x4c;
const VOICE_BIND: u16 = 0x44;
const SET_DUAL_STANDBY: u16 = 0x4b;
const GET_DUAL_STANDBY: u16 = 0x5c;
const TIMEOUT: Duration = Duration::from_secs(10);
/// Set on the bus ids of the second subscription's calls and contacts: the
/// modem numbers each subscription's by itself.
const SECOND_CALL: u8 = 1 << 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subscription {
    /// The main SIM's: mobile data, and VoLTE where the phone has it.
    First,
    /// The other SIM's: calls and SMS.
    Second,
}

impl Subscription {
    /// The GSM/UMTS provisioning session its SIM is opened on.
    pub fn session(self) -> u8 {
        match self {
            Subscription::First => sim::SESSION_PRIMARY_GW,
            Subscription::Second => sim::SESSION_SECONDARY_GW,
        }
    }

    /// Makes `client`, of the QMI service `id`, speak for this subscription
    /// until its socket closes. NAS, WMS and Voice count from 0, DMS from 1.
    pub async fn bind(self, client: &Client, id: u32) -> Result<(), Error> {
        let index = match self {
            Subscription::First => 0,
            Subscription::Second => 1,
        };
        let request = match id {
            service::NAS => NAS_BIND,
            service::WMS => WMS_BIND,
            service::VOICE => VOICE_BIND,
            service::DMS => return modem::bind_subscription(client, index + 1).await,
            _ => return Err(Error::Malformed("a service dmail binds no client of")),
        };
        let msg = Message::request(request).with(0x01, [index as u8]);
        client.call(msg, TIMEOUT).await.map(drop)
    }

    /// The bus id of the call the modem numbers `id`.
    pub fn call_id(self, id: u8) -> u8 {
        match self {
            Subscription::First => id,
            Subscription::Second => id | SECOND_CALL,
        }
    }

    /// Whose call a bus id names, and the modem's number for it.
    pub fn of_call(id: u8) -> (Self, u8) {
        if id & SECOND_CALL == 0 {
            (Subscription::First, id)
        } else {
            (Subscription::Second, id & !SECOND_CALL)
        }
    }
}

/// Whether the modem keeps both subscriptions on the network. An error from
/// a modem that runs only one.
pub async fn dual_standby(nas: &Client) -> Result<bool, Error> {
    let reply = nas
        .call(Message::request(GET_DUAL_STANDBY), TIMEOUT)
        .await?;
    parse_dual_standby(&reply)
}

/// The active subscriptions, a bit each.
fn parse_dual_standby(msg: &Message) -> Result<bool, Error> {
    match msg.tlv(0x15).map(<[u8; 8]>::try_from) {
        Some(Ok(mask)) => Ok(u64::from_le_bytes(mask) & 0b11 == 0b11),
        _ => Err(Error::Malformed("no active subscriptions")),
    }
}

/// Keeps both subscriptions on the network, or the first alone.
pub async fn set_dual_standby(nas: &Client, on: bool) -> Result<(), Error> {
    let mask: u64 = if on { 0b11 } else { 0b01 };
    let msg = Message::request(SET_DUAL_STANDBY).with(0x14, mask.to_le_bytes());
    nas.call(msg, TIMEOUT).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_ids_name_their_subscription() {
        for (sub, id, bus) in [(Subscription::First, 1, 1), (Subscription::Second, 1, 129)] {
            assert_eq!(sub.call_id(id), bus);
            assert_eq!(Subscription::of_call(bus), (sub, id));
        }
    }

    #[test]
    fn reads_the_active_subscriptions() {
        // As roadstr's modem answered on 2026-12-27, before and after both
        // were made active.
        let reply = |mask: u64| Message::request(GET_DUAL_STANDBY).with(0x15, mask.to_le_bytes());
        assert!(!parse_dual_standby(&reply(1)).unwrap());
        assert!(parse_dual_standby(&reply(3)).unwrap());
        assert!(parse_dual_standby(&Message::request(GET_DUAL_STANDBY)).is_err());
    }
}
