"""A/B slot state in a Qualcomm phone's partition tables, read and planned.

A Qualcomm bootloader marks the active slot in the GPT twice:

- the slot attributes in bits 48-55 of each `_a`/`_b` entry (priority,
  active, retry count, successful, unbootable);
- on many phones also the type GUIDs: the firmware finds uefi, abl, boot
  and the rest by type, so the active member of a pair carries one type
  and the inactive member another, and a switch swaps them.

A table where the two disagree does not boot. Nubia's NX809J stopped in its
fastboot, which can neither switch nor write, after qbootctl moved only the
21 partitions it knows of and the bootloader's fallback moved only the
attributes back.

So a switch here never uses a list of partitions. Each slot's type layout
is taken from a table that booted: whenever a phone runs a slot and its
table agrees with itself, that table's types are saved as the slot's
layout. A switch writes the target slot's saved layout over every pair, sets
the attributes the way Android's boot HAL does, and rewrites both copies of
every table with their checksums.
"""
import json
import os
import shutil
import struct
import uuid
import zlib
from dataclasses import dataclass, field

ENTRY_ATTR = 48
INACTIVE_TYPE = "77036cd4-03d5-42bb-8ed1-37e5a88baa34"

PRIORITY = 0x03
ACTIVE = 0x04
RETRY_SHIFT = 3
RETRY_MASK = 0x38
SUCCESSFUL = 0x40
UNBOOTABLE = 0x80


def slot_byte(attr):
    return (attr >> 48) & 0xFF


def with_slot_byte(attr, byte):
    return (attr & ~(0xFF << 48)) | (byte << 48)


def describe(byte):
    return (f"pri{byte & PRIORITY} act{(byte & ACTIVE) >> 2} "
            f"retry{(byte & RETRY_MASK) >> RETRY_SHIFT} "
            f"succ{(byte & SUCCESSFUL) >> 6} unb{(byte & UNBOOTABLE) >> 7}")


class TableError(Exception):
    pass


@dataclass
class Entry:
    index: int
    type: str
    unique: str
    first: int
    last: int
    attr: int
    name: str


@dataclass
class Disk:
    """One disk's GPT: the header and entry array of both copies."""
    key: str                  # where it was read: "sde" or "lun4"
    sector: int
    guid: str
    alt_lba: int
    entries_lba: int          # main copy
    backup_entries_lba: int
    count: int
    size: int
    entries: list = field(default_factory=list)
    raw_entries: bytes = b""
    main_header: bytes = b""
    backup_header: bytes = b""

    @property
    def entry_sectors(self):
        return -(-self.count * self.size // self.sector)


def _header(raw, what):
    if raw[:8] != b"EFI PART":
        raise TableError(f"{what}: no GPT header")
    size = struct.unpack_from("<I", raw, 12)[0]
    crc = struct.unpack_from("<I", raw, 16)[0]
    zeroed = bytearray(raw[:size])
    zeroed[16:20] = b"\0\0\0\0"
    if zlib.crc32(zeroed) != crc:
        raise TableError(f"{what}: header checksum wrong")
    cur, alt = struct.unpack_from("<QQ", raw, 24)
    guid = str(uuid.UUID(bytes_le=bytes(raw[56:72])))
    lba, count, esize, ecrc = struct.unpack_from("<QIII", raw, 72)
    return dict(size=size, cur=cur, alt=alt, guid=guid, lba=lba, count=count,
                esize=esize, ecrc=ecrc)


def parse_entries(raw, count, size):
    out = []
    for i in range(count):
        e = raw[i * size:(i + 1) * size]
        if e[:16] == b"\0" * 16:
            continue
        first, last, attr = struct.unpack_from("<QQQ", e, 32)
        out.append(Entry(i, str(uuid.UUID(bytes_le=bytes(e[:16]))),
                         str(uuid.UUID(bytes_le=bytes(e[16:32]))), first, last,
                         attr, e[56:128].decode("utf-16-le").rstrip("\0")))
    return out


def parse_disk(key, sector, main, backup):
    """main: the disk's first sectors (LBA 0 on, through the entries).
    backup: its last sectors, ending with the backup header."""
    h = _header(main[sector:2 * sector], f"{key} main")
    nbytes = h["count"] * h["esize"]
    ents = main[h["lba"] * sector:h["lba"] * sector + nbytes]
    if len(ents) != nbytes or zlib.crc32(ents) != h["ecrc"]:
        raise TableError(f"{key} main: entry checksum wrong")
    hb = _header(backup[-sector:], f"{key} backup")
    if hb["cur"] != h["alt"] or hb["alt"] != h["cur"]:
        raise TableError(f"{key}: backup header is not where the main one says")
    first_backup_lba = h["alt"] + 1 - len(backup) // sector
    off = (hb["lba"] - first_backup_lba) * sector
    bents = backup[off:off + nbytes]
    if zlib.crc32(bents) != hb["ecrc"]:
        raise TableError(f"{key} backup: entry checksum wrong")
    d = Disk(key, sector, h["guid"], h["alt"], h["lba"], hb["lba"],
             h["count"], h["esize"])
    d.raw_entries = bytes(ents)
    d.entries = parse_entries(ents, h["count"], h["esize"])
    d.main_header = bytes(main[sector:sector + h["size"]])
    d.backup_header = bytes(backup[-sector:][:hb["size"]])
    # The backup copy's entries may differ from the main ones; they are
    # rewritten from the main ones on any change.
    d.backup_entries_differ = bents != ents
    d.raw_main, d.raw_backup = bytes(main), bytes(backup)
    return d


def sector_size(first_sectors):
    for s in (4096, 512):
        if first_sectors[s:s + 8] == b"EFI PART":
            return s
    raise TableError("no GPT header at 512 or 4096 bytes")


class Tables:
    """Every disk's table, and the slot pairs across them."""

    def __init__(self, disks):
        self.disks = disks
        self.by_name = {}
        for d in disks:
            for e in d.entries:
                if e.name in self.by_name:
                    raise TableError(f"partition {e.name} on two disks")
                self.by_name[e.name] = (d, e)

    def pairs(self):
        for name in sorted(self.by_name):
            if name.endswith("_a") and name[:-1] + "b" in self.by_name:
                yield name[:-2], self.by_name[name], self.by_name[name[:-1] + "b"]

    def slot_by_attributes(self):
        a = slot_byte(self.by_name["boot_a"][1].attr) & ACTIVE
        b = slot_byte(self.by_name["boot_b"][1].attr) & ACTIVE
        if bool(a) == bool(b):
            raise TableError("boot_a and boot_b are both active or both inactive")
        return "a" if a else "b"

    def layout(self, slot):
        """The type of each pair's members with `slot` active."""
        return {name: {"a": a[1].type, "b": b[1].type} for name, a, b in self.pairs()}

    def problems(self, slot, layout=None):
        """What disagrees with `slot` being active; empty when the table is
        whole. With a saved layout of that slot, the types are checked
        against it; without one, only the attributes and the shared
        inactive type."""
        out = []
        for name, (_, a), (_, b) in self.pairs():
            on, off = (a, b) if slot == "a" else (b, a)
            if slot_byte(off.attr) & ACTIVE:
                out.append(f"{off.name} is active")
            if not slot_byte(on.attr) & ACTIVE and (
                    slot_byte(off.attr) & ACTIVE or slot_byte(on.attr) & PRIORITY):
                out.append(f"{on.name} is not active")
            if on.type == INACTIVE_TYPE:
                out.append(f"{on.name} has the inactive type")
            if layout is not None:
                want = layout.get(name)
                if want is None:
                    out.append(f"{name}: not in the saved layout")
                elif (a.type, b.type) != (want["a"], want["b"]):
                    out.append(f"{name}: types differ from slot {slot}'s saved layout")
        if layout is not None:
            missing = set(layout) - {n for n, _, _ in self.pairs()}
            out += [f"{n}: in the saved layout, not on the phone" for n in sorted(missing)]
        return out

    def plan(self, target, layout, keep_retries=False):
        """New entry arrays making `target` active: every pair takes the
        types of `layout` (the target's saved layout), and the attributes
        move as Android's boot HAL moves them. Returns {disk key: bytes}
        for the disks that change, and a list of the changes."""
        new = {d.key: bytearray(d.raw_entries) for d in self.disks}
        changes = []
        for name, (da, a), (db, b) in self.pairs():
            want = layout.get(name)
            if want is None:
                raise TableError(f"{name} is not in slot {target}'s layout")
            for disk, e, other in ((da, a, b), (db, b, a)):
                letter = e.name[-1]
                byte = slot_byte(e.attr)
                carries_state = (byte | slot_byte(other.attr)) & PRIORITY
                if letter == target:
                    if carries_state:
                        nb = PRIORITY | ACTIVE | (7 << RETRY_SHIFT) if not keep_retries \
                            else (byte | PRIORITY | ACTIVE) & ~(UNBOOTABLE | SUCCESSFUL)
                    else:
                        nb = byte | ACTIVE
                else:
                    nb = byte & ~ACTIVE
                attr = with_slot_byte(e.attr, nb)
                typ = want[letter]
                off = e.index * disk.size
                buf = new[disk.key]
                if typ != e.type:
                    buf[off:off + 16] = uuid.UUID(typ).bytes_le
                if attr != e.attr:
                    struct.pack_into("<Q", buf, off + ENTRY_ATTR, attr)
                if typ != e.type or attr != e.attr:
                    changes.append((e.name, e.type, typ, describe(byte), describe(nb)))
        return {k: bytes(v) for k, v in new.items()
                if bytes(v) != next(d.raw_entries for d in self.disks if d.key == k)}, changes


def headers_for(disk, entries):
    """Main and backup headers for a new entry array."""
    ecrc = zlib.crc32(entries)
    out = []
    for h in (disk.main_header, disk.backup_header):
        h = bytearray(h)
        struct.pack_into("<I", h, 88, ecrc)
        h[16:20] = b"\0\0\0\0"
        struct.pack_into("<I", h, 16, zlib.crc32(h))
        out.append(bytes(h).ljust(disk.sector, b"\0"))
    return out


def writes_for(disk, entries):
    """(lba, bytes) to write a disk's new table: main header and entries,
    backup entries and header."""
    main_h, backup_h = headers_for(disk, entries)
    padded = entries.ljust(disk.entry_sectors * disk.sector, b"\0")
    return [(1, main_h), (disk.entries_lba, padded),
            (disk.backup_entries_lba, padded), (disk.alt_lba, backup_h)]


def load_layout(path):
    with open(path) as f:
        return json.load(f)["pairs"]


def save_layout(path, tables, slot, source):
    data = {"slot": slot, "source": source,
            "disk": next(d.guid for d in tables.disks if "boot_a" in
                         {e.name for e in d.entries}),
            "pairs": tables.layout(slot)}
    with open(path, "w") as f:
        json.dump(data, f, indent=1, sort_keys=True)
        f.write("\n")


STATE = os.path.expanduser("~/.local/share/phonewave/slots")


def unit_dir(tables):
    """Where this phone's layouts and tables are kept: named by the GUID of
    the disk holding boot_a, the same from the running system and from
    EDL."""
    path = os.path.join(STATE, tables.by_name["boot_a"][0].guid)
    os.makedirs(path, exist_ok=True)
    return path


def save_tables(disks, path):
    """Each disk's first and last sectors as read, by disk GUID."""
    if os.path.isdir(path):
        shutil.rmtree(path)
    os.makedirs(path)
    meta = {}
    for d in disks:
        for part, data in (("main", d.raw_main), ("backup", d.raw_backup)):
            with open(os.path.join(path, f"{d.guid}.{part}"), "wb") as f:
                f.write(data)
        meta[d.guid] = {"read_as": d.key, "sector": d.sector, "alt_lba": d.alt_lba,
                        "names": sorted(e.name for e in d.entries)[:8]}
    with open(os.path.join(path, "disks.json"), "w") as f:
        json.dump(meta, f, indent=1, sort_keys=True)
        f.write("\n")


def restore_regions(disks, path):
    """(disk, lba, bytes) writing back the tables saved in `path` over the
    disks with the same GUIDs, after checking the saved copies. Header and
    entries only: the protective MBR and data sectors are left alone."""
    with open(os.path.join(path, "disks.json")) as f:
        meta = json.load(f)
    out = []
    for d in disks:
        if d.guid not in meta:
            continue
        main = open(os.path.join(path, f"{d.guid}.main"), "rb").read()
        backup = open(os.path.join(path, f"{d.guid}.backup"), "rb").read()
        saved = parse_disk(d.key, d.sector, main, backup)
        if saved.alt_lba != d.alt_lba or saved.guid != d.guid:
            raise TableError(f"{d.key}: the saved table is for another disk")
        if main[d.sector:] == d.raw_main[d.sector:] and backup == d.raw_backup:
            continue
        out.append((d, 1, main[d.sector:]))
        out.append((d, d.alt_lba + 1 - len(backup) // d.sector, backup))
    missing = set(meta) - {d.guid for d in disks}
    if missing:
        raise TableError(f"saved tables of disks not found: {sorted(missing)}")
    return out


def remember(tables, running):
    """Save the running slot's layout and tables when the table agrees
    with itself; return what disagrees otherwise."""
    udir = unit_dir(tables)
    lpath = os.path.join(udir, f"layout-{running}.json")
    saved = load_layout(lpath) if os.path.exists(lpath) else None
    problems = tables.problems(running, saved)
    if not problems:
        save_layout(lpath, tables, running, f"read while slot {running} ran")
        save_tables(tables.disks, os.path.join(udir, f"tables-{running}"))
    return problems


def with_entries(tables, new):
    """A copy of `tables` with new entry arrays {disk key: bytes}."""
    import copy
    disks = []
    for d in tables.disks:
        c = copy.copy(d)
        if d.key in new:
            c.raw_entries = new[d.key]
            c.entries = parse_entries(new[d.key], d.count, d.size)
        disks.append(c)
    return Tables(disks)


def verify(after, new, target, layout):
    """What the read-back tables get wrong against the plan."""
    bad = [f"{d.key} entries" for d in after.disks
           if d.key in new and d.raw_entries != new[d.key]]
    bad += [f"{d.key} backup copy" for d in after.disks
            if d.key in new and d.backup_entries_differ]
    return bad + after.problems(target, layout)
