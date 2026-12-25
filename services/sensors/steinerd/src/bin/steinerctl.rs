//! steinerctl: what steinerd reports, and what the sensor core offers.

use std::error::Error;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use async_io::Timer;
use futures_lite::{StreamExt, future};
use steinerd::bus::{Kind, NAME, PATH};
use steinerd::pb::{Reader, Value};
use steinerd::ssc::{Attributes, Core, attr};
use steinerd::usf::{self, Hub, Registry};
use zbus::MatchRule;
use zbus::fdo::PropertiesProxy;
use zbus::message::Type;
use zbus::names::InterfaceName;
use zbus::zvariant::OwnedValue;

const INTERFACE: &str = "org.steinerd.Sensors1";

const USAGE: &str = "usage: steinerctl status
       steinerctl watch [SENSOR]...      every sensor without one: orientation,
                                         light, rear-light, rgb, rear-rgb, rear-flicker,
                                         proximity, accel, gyro, compass,
                                         pressure, steps, pickup, double-twist,
                                         significant-motion
       steinerctl list [DATA_TYPE]...    sensors the core offers
       steinerctl raw DATA_TYPE [HZ]     10 s of events, from the core
                                         (HZ only for continuous sensors)
On the Pixel 6, list and raw speak to USF on the AoC, whose device only one
client opens at a time: stop steinerd first. There a DATA_TYPE is a sensor
id from list, a type (accel, gyro, mag, proximity, ambient_light, pressure,
...), or part of a sensor's name; list without one shows every sensor.";

/// What `list` looks up on the sensor core when given nothing.
const TYPES: &[&str] = &[
    "accel",
    "gyro",
    "gyro_cal",
    "mag",
    "mag_cal",
    "proximity",
    "ambient_light",
    "ambient_light_rear",
    "rgb",
    "rgb_rear",
    "flicker_rear",
    "gravity",
    "rotv",
    "game_rv",
    "pressure",
    "hall",
    "significant_motion",
    "step_detect",
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result: Result<(), Box<dyn Error>> = async_io::block_on(async {
        match args[..] {
            ["status"] => status().await,
            ["watch"] => watch(&Kind::ALL.map(Kind::name)).await,
            ["watch", ref sensors @ ..] => watch(sensors).await,
            ["list", ref types @ ..] if on_usf() => usf_list(types).await,
            ["list"] => list(TYPES).await,
            ["list", ref types @ ..] => list(types).await,
            ["raw", data_type] if on_usf() => usf_raw(data_type, None).await,
            ["raw", data_type, hz] if on_usf() => usf_raw(data_type, Some(hz.parse()?)).await,
            ["raw", data_type] => raw(data_type, None).await,
            ["raw", data_type, hz] => raw(data_type, Some(hz.parse()?)).await,
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    });
    if let Err(e) = result {
        eprintln!("steinerctl: {e}");
        std::process::exit(1);
    }
}

async fn properties() -> Result<(zbus::Connection, PropertiesProxy<'static>), Box<dyn Error>> {
    let conn = zbus::Connection::system().await?;
    let props = PropertiesProxy::builder(&conn)
        .destination(NAME)?
        .path(PATH)?
        .build()
        .await?;
    Ok((conn, props))
}

fn show(name: &str, value: &OwnedValue) -> String {
    use zbus::zvariant::Value::{F64, Structure};
    if let Structure(s) = &**value {
        return match s.fields() {
            [F64(a), F64(b)] => format!("{name}={a:.2},{b:.2}"),
            [F64(x), F64(y), F64(z)] => format!("{name}={x:.2},{y:.2},{z:.2}"),
            _ => format!("{name}={value:?}"),
        };
    }
    let text = match (
        value.downcast_ref::<bool>(),
        value.downcast_ref::<f64>(),
        value.downcast_ref::<&str>(),
        value.downcast_ref::<u8>(),
        value.downcast_ref::<u64>(),
    ) {
        (Ok(b), ..) => b.to_string(),
        (_, Ok(f), ..) => format!("{f:.1}"),
        (_, _, Ok(s), ..) => s.to_owned(),
        (_, _, _, Ok(n), ..) => n.to_string(),
        (_, _, _, _, Ok(n)) => n.to_string(),
        _ => format!("{value:?}"),
    };
    format!("{name}={text}")
}

async fn status() -> Result<(), Box<dyn Error>> {
    let (_conn, props) = properties().await?;
    let all = props.get_all(InterfaceName::try_from(INTERFACE)?).await?;
    let mut all: Vec<_> = all.iter().collect();
    all.sort_by_key(|(name, _)| name.as_str());
    for (name, value) in all {
        println!("{}", show(name, value));
    }
    Ok(())
}

/// Claims the sensors and prints every change and event until
/// interrupted.
async fn watch(sensors: &[&str]) -> Result<(), Box<dyn Error>> {
    let (conn, props) = properties().await?;
    let mut changes = props.receive_properties_changed().await?;
    let events = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(NAME)?
        .path(PATH)?
        .interface(INTERFACE)?
        .build();
    let mut events = zbus::MessageStream::for_match_rule(events, &conn, None).await?;
    for sensor in sensors {
        conn.call_method(Some(NAME), PATH, Some(INTERFACE), "Claim", &(sensor,))
            .await?;
    }
    loop {
        let line = future::or(
            async {
                let signal = changes.next().await?;
                let args = signal.args().ok()?;
                let line: Vec<String> = args
                    .changed_properties()
                    .iter()
                    .filter_map(|(name, v)| Some(show(name, &v.try_to_owned().ok()?)))
                    .collect();
                Some(line.join(" "))
            },
            async {
                let msg = events.next().await?.ok()?;
                Some(msg.header().member()?.to_string())
            },
        )
        .await;
        match line {
            Some(line) => println!("{line}"),
            None => return Ok(()),
        }
    }
}

async fn list(types: &[&str]) -> Result<(), Box<dyn Error>> {
    let core = Core::connect(Duration::from_secs(3)).await?;
    for data_type in types {
        let uids = match core.suids(data_type).await {
            Ok(uids) => uids,
            Err(e) => {
                println!("{data_type}: {e}");
                continue;
            }
        };
        if uids.is_empty() {
            println!("{data_type}: none");
        }
        for uid in uids {
            match core.attributes(uid).await {
                Ok(a) => println!(
                    "{data_type}: {uid} {} {} {} rates={:?}",
                    a.str(attr::VENDOR).unwrap_or("?"),
                    a.str(attr::NAME).unwrap_or("?"),
                    if a.on_change() {
                        "on-change"
                    } else {
                        "continuous"
                    },
                    a.rates(),
                ),
                Err(e) => println!("{data_type}: {uid} attributes: {e}"),
            }
        }
    }
    Ok(())
}

// A periodic request to an on-change sensor can be fatal to the ADSP.
// Verify the actual attributes, even if the caller names a known type.
fn raw_rate(
    data_type: &str,
    hz: Option<f32>,
    attrs: &Attributes,
) -> Result<Option<f32>, &'static str> {
    match data_type {
        "flicker_rear" => {
            if hz.is_some() || !attrs.oplus_optical(data_type) {
                return Err("expected an on-change TCS3408 with no rate");
            }
            Ok(None)
        }
        _ if hz.is_some_and(|rate| {
            !rate.is_finite() || rate <= 0.0 || !attrs.continuous(data_type)
        }) =>
        {
            Err("a positive rate requires a continuous sensor")
        }
        _ => Ok(hz),
    }
}

/// Streams one sensor straight from the core and prints each event's fields.
async fn raw(data_type: &str, hz: Option<f32>) -> Result<(), Box<dyn Error>> {
    let core = Core::connect(Duration::from_secs(3)).await?;
    let uid = *core
        .suids(data_type)
        .await?
        .first()
        .ok_or("no such sensor")?;
    let hz = if hz.is_some() || data_type == "flicker_rear" {
        raw_rate(data_type, hz, &core.attributes(uid).await?)?
    } else {
        None
    };
    core.enable(uid, hz).await?;
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        // An on-change sensor may say nothing for the whole 10 s.
        let events = future::or(async { Some(core.events().await) }, async {
            Timer::at(until).await;
            None
        })
        .await;
        let Some(events) = events else { break };
        for e in events? {
            let fields: Vec<String> = Reader::new(&e.payload)
                .map(|(f, v)| match v {
                    Value::Varint(n) => format!("{f}={n}"),
                    Value::Fixed32(_) => format!("{f}={:.3}", v.as_f32().unwrap_or_default()),
                    Value::Fixed64(n) => format!("{f}=0x{n:x}"),
                    Value::Bytes(_) => format!("{f}={:?}", v.floats()),
                })
                .collect();
            println!("{} msg={} {}", e.timestamp, e.msg_id, fields.join(" "));
        }
    }
    core.disable(uid).await?;
    Ok(())
}

/// USF's sensor types by the names `list` and `raw` take, the sensor
/// core's where it has the same sensor.
const USF_TYPES: &[(&str, u32)] = &[
    ("accel", usf::kind::ACCEL),
    ("gyro", usf::kind::GYRO),
    ("proximity", usf::kind::PROXIMITY),
    ("pressure", usf::kind::PRESSURE),
    ("mag", 6),
    ("ambient_light", usf::kind::LIGHT),
    ("double_twist", usf::kind::DOUBLE_TWIST),
    ("game_rv", 20),
    ("gravity", 22),
    ("rotv", usf::kind::ROTATION_VECTOR),
    ("significant_motion", usf::kind::SIGNIFICANT_MOTION),
    ("step_detect", 29),
    ("step_count", usf::kind::STEP_COUNTER),
    ("tilt", 31),
    ("pickup", usf::kind::QUICK_PICKUP),
];

/// Whether this phone's sensors are on USF rather than a sensor core.
fn on_usf() -> bool {
    Path::new(usf::DEVICE).exists()
}

fn usf_type_name(kind: u32) -> String {
    USF_TYPES
        .iter()
        .find(|(_, k)| *k == kind)
        .map_or_else(|| format!("type{kind}"), |(name, _)| (*name).to_owned())
}

/// Opens USF with the registry loaded, as steinerd does each time it
/// starts: the AoC's sensor drivers wait for it.
async fn usf_hub() -> Result<Hub, Box<dyn Error>> {
    let hub = match Hub::open(usf::DEVICE).await {
        Ok(hub) => hub,
        Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
            return Err(format!("{} is busy: stop steinerd first", usf::DEVICE).into());
        }
        Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", usf::DEVICE)).into()),
    };
    if let Some(registry) = Registry::load() {
        hub.load_registry(&registry).await?;
    }
    Ok(hub)
}

/// Whether a sensor is the one a DATA_TYPE argument names.
fn usf_matches(info: &usf::Info, arg: &str) -> bool {
    if let Ok(id) = arg.parse::<u32>() {
        return info.id == id;
    }
    if let Some((_, kind)) = USF_TYPES.iter().find(|(name, _)| *name == arg) {
        return info.kind == *kind;
    }
    info.name.to_lowercase().contains(&arg.to_lowercase())
}

async fn usf_list(types: &[&str]) -> Result<(), Box<dyn Error>> {
    let hub = usf_hub().await?;
    let mut ids = hub.sensors().await?;
    ids.sort_unstable();
    for id in ids {
        let info = hub.info(id).await?;
        if !types.is_empty() && !types.iter().any(|t| usf_matches(&info, t)) {
            continue;
        }
        let mode = if info.on_change() {
            "on-change".to_owned()
        } else {
            format!("continuous slowest={} ms", info.max_period_ns / 1_000_000)
        };
        println!(
            "{id} {} {:?} {mode} range={}",
            usf_type_name(info.kind),
            info.name,
            info.max_range,
        );
    }
    Ok(())
}

/// Streams one USF sensor and prints each sample's values.
async fn usf_raw(arg: &str, hz: Option<f32>) -> Result<(), Box<dyn Error>> {
    let hub = usf_hub().await?;
    let mut ids = hub.sensors().await?;
    ids.sort_unstable();
    let mut found = None;
    for id in ids {
        let info = hub.info(id).await?;
        if usf_matches(&info, arg) {
            found = Some(info);
            break;
        }
    }
    let info = found.ok_or("no such sensor")?;
    if hz.is_some() && info.on_change() {
        return Err(format!("{} reports on change and takes no rate", info.name).into());
    }
    let period = match hz {
        Some(hz) if hz > 0.0 => Some((1e9 / f64::from(hz)) as i64),
        Some(_) => return Err("HZ must be above 0".into()),
        // Its slowest rate, but at least once a second.
        None if !info.on_change() => Some(info.max_period_ns.min(1_000_000_000)),
        None => None,
    };
    eprintln!("{} {:?}", info.id, info.name);
    let handle = hub.start(info.id, period).await?;
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        // An on-change sensor may say nothing for the whole 10 s.
        let samples = future::or(async { Some(hub.samples().await) }, async {
            Timer::at(until).await;
            None
        })
        .await;
        let Some(samples) = samples else { break };
        for s in samples?.iter().filter(|s| s.handle == handle) {
            let values = if s.kind == usf::kind::STEP_COUNTER {
                s.u64().map_or_else(String::new, |n| n.to_string())
            } else {
                s.floats()
                    .iter()
                    .map(|v| format!("{v:.3}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            println!("{} {values}", s.timestamp);
        }
    }
    hub.stop(info.id, handle).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use steinerd::ssc::AttrValue::*;
    use zbus::zvariant::Value;

    #[test]
    fn raw_flicker_checks_tcs3408_identity_and_stream_type() {
        let mut attrs = Attributes(vec![
            (attr::TYPE, vec![Str("flicker_rear".into())]),
            (attr::STREAM_TYPE, vec![Int(1)]),
            (attr::AVAILABLE, vec![Bool(true)]),
            (attr::VENDOR, vec![Str("oplus".into())]),
            (attr::NAME, vec![Str("tcs3408".into())]),
        ]);
        assert_eq!(raw_rate("flicker_rear", None, &attrs), Ok(None));
        assert!(raw_rate("flicker_rear", Some(5.), &attrs).is_err());
        attrs.0[1].1 = vec![Int(0)];
        assert!(raw_rate("flicker_rear", None, &attrs).is_err());
        attrs.0[1].1 = vec![Int(1)];
        attrs.0[3].1 = vec![Str("other".into())];
        assert!(raw_rate("flicker_rear", None, &attrs).is_err());
    }

    #[test]
    fn show_optical_samples() {
        let sample = Value::from((1.5, 2.5));
        assert_eq!(show("F", &sample.try_to_owned().unwrap()), "F=1.50,2.50");
    }
}
