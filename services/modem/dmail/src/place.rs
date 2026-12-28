//! Roughly where the phone is, for a GNSS engine that starts without knowing.
//! Predicted orbits and the time only help an engine that has an idea of its
//! place: the Xiaomi 17 (SM8850) by a window made no fix in 137 s without one,
//! and its first in 12 s with one said to be good to 50 km (2026-12-28, all
//! other assistance data wiped). Said to be good to 300 km, the same place gave
//! none in 60 s; 555 km off but said to be good to 50 km, a fix in 14 s. So a
//! place is always given as good to `RADIUS`, and has to be on the right part
//! of the continent: with one on another continent the engine looks for the
//! satellites up there only, and made no fix in 4.5 minutes. Hence two places,
//! in turns: where the phone last was, and a city of the country it is in.
//!
//! dmail keeps the area of the last fix only, rounded to a tenth of a degree,
//! with the person's messages: closed until the PIN where the phone encrypts
//! its data.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::{apn, config};

/// How far the phone is taken to be from the kept place, metres.
pub const RADIUS: f32 = 50_000.0;
/// An engine that says it knows its place better than this, metres, had a fix
/// of its own; one that was told a place says 47 km or more.
pub const OWN: f32 = 40_000.0;
/// A fix no better than this is not worth keeping, metres.
const WORST_FIX: f64 = 5_000.0;
const FILE: &str = "place";
/// tzdata's list of time zones: countries, a city's coordinates, zone.
const ZONES: &str = "/usr/share/zoneinfo/zone1970.tab";
const LOCALTIME: &str = "/etc/localtime";

/// A place in tenths of a degree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    latitude: i16,
    longitude: i16,
}

impl Place {
    /// The area of a fix, if the fix is good enough to name one.
    pub fn of(latitude: f64, longitude: f64, accuracy: f64) -> Option<Self> {
        (accuracy <= WORST_FIX).then_some(())?;
        Self::new((latitude * 10.0).round(), (longitude * 10.0).round())
    }

    fn new(latitude: f64, longitude: f64) -> Option<Self> {
        // In range, so exact in i16.
        ((-900.0..=900.0).contains(&latitude) && (-1800.0..=1800.0).contains(&longitude)).then_some(
            Self {
                latitude: latitude as i16,
                longitude: longitude as i16,
            },
        )
    }

    pub fn latitude(self) -> f64 {
        f64::from(self.latitude) / 10.0
    }

    pub fn longitude(self) -> f64 {
        f64::from(self.longitude) / 10.0
    }
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(config::STORE).join(FILE)
}

/// The kept place, None before the first fix and while the phone waits for
/// its PIN.
pub fn load(state_dir: &Path) -> Option<Place> {
    let text = fs::read_to_string(path(state_dir)).ok()?;
    let (latitude, longitude) = text.trim().split_once(' ')?;
    Place::new(
        latitude.parse::<i16>().ok()?.into(),
        longitude.parse::<i16>().ok()?.into(),
    )
}

/// Keeps a place in the last one's stead.
pub fn save(state_dir: &Path, place: Place) -> io::Result<()> {
    let path = path(state_dir);
    let new = path.with_extension("new");
    fs::write(&new, format!("{} {}\n", place.latitude, place.longitude))?;
    fs::rename(new, path)
}

/// A city of the country whose network (`mcc`) the phone is on, in the phone's
/// time zone if that is one of the country's; without a network, the time
/// zone's city.
pub fn of_country(mcc: Option<u16>) -> Option<Place> {
    let zones = fs::read_to_string(ZONES).ok()?;
    let local = fs::read_link(LOCALTIME).unwrap_or_default();
    let local = local.to_string_lossy();
    let local = local.split_once("zoneinfo/").map_or("", |(_, zone)| zone);
    let country = mcc.and_then(|mcc| country(&fs::read_to_string(apn::PROVIDERS).ok()?, mcc));
    city(&zones, country.as_deref(), local)
}

/// The country most of an MCC's networks are listed under, as in tzdata
/// ("IT").
fn country(providers: &str, mcc: u16) -> Option<String> {
    // The real file names its DTD, which roxmltree refuses by default.
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(providers, options).ok()?;
    let mut networks: HashMap<&str, usize> = HashMap::new();
    for id in doc.descendants().filter(|n| n.has_tag_name("network-id")) {
        if id.attribute("mcc").and_then(|v| v.parse().ok()) != Some(mcc) {
            continue;
        }
        let code = id
            .ancestors()
            .find(|n| n.has_tag_name("country"))
            .and_then(|n| n.attribute("code"));
        if let Some(code) = code {
            *networks.entry(code).or_default() += 1;
        }
    }
    let (code, _) = networks
        .into_iter()
        .max_by(|(a, m), (b, n)| m.cmp(n).then_with(|| b.cmp(a)))?;
    Some(code.to_ascii_uppercase())
}

/// The city of zone `local`, if it is in `country` or no country is known;
/// else the first the list has for the country.
fn city(zones: &str, country: Option<&str>, local: &str) -> Option<Place> {
    let rows = || {
        zones
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| {
                let mut columns = line.split('\t');
                Some((columns.next()?, columns.next()?, columns.next()?))
            })
    };
    let within = |codes: &str| country.is_none_or(|c| codes.split(',').any(|code| code == c));
    let (_, place, _) = rows()
        .find(|(codes, _, zone)| *zone == local && within(codes))
        .or_else(|| rows().find(|(codes, ..)| country.is_some_and(|c| codes.starts_with(c))))
        .or_else(|| rows().find(|(codes, ..)| country.is_some() && within(codes)))?;
    // ISO 6709: ±DDMM±DDDMM or ±DDMMSS±DDDMMSS.
    let split = place.rfind(['+', '-']).filter(|at| *at > 0)?;
    let (latitude, longitude) = place.split_at(split);
    Place::new(tenths(latitude, 2)?, tenths(longitude, 3)?)
}

/// Tenths of a degree, from a sign, `digits` of degrees and two of minutes.
fn tenths(angle: &str, digits: usize) -> Option<f64> {
    let degrees: f64 = angle.get(1..=digits)?.parse().ok()?;
    let minutes: f64 = angle.get(digits + 1..digits + 3)?.parse().ok()?;
    let tenths = ((degrees + minutes / 60.0) * 10.0).round();
    Some(if angle.starts_with('-') {
        -tenths
    } else {
        tenths
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "# comment\n\
        IT,SM,VA\t+4154+01229\tEurope/Rome\n\
        FI,AX\t+6010+02458\tEurope/Helsinki\n\
        US\t+404251-0740023\tAmerica/New_York\tEastern (most areas)\n\
        US\t+340308-1181434\tAmerica/Los_Angeles\tPacific\n\
        ZA,LS,SZ\t-2615+02800\tAfrica/Johannesburg\n";

    fn at(country: Option<&str>, local: &str) -> Option<(f64, f64)> {
        city(LIST, country, local).map(|p| (p.latitude(), p.longitude()))
    }

    #[test]
    fn a_city_of_the_country_the_network_is_in() {
        // At home, and with no network.
        assert_eq!(at(Some("IT"), "Europe/Rome"), Some((41.9, 12.5)));
        assert_eq!(at(None, "Europe/Rome"), Some((41.9, 12.5)));
        // The clock still at home after a flight: the network knows better.
        assert_eq!(at(Some("ZA"), "Europe/Rome"), Some((-26.3, 28.0)));
        assert_eq!(at(Some("US"), "Europe/Rome"), Some((40.7, -74.0)));
        assert_eq!(at(Some("US"), "America/Los_Angeles"), Some((34.1, -118.2)));
        // A country that shares another's zone, and none to go by.
        assert_eq!(at(Some("AX"), "UTC"), Some((60.2, 25.0)));
        assert_eq!(at(Some("XX"), "UTC"), None);
        assert_eq!(at(None, "UTC"), None);
    }

    #[test]
    fn the_country_of_a_network_code() {
        let xml = r#"<serviceproviders format="2.0">
            <country code="fi"><provider><name>A</name><gsm>
              <network-id mcc="244" mnc="05"/><network-id mcc="244" mnc="91"/>
            </gsm></provider></country>
            <country code="ax"><provider><name>B</name><gsm>
              <network-id mcc="244" mnc="14"/>
            </gsm></provider></country>
            </serviceproviders>"#;
        assert_eq!(country(xml, 244).as_deref(), Some("FI"));
        assert_eq!(country(xml, 222), None);
        assert_eq!(country("not xml", 244), None);
    }

    #[test]
    fn keeps_the_area_of_a_good_fix() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), None);
        // The store's folder is made when the store opens, not here.
        let place = Place::of(-33.8568, 151.2153, 12.0).unwrap();
        assert!(save(dir.path(), place).is_err());
        fs::create_dir(dir.path().join(config::STORE)).unwrap();
        save(dir.path(), place).unwrap();
        let kept = load(dir.path()).unwrap();
        assert_eq!(kept, place);
        assert_eq!((kept.latitude(), kept.longitude()), (-33.9, 151.2));
        let text = fs::read_to_string(path(dir.path())).unwrap();
        assert_eq!(text, "-339 1512\n");
    }

    #[test]
    fn a_vague_or_impossible_fix_names_no_place() {
        assert_eq!(Place::of(45.0, 9.0, 80_000.0), None);
        assert_eq!(Place::of(45.0, 9.0, f64::NAN), None);
        assert_eq!(Place::of(f64::NAN, 9.0, 5.0), None);
        assert_eq!(Place::of(95.0, 9.0, 5.0), None);
        assert_eq!(Place::of(0.0, 200.0, 5.0), None);
    }

    #[test]
    fn a_damaged_file_is_no_place() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(config::STORE)).unwrap();
        for text in ["", "12", "a b", "9999 0", "10 20 30"] {
            fs::write(path(dir.path()), text).unwrap();
            assert_eq!(load(dir.path()), None, "{text:?}");
        }
    }
}
