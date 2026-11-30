//! Which carrier config the CP loads: the modem image's confpack holds a
//! `cfg.db` mapping SIM identities to carriers and carriers to a confpack
//! manifest. dmail matches the SIM as the stock RIL does, then names the
//! manifest in SET_CP_CARRIER_CONFIG.
//!
//! The tables, as the Pixel 6's database has them:
//! - `carrier_info`: carrier_id, mccmnc, imsi_prefix_xpattern (`_` and `%`),
//!   spn, gid1 (hex), iccid_prefix, ... `%` is any.
//! - `confmap`: carrier_id (text), parent_id (text), confman (40 hex digits).
//! - `carrier_parent`: carrier_id, parent_id.
//! - `confnames`: carrier_id, name (`us_vzw`); `carrier_name`: the name
//!   people know.

use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

/// What the SIM says about itself.
#[derive(Clone, Debug, Default)]
pub struct Sim {
    pub imsi: String,
    /// Hex, as read from EF_GID1, `FF` padding and all; empty if none.
    pub gid1: String,
    pub iccid: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Carrier {
    /// The carrier the SIM matched.
    pub id: i64,
    pub name: Option<String>,
    /// The carrier whose confpack entry is used: itself or an ancestor.
    pub config_id: i64,
    /// The entry's name, such as `us_vzw`.
    pub config_name: Option<String>,
    pub manifest: [u8; 20],
}

/// Rows matching the SIM, most specific first: the most fields that are not
/// wildcards, then the longest MCC/MNC. GID1 matches by prefix, either case,
/// padding dropped on both sides: the database pads with `0`, SIMs with `F`.
/// The SPN is not read from the SIM, so rows that name one do not match.
const CANDIDATES: &str = "
SELECT carrier_id
FROM carrier_info
WHERE substr(?1, 1, length(mccmnc)) = mccmnc
  AND ?1 LIKE imsi_prefix_xpattern || '%'
  AND (gid1 = '%'
       OR (?2 != '' AND rtrim(upper(?2), 'F') LIKE
           coalesce(nullif(rtrim(upper(gid1), '0'), ''), upper(gid1)) || '%'))
  AND spn = '%'
  AND (iccid_prefix IS NULL OR iccid_prefix = '' OR ?3 LIKE iccid_prefix || '%')
ORDER BY (gid1 != '%') + (imsi_prefix_xpattern != '%')
         + (iccid_prefix IS NOT NULL AND iccid_prefix != '') DESC,
         length(mccmnc) DESC, carrier_id";

/// Ancestors are followed at most this far, in case of a loop.
const MAX_DEPTH: usize = 8;

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    // The modem partition is mounted read-only: no journal, no locks.
    let uri = format!("file:{}?mode=ro&immutable=1", path.display());
    Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
}

/// The carrier for this SIM: the first matching row whose carrier, or an
/// ancestor of it, has a confpack entry; else the default entry, carrier 0.
pub fn lookup(db: &Connection, sim: &Sim) -> Result<Carrier, String> {
    let e = |e: rusqlite::Error| format!("cfg.db: {e}");
    let mut st = db.prepare(CANDIDATES).map_err(e)?;
    let ids: Vec<i64> = st
        .query_map(params![sim.imsi, sim.gid1, sim.iccid], |r| r.get(0))
        .map_err(e)?
        .collect::<Result<_, _>>()
        .map_err(e)?;
    for id in ids.into_iter().chain([0]) {
        if let Some((config_id, manifest)) = entry(db, id).map_err(e)? {
            let name = |table: &str, id: i64| {
                db.query_row(
                    &format!("SELECT name FROM {table} WHERE carrier_id = ?1"),
                    [id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
            };
            return Ok(Carrier {
                id,
                name: name("carrier_name", id).map_err(e)?,
                config_id,
                config_name: name("confnames", config_id).map_err(e)?,
                manifest: parse_manifest(&manifest)
                    .ok_or_else(|| format!("cfg.db: bad manifest {manifest:?}"))?,
            });
        }
    }
    Err("cfg.db: no confpack entry, not even the default".into())
}

/// The confpack entry of `id` or its nearest ancestor.
fn entry(db: &Connection, mut id: i64) -> rusqlite::Result<Option<(i64, String)>> {
    for _ in 0..MAX_DEPTH {
        let row: Option<(String, Option<String>)> = db
            .query_row(
                "SELECT confman, parent_id FROM confmap WHERE CAST(carrier_id AS INTEGER) = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((manifest, _)) = row {
            return Ok(Some((id, manifest)));
        }
        let parent: Option<i64> = db
            .query_row(
                "SELECT parent_id FROM carrier_parent WHERE carrier_id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        match parent {
            Some(p) if p != id => id = p,
            _ => return Ok(None),
        }
    }
    Ok(None)
}

fn parse_manifest(hex: &str) -> Option<[u8; 20]> {
    if hex.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real database's shape, with made-up rows shaped like its
    /// Verizon ones.
    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"
CREATE TABLE carrier_info (carrier_id INTEGER NOT NULL, mccmnc TEXT NOT NULL,
  imsi_prefix_xpattern TEXT DEFAULT "%", spn TEXT DEFAULT "%", plmn_name TEXT,
  gid1 TEXT DEFAULT "%", gid2 TEXT DEFAULT "%", preferred_apn TEXT,
  iccid_prefix TEXT, privelege_access_rule TEXT);
CREATE TABLE confmap (carrier_id TEXT NOT NULL UNIQUE, parent_id TEXT, confman TEXT NOT NULL);
CREATE TABLE carrier_parent (carrier_id INTEGER NOT NULL UNIQUE, parent_id INTEGER NOT NULL);
CREATE TABLE confnames (carrier_id INTEGER NOT NULL UNIQUE, name TEXT NOT NULL);
CREATE TABLE carrier_name (carrier_id INTEGER NOT NULL UNIQUE, name TEXT NOT NULL);
INSERT INTO carrier_info (carrier_id, mccmnc, gid1) VALUES
  (1839, '311480', '%'), (1839, '310590', '%'),
  (1802, '311480', 'BA00040000000000'),
  (1900, '311480', 'BA00130000000000'),
  (1901, '311480', 'BA00010000000000');
INSERT INTO carrier_info (carrier_id, mccmnc, spn) VALUES (1950, '311480', 'Other');
INSERT INTO confmap VALUES
  ('0', '', '0000000000000000000000000000000000000001'),
  ('1839', '', 'a1686c5463b4378cf0605a6a6cf7c9fc45a5a79a'),
  ('1900', '', '00000000000000000000000000000000000019ff');
INSERT INTO carrier_parent VALUES (1901, 1839);
INSERT INTO confnames VALUES (0, 'wildcard'), (1839, 'us_vzw'), (1900, 'us_mvno');
INSERT INTO carrier_name VALUES (1839, 'Verizon Wireless'), (1802, 'cellcom');
"#,
        )
        .unwrap();
        db
    }

    fn sim(imsi: &str, gid1: &str) -> Sim {
        Sim {
            imsi: imsi.into(),
            gid1: gid1.into(),
            iccid: "8914800000000000000".into(),
        }
    }

    #[test]
    fn plain_verizon_sim() {
        let c = lookup(&db(), &sim("311480000000001", "")).unwrap();
        assert_eq!((c.id, c.config_id), (1839, 1839));
        assert_eq!(c.config_name.as_deref(), Some("us_vzw"));
        assert_eq!(c.name.as_deref(), Some("Verizon Wireless"));
        assert_eq!(c.manifest[..3], [0xa1, 0x68, 0x6c]);
    }

    #[test]
    fn mvno_by_gid1_with_its_own_entry() {
        // SIM pads with F, the database with 0.
        let c = lookup(&db(), &sim("311480000000001", "BA0013FFFFFFFFFF")).unwrap();
        assert_eq!((c.id, c.config_name.as_deref()), (1900, Some("us_mvno")));
        let c = lookup(&db(), &sim("311480000000001", "ba0013ff")).unwrap();
        assert_eq!(c.id, 1900);
    }

    #[test]
    fn mvno_through_its_parent() {
        let c = lookup(&db(), &sim("311480000000001", "BA0001FF")).unwrap();
        assert_eq!((c.id, c.config_id), (1901, 1839));
        assert_eq!(c.config_name.as_deref(), Some("us_vzw"));
    }

    #[test]
    fn matched_without_an_entry_falls_to_the_next_row() {
        let c = lookup(&db(), &sim("311480000000001", "BA0004FF")).unwrap();
        assert_eq!((c.id, c.config_id), (1839, 1839));
    }

    #[test]
    fn unknown_network_gets_the_default() {
        let c = lookup(&db(), &sim("001010000000001", "")).unwrap();
        assert_eq!((c.id, c.config_name.as_deref()), (0, Some("wildcard")));
    }

    #[test]
    fn manifests() {
        assert!(parse_manifest("a1686c5463b4378cf0605a6a6cf7c9fc45a5a79a").is_some());
        assert!(parse_manifest("a1686c").is_none());
        assert!(parse_manifest("zz686c5463b4378cf0605a6a6cf7c9fc45a5a79a").is_none());
    }
}
