//! dmail: modem service for Qualcomm phones, which it talks QMI to over
//! QRTR, and Samsung Shannon modems, which it talks SIT to. See DESIGN.md.

pub mod apn;
pub mod at_daemon;
pub mod bcm;
pub mod bus;
pub mod clock;
pub mod config;
pub mod daemon;
pub mod data;
pub mod geoclue;
pub mod ims;
pub mod location;
pub mod locked;
pub mod mms;
pub mod modem;
pub mod netlink;
pub mod network;
pub mod nmea;
pub mod phonebook;
pub mod place;
pub mod qmi;
pub mod qrtr;
pub mod resolved;
pub mod sim;
pub mod sit;
pub mod sms;
pub mod subscription;
pub mod voice;
pub mod xtra;
