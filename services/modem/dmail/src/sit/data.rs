//! Mobile data on a SIT modem: the internet data call on cid 2, carried by
//! the WWAN link `wwan0data2`, and the MMS call on cid 4 while a message is
//! fetched, on `wwan0data4` (IMS has cid 3). See DESIGN.md, SIT.
//!
//! The CP holds the call; dmail asks for it, makes the link for its cid, and
//! gives the link the addresses, routes and DNS servers the call came with.
//! A call already up (dmail restarted) is adopted as it is.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use super::msg::{self, DataCall, id};
use super::port::{Error as SitError, Port};
use crate::daemon::log;
use crate::netlink::{self, Netlink};
use crate::resolved;

/// The internet call's context id. Not 1: that is the attach APN's context,
/// and on Verizon the attach PDN is IMS's (asked for on cid 1, the CP hands
/// back that IMS call).
pub const CID: u8 = 2;
/// The kernel's WWAN device for the modem, and dmail's link on it.
const PARENT: &str = "wwan0";
pub const LINK: &str = "wwan0data2";
/// The MMS call: its cid, link, and the routing table only sockets bound to
/// the link use, so nothing else ever goes out on the carrier's MMS APN.
/// Not IMS's cid 3: the two calls are up at once.
pub const MMS_CID: u8 = 4;
pub const MMS_LINK: &str = "wwan0data4";
const _: () = assert!(MMS_CID != CID && MMS_CID != super::ims::CID);
const MMS_TABLE: u32 = 1003;
const MMS_RULE_PRIORITY: u32 = 1003;
/// Above Wi-Fi's: Wi-Fi's default route wins while it is up.
const ROUTE_METRIC: u32 = 10000;
/// The largest packet the kernel's uplink takes.
const MTU_MAX: u16 = 1972;
const MTU_DEFAULT: u16 = 1500;
/// The network may take a while to answer a call setup.
const SETUP_WAIT: Duration = Duration::from_secs(40);
const ASK: Duration = Duration::from_secs(10);
const DEACT_WAIT: Duration = Duration::from_secs(20);
pub const FIRST_RETRY: Duration = Duration::from_secs(2);
const LAST_RETRY: Duration = Duration::from_secs(60);

/// Why a call could not be brought up.
pub enum Failure {
    /// The port failed; `SitError::Gone` ends the life.
    Port(SitError),
    /// The CP answered, without a call: its cause.
    Refused(u16),
    /// The link could not be made or configured.
    Link(io::Error),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Port(e) => write!(f, "{e}"),
            Failure::Refused(cause) => write!(f, "refused, cause {cause:#x}"),
            Failure::Link(e) => write!(f, "link: {e}"),
        }
    }
}

impl From<SitError> for Failure {
    fn from(e: SitError) -> Self {
        Failure::Port(e)
    }
}

pub struct Data {
    netlink: Netlink,
    cid: u8,
    link: &'static str,
    /// The MMS call's table; None for the internet call's main-table routes.
    table: Option<u32>,
    /// The call up, with the link carrying it.
    pub call: Option<DataCall>,
    pub retry: Duration,
    pub retry_at: Option<Instant>,
    /// The call's DNS servers, and whether resolved sends every lookup to
    /// them (None until it was told).
    dns: Vec<IpAddr>,
    dns_default: Option<bool>,
    /// The addresses dmail put on a CPIF data netdev, to take off on drop.
    addr4: Option<Ipv4Addr>,
    addr6: Option<Ipv6Addr>,
}

impl Data {
    /// The internet call.
    pub fn new() -> io::Result<Self> {
        Self::on(CID, LINK, None)
    }

    /// The MMS call.
    pub fn mms() -> io::Result<Self> {
        Self::on(MMS_CID, MMS_LINK, Some(MMS_TABLE))
    }

    fn on(cid: u8, link: &'static str, table: Option<u32>) -> io::Result<Self> {
        Ok(Self {
            netlink: Netlink::new()?,
            cid,
            link,
            table,
            call: None,
            retry: FIRST_RETRY,
            retry_at: None,
            dns: Vec::new(),
            dns_default: None,
            addr4: None,
            addr6: None,
        })
    }

    /// The call on this cid as the CP lists it, if it lists one.
    pub async fn listed(&self, port: &Port) -> Result<Option<DataCall>, SitError> {
        let list = port.request(id::GET_DATA_CALL_LIST, &[], ASK).await?;
        Ok(msg::find_data_call(&list, self.cid))
    }

    /// Brings the call up on `apn`, or adopts the one the CP has, then the
    /// link. After the network dropped a call, the CP can refuse every new
    /// setup on that cid (cause 0xffff) until the cid is deactivated: so a
    /// refused setup deactivates it once and tries again.
    pub async fn start(&mut self, port: &Port, apn: &str) -> Result<DataCall, Failure> {
        let cid = self.cid;
        let call = match self.listed(port).await {
            Ok(Some(call)) if call.active => {
                log(format!("data: adopting the call on cid {cid}"));
                call
            }
            Err(SitError::Gone) => return Err(Failure::Port(SitError::Gone)),
            listed => {
                if let Err(e) = listed {
                    log(format!("data calls: {e}"));
                }
                log(format!("data: setting up a call on cid {cid}, APN {apn:?}"));
                match self.setup(port, apn).await? {
                    call if call.active => call,
                    refused => {
                        log(format!(
                            "data: setup refused (cause {:#x}); deactivating cid {cid} and trying again",
                            refused.fail_cause
                        ));
                        self.deactivate(port).await?;
                        match self.setup(port, apn).await? {
                            call if call.active => call,
                            call => return Err(Failure::Refused(call.fail_cause)),
                        }
                    }
                }
            }
        };
        // This S5300 firmware answers SET_PDN_IP_ADDRESS with SIT
        // UNDEFINED_CMD (error 0x16). The stock-tested path configures the
        // AP-side rmnet from the SETUP_DATA_CALL response without sending it.
        let mtu = self.link_up(&call).map_err(Failure::Link)?;
        self.call = Some(DataCall {
            mtu,
            ..call.clone()
        });
        self.dns = call
            .dns4
            .iter()
            .map(|&a| a.into())
            .chain(call.dns6.iter().map(|&a| a.into()))
            .collect();
        self.dns_default = None;
        Ok(DataCall { mtu, ..call })
    }

    async fn setup(&self, port: &Port, apn: &str) -> Result<DataCall, SitError> {
        let payload = msg::setup_data_call(self.cid, apn, msg::PDP_IPV4V6);
        match port
            .request(id::SETUP_DATA_CALL, &payload, SETUP_WAIT)
            .await
        {
            Ok(p) => msg::data_call(&p).ok_or(SitError::Malformed("data call")),
            // A SIT error is a refusal with no cause of the network's.
            Err(SitError::Sit(code)) => {
                log(format!("data: setup: SIT error {code:#x}"));
                Ok(DataCall::default())
            }
            Err(e) => Err(e),
        }
    }

    /// Deactivates the call on this cid. One already down fails with a SIT
    /// error, which is fine.
    async fn deactivate(&self, port: &Port) -> Result<(), SitError> {
        let cid = self.cid;
        match port
            .request(id::DEACT_DATA_CALL, &msg::deact_data_call(cid), DEACT_WAIT)
            .await
        {
            Ok(_) | Err(SitError::Sit(_)) => Ok(()),
            Err(SitError::Gone) => Err(SitError::Gone),
            Err(e) => {
                log(format!("data: deactivating cid {cid}: {e}"));
                Ok(())
            }
        }
    }

    /// Makes the link and configures it from the call: IPv4 as a /32, IPv6
    /// as a /64, a default route for each (in the MMS table, for the MMS
    /// call), no addresses of the kernel's own. Returns the MTU set.
    fn link_up(&mut self, call: &DataCall) -> io::Result<u16> {
        let mtu = match call.mtu {
            0 => MTU_DEFAULT,
            mtu => mtu.min(MTU_MAX),
        };
        if let Some(link) = self.cpif_link() {
            // CPIF made the data netdev of this call's mux; dmail only
            // configures it (and takes its own addresses off again on
            // drop).
            let nl = &self.netlink;
            nl.no_ipv6_addresses(&link)?;
            nl.set_up(&link, Some(mtu.into()))?;
            if let Some(a) = call.ipv4 {
                nl.add_address(&link, a, 32)?;
                self.addr4 = Some(a);
            }
            if let Some(a) = call.ipv6 {
                nl.add_address6(&link, a, 64)?;
                self.addr6 = Some(a);
            }
            match self.table {
                Some(table) => {
                    nl.add_table_routes(&link, table)?;
                    nl.oif_rule(true, &link, table, MMS_RULE_PRIORITY)?;
                }
                None => {
                    if call.ipv4.is_some() {
                        nl.add_default_route(&link, ROUTE_METRIC)?;
                    }
                    if call.ipv6.is_some() {
                        nl.add_default_route6(&link, ROUTE_METRIC)?;
                    }
                }
            }
            return Ok(mtu);
        }
        // The link is dmail's alone: whatever is left of it is stale.
        self.drop_link();
        let (nl, link) = (&self.netlink, self.link);
        nl.add_wwan(PARENT, link, self.cid.into())?;
        nl.no_ipv6_addresses(link)?;
        nl.set_up(link, Some(mtu.into()))?;
        if let Some(a) = call.ipv4 {
            nl.add_address(link, a, 32)?;
        }
        if let Some(a) = call.ipv6 {
            nl.add_address6(link, a, 64)?;
        }
        match self.table {
            Some(table) => {
                nl.add_table_routes(link, table)?;
                nl.oif_rule(true, link, table, MMS_RULE_PRIORITY)?;
            }
            None => {
                if call.ipv4.is_some() {
                    nl.add_default_route(link, ROUTE_METRIC)?;
                }
                if call.ipv6.is_some() {
                    nl.add_default_route6(link, ROUTE_METRIC)?;
                }
            }
        }
        Ok(mtu)
    }

    /// The netdev carrying this call: CPIF's `rmnet<cid-1>` when the modem
    /// driver made it, else dmail's own wwan link.
    pub fn link_name(&self) -> String {
        self.cpif_link().unwrap_or_else(|| self.link.to_string())
    }

    /// The netdev CPIF made for this call's mux, if this is a CPIF modem.
    /// Stock names CID 1 `rmnet0`, CID 2 `rmnet1`, etc.; the netdev is the
    /// driver's, not dmail's to make or delete.
    fn cpif_link(&self) -> Option<String> {
        if !std::path::Path::new("/sys/devices/platform/cpif").exists() {
            return None;
        }
        let name = cpif_link_name(self.cid)?;
        std::path::Path::new(&format!("/sys/class/net/{name}"))
            .exists()
            .then_some(name)
    }

    pub fn drop_link(&mut self) {
        if let Some(link) = self.cpif_link() {
            if let Some(a) = self.addr4.take()
                && let Err(e) = self.netlink.del_address(&link, a, 32)
                && e.raw_os_error() != Some(libc::ENOENT)
            {
                log(format!("removing {a} from {link}: {e}"));
            }
            if let Some(a) = self.addr6.take()
                && let Err(e) = self.netlink.del_address6(&link, a, 64)
                && e.raw_os_error() != Some(libc::ENOENT)
            {
                log(format!("removing {a} from {link}: {e}"));
            }
            match self.table {
                Some(table) => {
                    if let Err(e) = self.netlink.del_table_routes(&link, table) {
                        log(format!("removing {link}'s routes: {e}"));
                    }
                    if let Err(e) = self
                        .netlink
                        .oif_rule(false, &link, table, MMS_RULE_PRIORITY)
                    {
                        log(format!("removing {link}'s rules: {e}"));
                    }
                }
                None => {
                    if let Err(e) = self.netlink.del_default_route(&link, ROUTE_METRIC) {
                        log(format!("removing {link}'s IPv4 route: {e}"));
                    }
                    if let Err(e) = self.netlink.del_default_route6(&link, ROUTE_METRIC) {
                        log(format!("removing {link}'s IPv6 route: {e}"));
                    }
                }
            }
            if let Err(e) = self.netlink.set_down(&link) {
                log(format!("bringing {link} down: {e}"));
            }
            return;
        }
        let link = self.link;
        if let Some(table) = self.table
            && let Err(e) = self.netlink.oif_rule(false, link, table, MMS_RULE_PRIORITY)
        {
            log(format!("removing {link}'s rules: {e}"));
        }
        if netlink::index(link).is_ok()
            && let Err(e) = self.netlink.delete_link(link)
        {
            log(format!("removing {link}: {e}"));
        }
    }

    /// The call's DNS servers.
    pub fn dns(&self) -> &[IpAddr] {
        &self.dns
    }

    /// The call went down by itself: the link goes too.
    pub fn lost(&mut self) {
        self.call = None;
        self.dns.clear();
        self.dns_default = None;
        self.drop_link();
    }

    /// Ends the call, if there is one, and removes the link.
    pub async fn stop(&mut self, port: &Port) -> Result<(), SitError> {
        self.retry_at = None;
        let had = self.call.is_some();
        self.lost();
        if had {
            self.deactivate(port).await?;
        }
        Ok(())
    }

    /// When to try again after a failure: twice as long each time, up to a
    /// minute. Returns the delay.
    pub fn schedule_retry(&mut self) -> Duration {
        let wait = self.retry;
        self.retry_at = Some(Instant::now() + wait);
        self.retry = (self.retry * 2).min(LAST_RETRY);
        wait
    }

    /// The call's servers to resolved, for the link.
    pub async fn set_dns(&self, bus: &zbus::Connection) {
        if let Ok(index) = netlink::index(self.link)
            && let Err(e) = resolved::set_link(bus, index, &self.dns).await
        {
            log(format!("cellular DNS: {e}"));
        }
    }

    /// Tells resolved whether every lookup goes to the carrier's DNS: only
    /// while the link's default route is the best one, so lookups on Wi-Fi
    /// never wake the modem.
    pub async fn follow_routes(&mut self, bus: &zbus::Connection) {
        if self.call.is_none() || self.dns.is_empty() {
            return;
        }
        let Ok(index) = netlink::index(self.link) else {
            return;
        };
        let routes = match self.netlink.default_routes() {
            Ok(routes) => routes,
            Err(e) => return log(format!("reading routes: {e}")),
        };
        let ours = routes.iter().find(|&&(oif, _)| oif == index);
        // Without IPv4 there is no IPv4 route of ours: then no other may win.
        let best = match ours {
            Some(&(_, metric)) => routes
                .iter()
                .all(|&(oif, other)| oif == index || other > metric),
            None => routes.is_empty(),
        };
        if self.dns_default == Some(best) {
            return;
        }
        match resolved::set_default_route(bus, index, best).await {
            Ok(()) => {
                let lookups = if best { "every lookup" } else { "no lookups" };
                log(format!("cellular DNS: {lookups}"));
                self.dns_default = Some(best);
            }
            Err(e) => log(format!("cellular DNS: {e}")),
        }
    }
}

fn cpif_link_name(cid: u8) -> Option<String> {
    cid.checked_sub(1).map(|index| format!("rmnet{index}"))
}

impl Drop for Data {
    /// The modem gone or dmail stopping: the link goes, the call stays with
    /// the CP (adopted on the next start, if the CP is still up).
    fn drop(&mut self) {
        self.drop_link();
    }
}

/// The address to show for the call: IPv4, else IPv6.
pub fn shown_address(call: &DataCall) -> String {
    match (call.ipv4, call.ipv6) {
        (Some(a), _) => format!("{a}/32"),
        (None, Some(a)) => format!("{a}/64"),
        (None, None) => String::new(),
    }
}

/// The internet APN for a registered PLMN such as `311480` or `31026`, from
/// the provider database, passing over the carrier's IMS APN.
pub fn apn_for_plmn(plmn: &str, ims_apn: Option<&str>) -> Option<String> {
    let digits: String = plmn.chars().take_while(char::is_ascii_digit).collect();
    if digits.len() < 5 {
        return None;
    }
    let mcc = digits[..3].parse().ok()?;
    let mnc = digits[3..].parse().ok()?;
    crate::apn::lookup_except(mcc, mnc, ims_apn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn shows_one_address() {
        let mut c = DataCall {
            ipv6: Some(Ipv6Addr::LOCALHOST),
            ..Default::default()
        };
        assert_eq!(shown_address(&c), "::1/64");
        c.ipv4 = Some(Ipv4Addr::new(100, 64, 0, 9));
        assert_eq!(shown_address(&c), "100.64.0.9/32");
        assert_eq!(shown_address(&DataCall::default()), "");
    }

    #[test]
    fn maps_sit_cid_to_cpif_rmnet_index() {
        assert_eq!(cpif_link_name(1).as_deref(), Some("rmnet0"));
        assert_eq!(cpif_link_name(2).as_deref(), Some("rmnet1"));
        assert_eq!(cpif_link_name(30).as_deref(), Some("rmnet29"));
        assert_eq!(cpif_link_name(0), None);
    }
}
