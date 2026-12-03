//! The Windows editions inside an ISO, read without mounting it.
//!
//! Mounting an ISO needs administrator rights on Windows Server, and the
//! Studio wants the list before the user approves anything. Windows media
//! keeps its files in a UDF file system (its ISO 9660 side holds only a
//! readme), so this follows UDF from the anchor to `sources\install.wim` (or
//! `install.esd`) and reads the WIM's XML image list from its end. A few
//! sectors and the XML are read; nothing is written.
//!
//! The ISO is untrusted input: every offset is bounds-checked and the sizes
//! read are capped.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

const SECTOR: u64 = 2048;
/// The UDF anchor volume descriptor pointer is always at sector 256.
const ANCHOR: u64 = 256;
const MAX_DIR: u64 = 1 << 20;
const MAX_XML: u64 = 16 << 20;
/// WIM `ARCH` values.
const ARCH_X64: u32 = 9;

/// One image in the media's install image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edition {
    /// The image's index in the WIM.
    pub index: u32,
    /// Its name, such as `Windows 11 Enterprise`: what the build selects by.
    pub name: String,
    /// Such as `Enterprise` or `ProfessionalN`.
    pub edition_id: String,
    pub x64: bool,
}

/// The editions in a Windows ISO, in the order the media lists them.
pub fn editions(iso: &Path) -> Result<Vec<Edition>> {
    let mut f = File::open(iso).with_context(|| format!("opening {}", iso.display()))?;
    editions_from(&mut f).with_context(|| format!("reading the editions in {}", iso.display()))
}

pub fn editions_from<R: Read + Seek>(r: &mut R) -> Result<Vec<Edition>> {
    let udf = Udf::open(r)?;
    let root = udf.root()?;
    let sources = udf.find(&root, "sources")?.context("the media has no 'sources' folder")?;
    let sources = udf.entry(sources)?;
    let install = match udf.find(&sources, "install.wim")? {
        Some(lb) => lb,
        None => udf.find(&sources, "install.esd")?.context("the media has no sources\\install.wim or install.esd")?,
    };
    let install = udf.entry(install)?;
    let header = udf.read(&install, 0, 208)?;
    ensure!(header.starts_with(b"MSWIM\0\0\0"), "sources\\install.wim is not a WIM file");
    let size = le64(&header, 0x48)? & 0x00FF_FFFF_FFFF_FFFF;
    let offset = le64(&header, 0x50)?;
    ensure!(size > 0 && size <= MAX_XML, "the install image's list of editions is missing or too large");
    let xml = udf.read(&install, offset, size)?;
    let units: Vec<u16> = xml.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
    let text = String::from_utf16_lossy(&units);
    let found = parse_images(text.trim_start_matches('\u{FEFF}'));
    ensure!(!found.is_empty(), "the install image lists no editions");
    Ok(found)
}

/// The `<IMAGE>` entries of a WIM's XML.
fn parse_images(xml: &str) -> Vec<Edition> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<IMAGE ") {
        let after = &rest[start..];
        let Some(end) = after.find("</IMAGE>") else { break };
        let block = &after[..end];
        rest = &after[end..];
        let open = &block[..block.find('>').unwrap_or(block.len())];
        let index = open.split("INDEX=\"").nth(1).and_then(|s| s.split('"').next()).and_then(|s| s.parse().ok()).unwrap_or(0);
        let Some(name) = element(block, "NAME").filter(|n| !n.is_empty()) else { continue };
        out.push(Edition {
            index,
            name,
            edition_id: element(block, "EDITIONID").unwrap_or_default(),
            x64: element(block, "ARCH").and_then(|a| a.parse().ok()) == Some(ARCH_X64),
        });
    }
    out
}

fn element(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = block.find(&open)? + open.len();
    let len = block[start..].find(&format!("</{tag}>"))?;
    let text = block[start..start + len].trim();
    Some(text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&"))
}

/// A file's data: its recorded extents as (logical block, length).
struct Entry {
    len: u64,
    extents: Vec<(u32, u64)>,
    /// Data kept inside the file entry itself.
    inline: Option<Vec<u8>>,
}

struct Udf<'a, R> {
    r: std::cell::RefCell<&'a mut R>,
    /// The partition's first sector; logical blocks count from it.
    partition: u64,
    root: u32,
}

impl<'a, R: Read + Seek> Udf<'a, R> {
    fn open(r: &'a mut R) -> Result<Self> {
        let mut udf = Self { r: std::cell::RefCell::new(r), partition: 0, root: 0 };
        let anchor = udf.sector(ANCHOR, 1)?;
        ensure!(le16(&anchor, 0)? == 2, "it has no UDF file system, so it is not Windows media");
        let (vds_len, vds_at) = (le32(&anchor, 16)? as u64, le32(&anchor, 20)? as u64);
        let (mut partition, mut fsd) = (None, None);
        for i in 0..(vds_len / SECTOR).min(64) {
            let d = udf.sector(vds_at + i, 1)?;
            match le16(&d, 0)? {
                5 => partition = Some(le32(&d, 188)? as u64),
                6 => fsd = Some(le32(&d, 252)?),
                8 => break,
                _ => {}
            }
        }
        let (Some(partition), Some(fsd)) = (partition, fsd) else { bail!("its UDF volume has no partition or file set") };
        udf.partition = partition;
        let fsd = udf.block(fsd, 1)?;
        ensure!(le16(&fsd, 0)? == 256, "its UDF file set descriptor is missing");
        udf.root = le32(&fsd, 404)?;
        Ok(udf)
    }

    fn sector(&self, n: u64, count: u64) -> Result<Vec<u8>> {
        self.read_raw(n.checked_mul(SECTOR).context("offset out of range")?, count * SECTOR)
    }

    fn block(&self, lb: u32, count: u64) -> Result<Vec<u8>> {
        self.sector(self.partition + lb as u64, count)
    }

    fn read_raw(&self, pos: u64, len: u64) -> Result<Vec<u8>> {
        let mut r = self.r.borrow_mut();
        r.seek(SeekFrom::Start(pos))?;
        let mut buf = vec![0; len as usize];
        r.read_exact(&mut buf).context("the media ends early")?;
        Ok(buf)
    }

    fn root(&self) -> Result<Entry> {
        self.entry(self.root)
    }

    /// The file entry at a logical block.
    fn entry(&self, lb: u32) -> Result<Entry> {
        let fe = self.block(lb, 1)?;
        let (len, l_ea, l_ad, base) = match le16(&fe, 0)? {
            261 => (le64(&fe, 56)?, le32(&fe, 168)?, le32(&fe, 172)?, 176),
            266 => (le64(&fe, 56)?, le32(&fe, 208)?, le32(&fe, 212)?, 216),
            t => bail!("unexpected UDF descriptor {t} where a file entry belongs"),
        };
        let start = base + l_ea as usize;
        let ads = fe.get(start..start + l_ad as usize).context("a UDF file entry is malformed")?;
        let flags = le16(&fe, 34)? & 7;
        let mut extents = Vec::new();
        let step = match flags {
            0 => 8,
            1 => 16,
            3 => return Ok(Entry { len, extents, inline: Some(ads.iter().copied().take(len as usize).collect()) }),
            _ => bail!("a UDF file uses an allocation type this reader does not support"),
        };
        for ad in ads.chunks_exact(step) {
            let raw = le32(ad, 0)?;
            let (kind, length) = (raw >> 30, (raw & 0x3FFF_FFFF) as u64);
            if length == 0 {
                break;
            }
            ensure!(kind == 0, "a UDF file has unrecorded or continued extents, which this reader does not support");
            extents.push((le32(ad, 4)?, length));
        }
        Ok(Entry { len, extents, inline: None })
    }

    /// `len` bytes of a file from `offset`, across its extents.
    fn read(&self, e: &Entry, offset: u64, len: u64) -> Result<Vec<u8>> {
        ensure!(offset.checked_add(len).is_some_and(|end| end <= e.len), "a read runs past the end of a file on the media");
        if let Some(data) = &e.inline {
            return Ok(data.get(offset as usize..(offset + len) as usize).context("a file on the media is shorter than it says")?.to_vec());
        }
        let mut out = Vec::with_capacity(len as usize);
        let mut skip = offset;
        for &(lb, length) in &e.extents {
            if out.len() as u64 == len {
                break;
            }
            if skip >= length {
                skip -= length;
                continue;
            }
            let take = (length - skip).min(len - out.len() as u64);
            let pos = (self.partition + lb as u64) * SECTOR + skip;
            out.extend(self.read_raw(pos, take)?);
            skip = 0;
        }
        ensure!(out.len() as u64 == len, "a file on the media is shorter than it says");
        Ok(out)
    }

    /// The logical block of the entry named `name` (any case) in a directory.
    fn find(&self, dir: &Entry, name: &str) -> Result<Option<u32>> {
        ensure!(dir.len <= MAX_DIR, "a folder on the media is too large");
        let data = self.read(dir, 0, dir.len)?;
        let mut i = 0;
        while i + 38 <= data.len() {
            if le16(&data, i)? != 257 {
                break;
            }
            let chars = data[i + 18];
            let l_fi = data[i + 19] as usize;
            let icb = le32(&data, i + 24)?;
            let l_iu = le16(&data, i + 36)? as usize;
            let raw = data.get(i + 38 + l_iu..i + 38 + l_iu + l_fi).context("a folder on the media is malformed")?;
            // Skip the parent entry and deleted entries.
            if chars & 0x0C == 0 && dstring(raw).eq_ignore_ascii_case(name) {
                return Ok(Some(icb));
            }
            i += (38 + l_iu + l_fi + 3) & !3;
        }
        Ok(None)
    }
}

/// A UDF name: compression 8 is one byte a character, 16 is UTF-16 big-endian.
fn dstring(raw: &[u8]) -> String {
    match raw.split_first() {
        Some((8, rest)) => rest.iter().map(|&b| b as char).collect(),
        Some((16, rest)) => String::from_utf16_lossy(&rest.as_chunks::<2>().0.iter().map(|&c| u16::from_be_bytes(c)).collect::<Vec<_>>()),
        _ => String::new(),
    }
}

fn le16(b: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(b.get(at..at + 2).context("a UDF structure is truncated")?.try_into()?))
}
fn le32(b: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(b.get(at..at + 4).context("a UDF structure is truncated")?.try_into()?))
}
fn le64(b: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(b.get(at..at + 8).context("a UDF structure is truncated")?.try_into()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const PART: u64 = 300;

    fn put16(img: &mut [u8], at: u64, v: u16) {
        img[at as usize..at as usize + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put32(img: &mut [u8], at: u64, v: u32) {
        img[at as usize..at as usize + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put64(img: &mut [u8], at: u64, v: u64) {
        img[at as usize..at as usize + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn lb(n: u64) -> u64 {
        (PART + n) * SECTOR
    }

    /// A file entry at `at` with short allocation descriptors.
    fn file_entry(img: &mut [u8], at: u64, len: u64, extents: &[(u32, u32)]) {
        put16(img, at, 261);
        put64(img, at + 56, len);
        put32(img, at + 168, 0);
        put32(img, at + 172, (extents.len() * 8) as u32);
        for (i, &(block, length)) in extents.iter().enumerate() {
            put32(img, at + 176 + i as u64 * 8, length);
            put32(img, at + 180 + i as u64 * 8, block);
        }
    }

    /// A folder's identifier descriptors, one per (name, entry block).
    fn folder(img: &mut [u8], at: u64, names: &[(&str, u32)]) -> u64 {
        let mut i = at;
        // The parent entry comes first and has no name.
        put16(img, i, 257);
        img[(i + 18) as usize] = 0x0A;
        i += 40;
        for &(name, icb) in names {
            put16(img, i, 257);
            img[(i + 19) as usize] = (name.len() + 1) as u8;
            put32(img, i + 24, icb);
            img[(i + 38) as usize] = 8;
            img[(i + 39) as usize..(i + 39) as usize + name.len()].copy_from_slice(name.as_bytes());
            i += (38 + name.len() as u64 + 1 + 3) & !3;
        }
        i - at
    }

    /// A tiny UDF image holding sources\install.wim, its data split over two
    /// extents with a gap between them so offsets must follow the extents.
    fn image(xml: &str, file: &str) -> Vec<u8> {
        let mut img = vec![0u8; ((PART + 20) * SECTOR) as usize];
        put16(&mut img, ANCHOR * SECTOR, 2);
        put32(&mut img, ANCHOR * SECTOR + 16, (3 * SECTOR) as u32);
        put32(&mut img, ANCHOR * SECTOR + 20, 257);
        put16(&mut img, 257 * SECTOR, 5);
        put32(&mut img, 257 * SECTOR + 188, PART as u32);
        put16(&mut img, 258 * SECTOR, 6);
        put32(&mut img, 258 * SECTOR + 252, 0);
        put16(&mut img, 259 * SECTOR, 8);
        put16(&mut img, lb(0), 256);
        put32(&mut img, lb(0) + 404, 1);
        let root_len = folder(&mut img, lb(2), &[("README.TXT", 9), ("sources", 3)]);
        file_entry(&mut img, lb(1), root_len, &[(2, root_len as u32)]);
        let src_len = folder(&mut img, lb(4), &[("boot.wim", 9), (file, 5)]);
        file_entry(&mut img, lb(3), src_len, &[(4, src_len as u32)]);

        let mut wim = vec![0u8; 208];
        wim[..8].copy_from_slice(b"MSWIM\0\0\0");
        let utf16: Vec<u8> = "\u{FEFF}".chars().chain(xml.chars()).collect::<String>().encode_utf16().flat_map(u16::to_le_bytes).collect();
        let xml_at = 3000u64;
        put64(&mut wim, 0x48, utf16.len() as u64);
        put64(&mut wim, 0x50, xml_at);
        wim.resize(xml_at as usize, 0xAA);
        wim.extend(&utf16);
        // First extent: one block at lb 6; the rest from lb 10.
        let first = SECTOR as usize;
        img[lb(6) as usize..lb(6) as usize + first].copy_from_slice(&wim[..first]);
        let rest = &wim[first..];
        img[lb(10) as usize..lb(10) as usize + rest.len()].copy_from_slice(rest);
        file_entry(&mut img, lb(5), wim.len() as u64, &[(6, first as u32), (10, rest.len() as u32)]);
        img
    }

    const XML: &str = r#"<WIM><TOTALBYTES>1</TOTALBYTES>
        <IMAGE INDEX="1"><WINDOWS><ARCH>9</ARCH><EDITIONID>Education</EDITIONID></WINDOWS><NAME>Windows 11 Education</NAME></IMAGE>
        <IMAGE INDEX="3"><WINDOWS><ARCH>9</ARCH><EDITIONID>Enterprise</EDITIONID></WINDOWS><NAME>Windows 11 Enterprise</NAME></IMAGE>
        <IMAGE INDEX="4"><WINDOWS><ARCH>12</ARCH><EDITIONID>Professional</EDITIONID></WINDOWS><NAME>Windows 11 Pro &amp; More</NAME></IMAGE>
        </WIM>"#;

    #[test]
    fn reads_the_editions_across_extents() {
        let found = editions_from(&mut Cursor::new(image(XML, "INSTALL.WIM"))).unwrap();
        let names: Vec<_> = found.iter().map(|e| (e.index, e.name.as_str(), e.edition_id.as_str(), e.x64)).collect();
        assert_eq!(
            names,
            [(1, "Windows 11 Education", "Education", true), (3, "Windows 11 Enterprise", "Enterprise", true), (4, "Windows 11 Pro & More", "Professional", false)]
        );
    }

    #[test]
    fn reads_an_esd_too() {
        assert_eq!(editions_from(&mut Cursor::new(image(XML, "install.esd"))).unwrap().len(), 3);
    }

    #[test]
    fn refuses_what_is_not_windows_media() {
        let none = editions_from(&mut Cursor::new(vec![0u8; 300 * SECTOR as usize])).unwrap_err();
        assert!(format!("{none:#}").contains("no UDF file system"), "{none:#}");
        let short = editions_from(&mut Cursor::new(vec![0u8; 10])).unwrap_err();
        assert!(format!("{short:#}").contains("ends early"), "{short:#}");
        let other = editions_from(&mut Cursor::new(image(XML, "other.wim"))).unwrap_err();
        assert!(format!("{other:#}").contains("no sources\\install.wim"), "{other:#}");
        let mut not_wim = image(XML, "install.wim");
        not_wim[lb(6) as usize] = b'X';
        assert!(format!("{:#}", editions_from(&mut Cursor::new(not_wim)).unwrap_err()).contains("not a WIM"));
        let empty = editions_from(&mut Cursor::new(image("<WIM></WIM>", "install.wim"))).unwrap_err();
        assert!(format!("{empty:#}").contains("lists no editions"), "{empty:#}");
    }

    #[test]
    fn corrupt_offsets_are_errors_not_panics() {
        let mut img = image(XML, "install.wim");
        // The XML's size claims more than the file holds.
        let header = lb(6);
        put64(&mut img, header + 0x48, 1 << 20);
        assert!(editions_from(&mut Cursor::new(img.clone())).is_err());
        // The allocation descriptors run past the file entry.
        put32(&mut img, lb(5) + 172, 4000);
        assert!(editions_from(&mut Cursor::new(img)).is_err());
    }

    /// Reads a real ISO: `YDS_TEST_ISO=C:\path\to\win11.iso cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn reads_a_real_iso() {
        let Some(iso) = std::env::var_os("YDS_TEST_ISO") else { return };
        let found = editions(Path::new(&iso)).unwrap();
        for e in &found {
            println!("{} {} ({}) x64={}", e.index, e.name, e.edition_id, e.x64);
        }
        assert!(!found.is_empty());
    }
}
