//! MMS: the WAP push that announces a message, the message's encoding, and
//! fetching it from the carrier's MMSC. See the MMS section of DESIGN.md.

pub mod fetch;
pub mod http;
pub mod pdu;
pub mod wsp;

/// The WDP port of WAP push (WAP-259).
pub const WAP_PUSH_PORT: u16 = 2948;
