//! Which APN the internet session uses: the device's override, else
//! mobile-broadband-provider-info for the SIM's home network, else the modem's
//! default profile (an empty APN). Brands that share a network code, such as
//! Public Mobile on Telus's 302 220, are told apart by the provider name the
//! SIM holds.

use std::fs;

pub const PROVIDERS: &str = "/usr/share/mobile-broadband-provider-info/serviceproviders.xml";

/// The internet APN for a home network in the provider database: the
/// provider named `spn` among those on the network, else the first.
pub fn from_providers(xml: &str, mcc: u16, mnc: u16, spn: Option<&str>) -> Option<String> {
    from_providers_except(xml, mcc, mnc, spn, None)
}

/// The same, passing over `except` (any case): the database marks some
/// carriers' IMS APN as internet too, such as Verizon's `vzwims`.
pub fn from_providers_except(
    xml: &str,
    mcc: u16,
    mnc: u16,
    spn: Option<&str>,
    except: Option<&str>,
) -> Option<String> {
    // The real file names its DTD, which roxmltree refuses by default.
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(xml, options).ok()?;
    let number = |n: roxmltree::Node, attr| n.attribute(attr).and_then(|v| v.parse::<u16>().ok());
    let on_network = |gsm: &roxmltree::Node| {
        gsm.children()
            .filter(|n| n.has_tag_name("network-id"))
            .any(|id| number(id, "mcc") == Some(mcc) && number(id, "mnc") == Some(mnc))
    };
    let internet = |apn: &roxmltree::Node| {
        if except.is_some_and(|x| {
            apn.attribute("value")
                .is_some_and(|v| v.eq_ignore_ascii_case(x))
        }) {
            return false;
        }
        let mut usages = apn.children().filter(|n| n.has_tag_name("usage"));
        usages.clone().next().is_none() || usages.any(|u| u.attribute("type") == Some("internet"))
    };
    let candidates: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("gsm"))
        .filter(on_network)
        .filter_map(|gsm| {
            let apn = gsm
                .children()
                .filter(|n| n.has_tag_name("apn"))
                .find(internet)?
                .attribute("value")?;
            Some((gsm.parent()?, apn))
        })
        .collect();
    let spn = spn.map(key);
    let named = |provider: &roxmltree::Node| {
        spn.as_deref().is_some_and(|spn| {
            provider
                .children()
                .filter(|n| n.has_tag_name("name"))
                .filter_map(|n| n.text())
                .any(|name| same_brand(&key(name), spn))
        })
    };
    candidates
        .iter()
        .find(|(provider, _)| named(provider))
        .or(candidates.first())
        .map(|(_, apn)| (*apn).to_owned())
}

/// Resolves an IMSI to the longest matching MCC/MNC in the provider database,
/// then selects that network's Internet APN. The MNC width cannot safely be
/// guessed from the IMSI itself because it is followed by the subscriber ID.
pub fn from_imsi_except(
    xml: &str,
    imsi: &str,
    spn: Option<&str>,
    except: Option<&str>,
) -> Option<String> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(xml, options).ok()?;
    let mut matched: Option<(usize, u16, u16)> = None;
    for id in doc
        .descendants()
        .filter(|n| n.has_tag_name("network-id"))
    {
        let mcc_s = id.attribute("mcc")?;
        let mnc_s = id.attribute("mnc")?;
        if mcc_s.len() != 3
            || !(mnc_s.len() == 2 || mnc_s.len() == 3)
            || !mcc_s.bytes().all(|b| b.is_ascii_digit())
            || !mnc_s.bytes().all(|b| b.is_ascii_digit())
            || !imsi.starts_with(&format!("{mcc_s}{mnc_s}"))
        {
            continue;
        }
        let mcc = mcc_s.parse::<u16>().ok()?;
        let mnc = mnc_s.parse::<u16>().ok()?;
        if matched.is_none_or(|(width, _, _)| mnc_s.len() > width) {
            matched = Some((mnc_s.len(), mcc, mnc));
        }
    }
    let (_, mcc, mnc) = matched?;
    from_providers_except(xml, mcc, mnc, spn, except)
}

/// A name's letters and digits, lower case: a SIM may write "PUBLIC" where
/// the database says "Public Mobile".
fn key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// One name starts with the other: "telus" and "telusmobility".
fn same_brand(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

pub fn lookup(mcc: u16, mnc: u16, spn: Option<&str>) -> Option<String> {
    from_providers(&fs::read_to_string(PROVIDERS).ok()?, mcc, mnc, spn)
}

pub fn lookup_except(mcc: u16, mnc: u16, except: Option<&str>) -> Option<String> {
    from_providers_except(&fs::read_to_string(PROVIDERS).ok()?, mcc, mnc, None, except)
}

pub fn lookup_imsi_except(imsi: &str, except: Option<&str>) -> Option<String> {
    from_imsi_except(
        &fs::read_to_string(PROVIDERS).ok()?,
        imsi,
        None,
        except,
    )
}

/// A carrier's MMS settings in the provider database: the APN, its MMSC
/// and proxy (host:port), from the first APN on the network that names an
/// MMSC.
pub fn mms_from_providers(
    xml: &str,
    mcc: u16,
    mnc: u16,
) -> Option<(String, String, Option<String>)> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(xml, options).ok()?;
    let number = |n: roxmltree::Node, attr| n.attribute(attr).and_then(|v| v.parse::<u16>().ok());
    let child_text = |n: roxmltree::Node, tag| {
        n.children()
            .find(|c| c.has_tag_name(tag))
            .and_then(|c| c.text())
            .map(|t| t.trim().to_owned())
    };
    doc.descendants()
        .filter(|n| n.has_tag_name("gsm"))
        .filter(|gsm| {
            gsm.children()
                .filter(|n| n.has_tag_name("network-id"))
                .any(|id| number(id, "mcc") == Some(mcc) && number(id, "mnc") == Some(mnc))
        })
        .flat_map(|gsm| gsm.children().filter(|n| n.has_tag_name("apn")))
        .find_map(|apn| {
            let mmsc = child_text(apn, "mmsc")?;
            let proxy = child_text(apn, "mmsproxy").map(|host| match child_text(apn, "mmsport") {
                Some(port) => format!("{host}:{port}"),
                None if host.contains(':') => host,
                None => format!("{host}:80"),
            });
            Some((apn.attribute("value")?.to_owned(), mmsc, proxy))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding='utf-8'?>
<!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd">
<serviceproviders format="2.0">
  <country code="it">
    <provider>
      <name>Iliad</name>
      <gsm>
        <network-id mcc="222" mnc="50"/>
        <apn value="mms.iliad.it"><usage type="mms"/><mmsc>http://mms.iliad.it</mmsc><mmsproxy>192.0.2.5</mmsproxy><mmsport>8080</mmsport></apn>
        <apn value="iliad"><usage type="internet"/></apn>
      </gsm>
    </provider>
    <provider>
      <name>Other</name>
      <gsm>
        <network-id mcc="222" mnc="01"/>
        <apn value="plain"/>
      </gsm>
    </provider>
  </country>
  <country code="ca">
    <provider>
      <name>Telus Mobility</name>
      <gsm>
        <network-id mcc="302" mnc="220"/>
        <apn value="isp.telus.com"><usage type="internet"/></apn>
      </gsm>
    </provider>
    <provider>
      <name>Public Mobile</name>
      <gsm>
        <network-id mcc="302" mnc="220"/>
        <apn value="sp.mb.com"><usage type="internet"/></apn>
      </gsm>
    </provider>
  </country>
</serviceproviders>"#;

    #[test]
    fn picks_the_internet_apn() {
        assert_eq!(from_providers(XML, 222, 50, None).as_deref(), Some("iliad"));
        assert_eq!(from_providers(XML, 222, 1, None).as_deref(), Some("plain"));
        assert_eq!(from_providers(XML, 222, 99, None), None);
    }

    #[test]
    fn tells_brands_on_one_network_apart() {
        let apn = |spn| from_providers(XML, 302, 220, spn);
        assert_eq!(apn(Some("Public Mobile")).as_deref(), Some("sp.mb.com"));
        assert_eq!(apn(Some("PUBLIC")).as_deref(), Some("sp.mb.com"));
        assert_eq!(apn(Some("TELUS")).as_deref(), Some("isp.telus.com"));
        assert_eq!(apn(Some("Koodo")).as_deref(), Some("isp.telus.com"));
        assert_eq!(apn(None).as_deref(), Some("isp.telus.com"));
    }

    #[test]
    fn passes_over_the_ims_apn() {
        let xml = r#"<serviceproviders><country code="us"><provider><name>Verizon</name><gsm>
            <network-id mcc="311" mnc="480"/>
            <apn value="vzwims"><usage type="internet"/></apn>
            <apn value="vzwinternet"><usage type="internet"/></apn>
            </gsm></provider></country></serviceproviders>"#;
        assert_eq!(
            from_providers(xml, 311, 480, None).as_deref(),
            Some("vzwims")
        );
        assert_eq!(
            from_providers_except(xml, 311, 480, None, Some("VZWIMS")).as_deref(),
            Some("vzwinternet")
        );
    }

    #[test]
    fn resolves_mnc_width_from_imsi() {
        let xml = r#"<serviceproviders><country code="us">
          <provider><name>Two digit</name><gsm>
            <network-id mcc="310" mnc="26"/>
            <apn value="two-digit-apn"/>
          </gsm></provider>
          <provider><name>Three digit</name><gsm>
            <network-id mcc="310" mnc="260"/>
            <apn value="fast.t-mobile.com"/>
          </gsm></provider>
        </country></serviceproviders>"#;
        assert_eq!(
            from_imsi_except(xml, "310260000000000", None, None).as_deref(),
            Some("fast.t-mobile.com")
        );
    }

    #[test]
    fn finds_mms_settings() {
        assert_eq!(
            mms_from_providers(XML, 222, 50),
            Some((
                "mms.iliad.it".into(),
                "http://mms.iliad.it".into(),
                Some("192.0.2.5:8080".into())
            ))
        );
        assert_eq!(mms_from_providers(XML, 222, 1), None);
    }
}
