//! Band 9 Pro full OTA. The inner ZZZ~ table points to independent ZIPs.
//! EGMI members have IDs only, so expose paths corroborated by the AP image.
use super::{FirmwareIndex, FirmwareSource, ResourceFile, SYSTEM_IMAGE, validate_romfs_component};
use crate::lvgl;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use zip::{CompressionMethod, ZipArchive};

const AP: &str = "data/ota/app/vela_ap.bin";
const TABLE: usize = 80;
const RECORD: usize = 128;
const MAX_MEMBER: usize = 16 << 20;
const MAX_EXPANDED: usize = 128 << 20;
const MAX_IMAGES: usize = 50_000;

fn word(bytes: &[u8], pos: usize) -> Result<u32, String> {
    bytes
        .get(pos..)
        .and_then(|tail| tail.first_chunk::<4>())
        .map(|w| u32::from_le_bytes(*w))
        .ok_or_else(|| "truncated ZZ or EGMI field".into())
}

fn range(data: &[u8], offset: usize, size: usize) -> Result<&[u8], String> {
    data.get(offset..)
        .and_then(|s| s.get(..size))
        .ok_or_else(|| "ZZ or EGMI entry outside its container".into())
}

fn valid_path(path: &str) -> bool {
    path.split('/')
        .all(|part| validate_romfs_component(part).is_ok())
}

struct Member<'a> {
    path: &'a str,
    zip: &'a [u8],
    crc: u32,
}

fn members(input: &[u8]) -> Result<Vec<Member<'_>>, String> {
    let data = range(input, word(input, 84)? as usize, word(input, 88)? as usize)?;
    if !data.starts_with(b"ZZZ~") {
        return Err("missing ZZ firmware file table".into());
    }
    let count = (word(data, 68)? >> 16) as usize;
    if !(1..=4096).contains(&count) {
        return Err("invalid ZZ firmware file count".into());
    }
    let records = range(data, TABLE, RECORD * count)?;
    let mut last_end = TABLE + records.len();
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for record in records.as_chunks::<RECORD>().0 {
        let name = record[12..].split(|&c| c == 0).next().unwrap();
        let path = std::str::from_utf8(name)
            .ok()
            .and_then(|p| p.strip_prefix('/'))
            .filter(|p| valid_path(p))
            .ok_or("invalid ZZ firmware path")?;
        if !seen.insert(path) {
            return Err(format!("duplicate ZZ firmware path: {path}"));
        }
        let offset = word(record, 4)? as usize;
        let size = word(record, 8)? as usize;
        if offset < last_end {
            return Err(format!("overlapping ZZ entry: {path}"));
        }
        let zip = range(data, offset, size)?;
        let crc = word(data, offset + size)?;
        last_end = offset + size + 4;
        if path == AP || path.starts_with(SYSTEM_IMAGE) {
            entries.push(Member { path, zip, crc });
        }
    }
    Ok(entries)
}

impl Member<'_> {
    fn read(&self, budget: &mut usize) -> Result<Vec<u8>, String> {
        let path = self.path;
        let mut zip = ZipArchive::new(Cursor::new(self.zip))
            .map_err(|e| format!("invalid ZIP for {path}: {e}"))?;
        if zip.len() != 1 || zip.offset() != 0 {
            return Err(format!("expected one ZIP member for {path}"));
        }
        let file = zip
            .by_index(0)
            .map_err(|e| format!("cannot open {path}: {e}"))?;
        if Some(file.name()) != path.rsplit('/').next()
            || file.encrypted()
            || !file.is_file()
            || file.is_symlink()
            || file.crc32() != self.crc
            || !matches!(
                file.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            )
        {
            return Err(format!("invalid ZZ ZIP member for {path}"));
        }
        if file.size() > MAX_MEMBER.min(*budget) as u64 {
            return Err(format!("ZZ expansion limit exceeded at {path}"));
        }
        let size = file.size() as usize;
        *budget -= size;
        let mut bytes = Vec::with_capacity(size);
        file.take(size as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("cannot read {path}: {e}"))?;
        if bytes.len() != size {
            return Err(format!("wrong ZIP size for {path}"));
        }
        Ok(bytes)
    }
}

fn resource_id(name: &str) -> u32 {
    name.bytes().fold(0u32, |id, b| {
        id.wrapping_mul(1313).wrapping_add(u32::from(b))
    })
}

// A member ID covers the entire path *within* its group, including subdirectories.
// Ambiguous IDs are deliberately omitted rather than exporting an incorrect path.
type Names<'a> = HashMap<&'a str, HashMap<u32, Option<&'a str>>>;
fn image_names(ap: &[u8]) -> Result<Names<'_>, String> {
    let mut names = Names::new();
    let mut count = 0;
    for string in ap.split(|&b| b == 0) {
        let Some(i) = string.iter().position(|&b| b == b'/') else {
            continue;
        };
        let Ok(path) = std::str::from_utf8(&string[i + 1..]) else {
            continue;
        };
        let Some((group, name)) = path
            .strip_prefix(SYSTEM_IMAGE)
            .and_then(|p| p.split_once('/'))
        else {
            continue;
        };
        if path.len() > 255 || name.contains('%') || !valid_path(path) {
            continue;
        }
        count += 1;
        if count > MAX_IMAGES {
            return Err("too many ZZ image names".into());
        }
        let entry = names
            .entry(group)
            .or_default()
            .entry(resource_id(name))
            .or_insert(Some(path));
        if *entry != Some(path) {
            *entry = None;
        }
    }
    Ok(names)
}

#[derive(Default)]
struct Images {
    bytes: Vec<u8>,
    files: Vec<ResourceFile>,
    dirs: HashSet<String>,
    paths: HashSet<String>,
}

impl Images {
    fn push(&mut self, path: &str, bytes: &[u8]) -> Result<(), String> {
        if self.dirs.contains(path) || !self.paths.insert(path.into()) {
            return Err(format!("duplicate ZZ image path: {path}"));
        }
        for (pos, _) in path.match_indices('/') {
            let dir = &path[..pos];
            if self.paths.contains(dir) {
                return Err(format!("ZZ directory conflicts with file: {dir}"));
            }
            self.dirs.insert(dir.into());
        }
        self.files.push(ResourceFile {
            path: path.into(),
            size: bytes.len(),
            offset: self.bytes.len(),
            image: lvgl::inspect_image_header(&bytes[..bytes.len().min(24)], bytes.len()),
        });
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn group(&mut self, group: &str, data: &[u8], names: &Names<'_>) -> Result<(), String> {
        if !data.starts_with(b"EGMI") || word(data, 4)? != resource_id(group) {
            return Err(format!("invalid EGMI archive for {group}"));
        }
        let count = word(data, 8)? as usize;
        if count > MAX_IMAGES {
            return Err("too many EGMI entries".into());
        }
        let records = range(data, 16, count * 12)?;
        let mut end = 16 + records.len();
        let mut ids = HashSet::new();
        for record in records.as_chunks::<12>().0 {
            let id = word(record, 0)?;
            let offset = word(record, 4)? as usize;
            let size = word(record, 8)? as usize;
            if !ids.insert(id) || offset < end || size < 4 {
                return Err(format!("invalid EGMI member in {group}"));
            }
            let bytes = range(data, offset, size)?;
            end = offset + size;
            if let Some(Some(path)) = names.get(group).and_then(|m| m.get(&id)) {
                self.push(path, bytes)?;
            }
        }
        Ok(())
    }
}

pub(super) fn index(input: &[u8]) -> Result<FirmwareIndex, String> {
    let members = members(input)?;
    let mut budget = MAX_EXPANDED;
    let ap = members
        .iter()
        .find(|m| m.path == AP)
        .ok_or("ZZ firmware has no vela_ap.bin")?
        .read(&mut budget)?;
    let names = image_names(&ap)?;
    // Keep only the addressable image bytes. Drop each expanded archive before
    // opening the next one and discard the original OTA after indexing.
    let mut images = Images::default();
    for member in members.iter().filter(|m| m.path != AP) {
        let data = member.read(&mut budget)?;
        if let Some(group) = member
            .path
            .strip_prefix(SYSTEM_IMAGE)
            .and_then(|s| s.strip_suffix(".res"))
        {
            images.group(group, &data, &names)?;
        } else {
            images.push(member.path, &data)?;
        }
    }
    if images.files.is_empty() {
        return Err("no addressable images in ZZ firmware".into());
    }
    Ok(FirmwareIndex::from_parts(
        FirmwareSource::Resident(images.bytes),
        images.files,
        images.dirs,
    ))
}
