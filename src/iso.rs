//! Minimal ISO 9660 + El Torito writer/reader, enough to reproduce
//! what upstream does with
//!   mkisofs -d -R -U -max-iso9660-filenames -D -no-emul-boot \
//!           -boot-load-size N -b boot/etfsboot.com \
//!           -eltorito-alt-boot -no-emul-boot -e efi.img -o out.img template/
//! without needing mkisofs/genisoimage/xorriso installed.
//!
//! Deliberate differences from mkisofs: plain ISO 9660 names
//! (upper-case, `;1` version suffix, up to 31 chars) and no Rock Ridge
//! / Joliet extensions.  That is the classic Windows-install-ISO
//! layout that BOOTMGR and UEFI firmware read; long lower-case names
//! are not preserved.  Files must be < 4 GiB (single extent).

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const SECTOR: u64 = 2048;

#[derive(Clone)]
pub enum Src {
    Dir,
    File(PathBuf),
}

#[derive(Clone)]
pub struct Entry {
    /// Path inside the image, '/'-separated, original case.
    pub rel: String,
    pub size: u64,
    pub src: Src,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        matches!(self.src, Src::Dir)
    }
    fn parent(&self) -> &str {
        match self.rel.rfind('/') {
            Some(i) => &self.rel[..i],
            None => "",
        }
    }
    fn leaf(&self) -> &str {
        match self.rel.rfind('/') {
            Some(i) => &self.rel[i + 1..],
            None => &self.rel,
        }
    }
}

/// ISO 9660 name for one path component (without `;1`).
pub fn iso_name(leaf: &str, is_dir: bool) -> String {
    let mut out = String::new();
    for c in leaf.chars() {
        let c = c.to_ascii_uppercase();
        if c.is_ascii_alphanumeric() || c == '_' || (c == '.' && !is_dir && !out.is_empty()) {
            out.push(c);
        } else {
            out.push('_');
        }
        if out.len() >= 31 {
            break;
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

fn dir_record_name(e: &Entry) -> Vec<u8> {
    let name = iso_name(e.leaf(), e.is_dir());
    if e.is_dir() {
        name.into_bytes()
    } else if name.contains('.') {
        format!("{name};1").into_bytes()
    } else {
        format!("{name}.;1").into_bytes()
    }
}

/// Collect a template directory recursively (sorted, symlinks rejected).
pub fn collect(root: &Path) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    collect_into(root, "", &mut entries)?;
    entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(entries)
}

fn collect_into(dir: &Path, prefix: &str, entries: &mut Vec<Entry>) -> Result<(), String> {
    let mut items: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .map(|r| r.map(|e| e.path()))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    items.sort();
    for path in items {
        let name = path
            .file_name()
            .ok_or_else(|| format!("bad path {}", path.display()))?
            .to_string_lossy()
            .into_owned();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{} is a symlink; copy its target into the template instead",
                path.display()
            ));
        }
        if meta.is_dir() {
            entries.push(Entry { rel: rel.clone(), size: 0, src: Src::Dir });
            collect_into(&path, &rel, entries)?;
        } else if meta.is_file() {
            if meta.len() > 0xFFFF_FFFF {
                return Err(format!(
                    "{} is {} bytes; ISO 9660 single-extent files must be < 4 GiB",
                    path.display(),
                    meta.len()
                ));
            }
            entries.push(Entry { rel, size: meta.len(), src: Src::File(path) });
        } else {
            return Err(format!("{} is not a regular file or directory", path.display()));
        }
    }
    Ok(())
}

fn both16(v: u16) -> [u8; 4] {
    let le = v.to_le_bytes();
    let be = v.to_be_bytes();
    [le[0], le[1], be[0], be[1]]
}

fn both32(v: u32) -> [u8; 8] {
    let le = v.to_le_bytes();
    let be = v.to_be_bytes();
    [le[0], le[1], le[2], le[3], be[0], be[1], be[2], be[3]]
}

fn dir_record(extent: u32, size: u32, is_dir: bool, name: &[u8]) -> Vec<u8> {
    let mut len = 33 + name.len();
    if name.len() % 2 == 0 {
        len += 1;
    }
    let mut r = vec![0u8; len];
    r[0] = len as u8;
    r[2..10].copy_from_slice(&both32(extent));
    r[10..18].copy_from_slice(&both32(size));
    // Recording date: 2026-12-29 00:00:00 GMT (deterministic output).
    r[18] = 126;
    r[19] = 12;
    r[20] = 29;
    r[25] = if is_dir { 2 } else { 0 };
    r[28..32].copy_from_slice(&both16(1));
    r[32] = name.len() as u8;
    r[33..33 + name.len()].copy_from_slice(name);
    r
}

struct Layout {
    /// Directory rel paths in path-table order; "" is root (index 1).
    dirs: Vec<String>,
    dir_extent: BTreeMap<String, u32>,
    dir_size: BTreeMap<String, u32>,
    file_extent: BTreeMap<String, u32>,
    catalog_sector: u32,
    path_table_size: u32,
    path_table_l: u32,
    path_table_m: u32,
    total_sectors: u32,
}

fn sectors_for(bytes: u64) -> u64 {
    bytes.div_ceil(SECTOR)
}

fn layout(entries: &[Entry]) -> Result<Layout, String> {
    // Reject ISO-name collisions within a directory.
    let mut seen: BTreeMap<(String, Vec<u8>), String> = BTreeMap::new();
    for e in entries {
        let key = (e.parent().to_string(), dir_record_name(e));
        if let Some(other) = seen.insert(key, e.rel.clone()) {
            return Err(format!(
                "'{}' and '{}' map to the same ISO 9660 name; rename one",
                other, e.rel
            ));
        }
    }
    // Directories in path-table (breadth-first) order.
    let mut dirs: Vec<String> = vec![String::new()];
    let mut i = 0;
    while i < dirs.len() {
        let parent = dirs[i].clone();
        let mut children: Vec<&Entry> = entries
            .iter()
            .filter(|e| e.is_dir() && e.parent() == parent)
            .collect();
        children.sort_by_key(|e| iso_name(e.leaf(), true));
        for c in children {
            dirs.push(c.rel.clone());
        }
        i += 1;
    }
    // Path table size.
    let mut pt_size: u64 = 0;
    for d in &dirs {
        let name_len = if d.is_empty() {
            1
        } else {
            iso_name(d.rsplit('/').next().unwrap(), true).len()
        };
        pt_size += 8 + name_len as u64 + (name_len as u64 % 2);
    }
    // Directory data sizes (records never cross a sector boundary).
    let mut dir_size: BTreeMap<String, u32> = BTreeMap::new();
    for d in &dirs {
        let mut size: u64 = 0;
        let mut records = vec![
            dir_record(0, 0, true, &[0]),
            dir_record(0, 0, true, &[1]),
        ];
        let mut children: Vec<&Entry> =
            entries.iter().filter(|e| e.parent() == d.as_str()).collect();
        children.sort_by_key(|e| dir_record_name(e));
        for c in children {
            records.push(dir_record(0, 0, c.is_dir(), &dir_record_name(c)));
        }
        for r in &records {
            let in_sector = size % SECTOR;
            if in_sector + r.len() as u64 > SECTOR {
                size += SECTOR - in_sector;
            }
            size += r.len() as u64;
        }
        dir_size.insert(d.clone(), (sectors_for(size) * SECTOR) as u32);
    }
    let path_table_l: u32 = 19;
    let pt_sectors = sectors_for(pt_size);
    let path_table_m = path_table_l + pt_sectors as u32;
    let catalog_sector = path_table_m + pt_sectors as u32;
    let mut next = catalog_sector as u64 + 1;
    let mut dir_extent = BTreeMap::new();
    for d in &dirs {
        dir_extent.insert(d.clone(), next as u32);
        next += sectors_for(dir_size[d] as u64);
    }
    let mut file_extent = BTreeMap::new();
    let mut files: Vec<&Entry> = entries.iter().filter(|e| !e.is_dir()).collect();
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    for f in files {
        file_extent.insert(f.rel.clone(), next as u32);
        next += sectors_for(f.size).max(if f.size == 0 { 0 } else { 1 });
    }
    if next > 0xFFFF_FFFF {
        return Err("image would exceed ISO 9660 limits".into());
    }
    Ok(Layout {
        dirs,
        dir_extent,
        dir_size,
        file_extent,
        catalog_sector,
        path_table_size: pt_size as u32,
        path_table_l,
        path_table_m,
        total_sectors: next as u32,
    })
}

fn path_table(entries: &[Entry], lay: &Layout, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for (idx, d) in lay.dirs.iter().enumerate() {
        let (name, parent_idx): (Vec<u8>, u16) = if d.is_empty() {
            (vec![0], 1)
        } else {
            let parent = match d.rfind('/') {
                Some(i) => &d[..i],
                None => "",
            };
            let pidx = lay.dirs.iter().position(|x| x == parent).unwrap() as u16 + 1;
            (
                iso_name(d.rsplit('/').next().unwrap(), true).into_bytes(),
                pidx,
            )
        };
        let _ = entries;
        let _ = idx;
        out.push(name.len() as u8);
        out.push(0);
        let extent = lay.dir_extent[d];
        if big_endian {
            out.extend_from_slice(&extent.to_be_bytes());
            out.extend_from_slice(&parent_idx.to_be_bytes());
        } else {
            out.extend_from_slice(&extent.to_le_bytes());
            out.extend_from_slice(&parent_idx.to_le_bytes());
        }
        out.extend_from_slice(&name);
        if name.len() % 2 == 1 {
            out.push(0);
        }
    }
    out
}

fn find_entry<'a>(entries: &'a [Entry], rel_lower: &str) -> Option<&'a Entry> {
    entries
        .iter()
        .find(|e| !e.is_dir() && e.rel.to_ascii_lowercase() == rel_lower)
}

fn boot_catalog(entries: &[Entry], lay: &Layout) -> Result<Vec<u8>, String> {
    let etfs = find_entry(entries, "boot/etfsboot.com")
        .ok_or("template is missing boot/etfsboot.com (BIOS boot image)")?;
    let efi = find_entry(entries, "efi.img")
        .ok_or("template is missing efi.img (UEFI boot image)")?;
    if etfs.size == 0 || etfs.size % 512 != 0 || etfs.size / 512 > 0xFFFF {
        return Err(format!(
            "boot/etfsboot.com is {} bytes; expected a multiple of 512 (2048 or 4096)",
            etfs.size
        ));
    }
    if efi.size == 0 || efi.size % 512 != 0 || efi.size / 512 > 0xFFFF {
        return Err(format!(
            "efi.img is {} bytes; expected a non-zero multiple of 512",
            efi.size
        ));
    }
    let mut cat = vec![0u8; SECTOR as usize];
    // Validation entry.
    cat[0] = 1;
    cat[1] = 0; // platform: 80x86
    // Checksum word at bytes 28-29, key bytes 0x55 0xAA at 30-31;
    // the 16 words of the entry must sum to zero.
    cat[30] = 0x55;
    cat[31] = 0xAA;
    let sum: u32 = (0..16)
        .map(|i| u16::from_le_bytes([cat[i * 2], cat[i * 2 + 1]]) as u32)
        .sum();
    let checksum = (0u32.wrapping_sub(sum) & 0xFFFF) as u16;
    cat[28..30].copy_from_slice(&checksum.to_le_bytes());
    // Default (BIOS) entry: no-emulation, load size = etfsboot/512.
    let d = 32;
    cat[d] = 0x88;
    cat[d + 1] = 0; // no emulation
    cat[d + 6..d + 8].copy_from_slice(&((etfs.size / 512) as u16).to_le_bytes());
    cat[d + 8..d + 12].copy_from_slice(&lay.file_extent[&etfs.rel].to_le_bytes());
    // Section header (final) for UEFI.
    let s = 64;
    cat[s] = 0x91;
    cat[s + 1] = 0xEF; // platform: UEFI
    cat[s + 2..s + 4].copy_from_slice(&1u16.to_le_bytes()); // one entry follows
    cat[s + 30] = 0x55;
    cat[s + 31] = 0xAA;
    let sum: u32 = (0..16)
        .map(|i| u16::from_le_bytes([cat[s + i * 2], cat[s + i * 2 + 1]]) as u32)
        .sum();
    let checksum = (0u32.wrapping_sub(sum) & 0xFFFF) as u16;
    cat[s + 28..s + 30].copy_from_slice(&checksum.to_le_bytes());
    // UEFI entry.
    let u = 96;
    cat[u] = 0x88;
    cat[u + 1] = 0;
    cat[u + 6..u + 8].copy_from_slice(&((efi.size / 512) as u16).to_le_bytes());
    cat[u + 8..u + 12].copy_from_slice(&lay.file_extent[&efi.rel].to_le_bytes());
    Ok(cat)
}

fn pvd(volume_id: &str, lay: &Layout) -> Vec<u8> {
    let mut s = vec![0u8; SECTOR as usize];
    s[0] = 1;
    s[1..6].copy_from_slice(b"CD001");
    s[6] = 1;
    for b in &mut s[8..40] {
        *b = b' ';
    }
    for b in &mut s[40..72] {
        *b = b' ';
    }
    let vid = iso_name(volume_id, true);
    s[40..40 + vid.len()].copy_from_slice(vid.as_bytes());
    s[80..88].copy_from_slice(&both32(lay.total_sectors));
    s[120..124].copy_from_slice(&both16(1)); // volume set size
    s[124..128].copy_from_slice(&both16(1)); // volume sequence number
    s[128..132].copy_from_slice(&both16(SECTOR as u16));
    s[132..140].copy_from_slice(&both32(lay.path_table_size));
    s[140..144].copy_from_slice(&lay.path_table_l.to_le_bytes());
    s[148..152].copy_from_slice(&lay.path_table_m.to_be_bytes());
    let root = dir_record(lay.dir_extent[""], lay.dir_size[""], true, &[0]);
    s[156..156 + root.len()].copy_from_slice(&root);
    for range in [190..318, 318..446, 446..574, 574..702] {
        for b in &mut s[range] {
            *b = b' ';
        }
    }
    // Creation / modification dates (deterministic).
    for at in [813usize, 830] {
        s[at..at + 16].copy_from_slice(b"2026122900000000");
        s[at + 16] = 0;
    }
    for at in [847usize, 864] {
        s[at..at + 16].copy_from_slice(b"0000000000000000");
        s[at + 16] = 0;
    }
    s[881] = 1; // file structure version
    s
}

fn boot_record(catalog_sector: u32) -> Vec<u8> {
    let mut s = vec![0u8; SECTOR as usize];
    s[0] = 0;
    s[1..6].copy_from_slice(b"CD001");
    s[6] = 1;
    let id = b"EL TORITO SPECIFICATION";
    s[7..7 + id.len()].copy_from_slice(id);
    s[71..75].copy_from_slice(&catalog_sector.to_le_bytes());
    s
}

fn write_at(f: &mut File, sector: u32, data: &[u8]) -> Result<(), String> {
    f.seek(SeekFrom::Start(sector as u64 * SECTOR))
        .map_err(|e| format!("seek failed: {e}"))?;
    f.write_all(data).map_err(|e| format!("write failed: {e}"))
}

/// Build the ISO image. Returns a human-readable summary.
pub fn build(entries: &[Entry], volume_id: &str, out: &Path) -> Result<String, String> {
    let lay = layout(entries)?;
    let catalog = boot_catalog(entries, &lay)?;
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(out)
        .map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    f.set_len(lay.total_sectors as u64 * SECTOR)
        .map_err(|e| format!("cannot size {}: {e}", out.display()))?;
    write_at(&mut f, 16, &pvd(volume_id, &lay))?;
    write_at(&mut f, 17, &boot_record(lay.catalog_sector))?;
    let mut term = vec![0u8; SECTOR as usize];
    term[0] = 255;
    term[1..6].copy_from_slice(b"CD001");
    term[6] = 1;
    write_at(&mut f, 18, &term)?;
    write_at(&mut f, lay.path_table_l, &path_table(entries, &lay, false))?;
    write_at(&mut f, lay.path_table_m, &path_table(entries, &lay, true))?;
    write_at(&mut f, lay.catalog_sector, &catalog)?;
    // Directories.
    for d in &lay.dirs {
        let parent = match d.rfind('/') {
            Some(i) => &d[..i],
            None => "",
        };
        let mut records = vec![
            dir_record(lay.dir_extent[d], lay.dir_size[d], true, &[0]),
            dir_record(lay.dir_extent[parent], lay.dir_size[parent], true, &[1]),
        ];
        let mut children: Vec<&Entry> =
            entries.iter().filter(|e| e.parent() == d.as_str()).collect();
        children.sort_by_key(|e| dir_record_name(e));
        for c in children {
            let (extent, size) = if c.is_dir() {
                (lay.dir_extent[&c.rel], lay.dir_size[&c.rel])
            } else {
                (lay.file_extent[&c.rel], c.size as u32)
            };
            records.push(dir_record(extent, size, c.is_dir(), &dir_record_name(c)));
        }
        let mut data = Vec::new();
        for r in &records {
            let in_sector = data.len() as u64 % SECTOR;
            if in_sector + r.len() as u64 > SECTOR {
                data.resize(data.len() + (SECTOR - in_sector) as usize, 0);
            }
            data.extend_from_slice(r);
        }
        write_at(&mut f, lay.dir_extent[d], &data)?;
    }
    // Files (streamed in chunks).
    for e in entries.iter().filter(|e| !e.is_dir()) {
        let sector = lay.file_extent[&e.rel];
        match &e.src {
            Src::File(path) => {
                let mut src = File::open(path)
                    .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
                f.seek(SeekFrom::Start(sector as u64 * SECTOR))
                    .map_err(|err| format!("seek failed: {err}"))?;
                // Copy at most the size recorded at collect time, so a
                // file growing under us cannot overwrite the next extent.
                let mut buf = vec![0u8; 1024 * 1024];
                let mut left = e.size;
                while left > 0 {
                    let want = left.min(buf.len() as u64) as usize;
                    let n = src
                        .read(&mut buf[..want])
                        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
                    if n == 0 {
                        break;
                    }
                    left -= n as u64;
                    f.write_all(&buf[..n])
                        .map_err(|err| format!("write failed: {err}"))?;
                }
            }
            Src::Dir => unreachable!(),
        }
    }
    f.sync_all().map_err(|e| format!("cannot sync {}: {e}", out.display()))?;
    let files = entries.iter().filter(|e| !e.is_dir()).count();
    Ok(format!(
        "{}: {} file(s), {} sectors ({} bytes), BIOS+UEFI El Torito boot",
        out.display(),
        files,
        lay.total_sectors,
        lay.total_sectors as u64 * SECTOR
    ))
}

// ---------- inspect ----------
fn read_sector(f: &mut File, sector: u64) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; SECTOR as usize];
    f.seek(SeekFrom::Start(sector * SECTOR))
        .map_err(|e| format!("seek failed: {e}"))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("cannot read sector {sector}: {e}"))?;
    Ok(buf)
}

fn le32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn walk(
    f: &mut File,
    extent: u32,
    size: u32,
    prefix: &str,
    out: &mut Vec<String>,
    depth: usize,
) -> Result<(), String> {
    if depth > 16 {
        return Err("directory nesting too deep (corrupt image?)".into());
    }
    if size as u64 > 64 * 1024 * 1024 {
        return Err(format!(
            "directory claims {size} bytes; refusing to read it (corrupt image?)"
        ));
    }
    let mut data = Vec::new();
    let mut sector = extent as u64;
    while (data.len() as u64) < size as u64 {
        data.extend_from_slice(&read_sector(f, sector)?);
        sector += 1;
    }
    data.truncate(size as usize);
    let mut pos = 0usize;
    while pos < data.len() {
        let len = data[pos] as usize;
        if len == 0 {
            // Padding to next sector.
            pos = (pos / SECTOR as usize + 1) * SECTOR as usize;
            continue;
        }
        if pos + len > data.len() || len < 34 {
            return Err("corrupt directory record".into());
        }
        let rec = &data[pos..pos + len];
        let rec_extent = le32_at(rec, 2);
        let rec_size = le32_at(rec, 10);
        let is_dir = rec[25] & 2 != 0;
        let name_len = rec[32] as usize;
        let name = &rec[33..33 + name_len];
        if name != [0] && name != [1] {
            let name_s = String::from_utf8_lossy(name).into_owned();
            let path = if prefix.is_empty() {
                name_s.clone()
            } else {
                format!("{prefix}/{name_s}")
            };
            out.push(format!(
                "{}{} {} (extent {})",
                path,
                if is_dir { "/" } else { "" },
                rec_size,
                rec_extent
            ));
            if is_dir {
                walk(f, rec_extent, rec_size, &path, out, depth + 1)?;
            }
        }
        pos += len;
    }
    Ok(())
}

pub fn inspect(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let file_size = f
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
        .len();
    if file_size < 19 * SECTOR || file_size % SECTOR != 0 {
        return Err(format!(
            "{} is {file_size} bytes; not a whole number of 2048-byte ISO sectors",
            path.display()
        ));
    }
    let pvd = read_sector(&mut f, 16)?;
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        return Err("no ISO 9660 primary volume descriptor at sector 16".into());
    }
    let volume_id = String::from_utf8_lossy(&pvd[40..72]).trim().to_string();
    let total = le32_at(&pvd, 80);
    let root_extent = le32_at(&pvd, 156 + 2);
    let root_size = le32_at(&pvd, 156 + 10);
    let mut lines = vec![
        format!("volume id: {volume_id}"),
        format!("sectors: {total} (file has {})", file_size / SECTOR),
    ];
    // Boot record + catalog.
    let br = read_sector(&mut f, 17)?;
    if br[0] == 0 && &br[1..6] == b"CD001" && br[7..30].starts_with(b"EL TORITO") {
        let catalog_sector = le32_at(&br, 71);
        lines.push(format!("El Torito boot catalog at sector {catalog_sector}"));
        let cat = read_sector(&mut f, catalog_sector as u64)?;
        if cat[0] == 1 && cat[30] == 0x55 && cat[31] == 0xAA {
            lines.push(format!("  validation entry platform {}", cat[1]));
        }
        let describe_entry = |at: usize, label: &str| -> String {
            format!(
                "  {label}: bootable={} media={} load-size={} LBA={}",
                cat[at] == 0x88,
                cat[at + 1],
                u16::from_le_bytes([cat[at + 6], cat[at + 7]]),
                le32_at(&cat, at + 8)
            )
        };
        lines.push(describe_entry(32, "BIOS default entry"));
        if cat[64] == 0x91 {
            lines.push(format!("  section header platform 0x{:02X}", cat[65]));
            lines.push(describe_entry(96, "UEFI entry"));
        }
    } else {
        lines.push("no El Torito boot record at sector 17".into());
    }
    lines.push("files:".into());
    let mut listing = Vec::new();
    walk(&mut f, root_extent, root_size, "", &mut listing, 0)?;
    for l in listing {
        lines.push(format!("  {l}"));
    }
    Ok(lines.join("\n") + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_names() {
        assert_eq!(iso_name("BOOTMGR", false), "BOOTMGR");
        assert_eq!(iso_name("boot.wim", false), "BOOT.WIM");
        assert_eq!(iso_name("microsoft", true), "MICROSOFT");
        assert_eq!(iso_name("etfsboot.com", false), "ETFSBOOT.COM");
    }
}
