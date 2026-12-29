//! Minimal ZIP writer and reader (deflate via miniz_oxide) for backups and 3MF files. No ZIP64,
//! so a single archive stays below 4 GB, which is far more than a Layra database.

use std::collections::HashMap;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;
/// General purpose flag: file names are UTF-8.
const UTF8: u16 = 1 << 11;

static CRC: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            bit += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// The checksum of what came before (0 = nothing) together with `data`.
fn crc_on(before: u32, data: &[u8]) -> u32 {
    !data.iter().fold(!before, |c, &b| CRC[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8))
}

pub fn crc32(data: &[u8]) -> u32 {
    crc_on(0, data)
}

struct Entry {
    name: String,
    crc: u32,
    method: u16,
    csize: u32,
    size: u32,
    offset: u32,
}

/// Builds an archive in memory or in a file.
pub struct Writer<W = Cursor<Vec<u8>>> {
    out: W,
    entries: Vec<Entry>,
    /// MS-DOS time and date of all entries.
    time: u16,
    date: u16,
}

impl Writer {
    pub fn new(at: chrono::NaiveDateTime) -> Self {
        Self::to(Cursor::default(), at)
    }

    pub fn finish(self) -> Vec<u8> {
        self.close().expect("memory").into_inner()
    }
}

fn io(e: std::io::Error) -> String {
    format!("ZIP: {e}")
}

/// A size or place in the archive.
fn small(n: u64) -> Result<u32, String> {
    u32::try_from(n).map_err(|_| "Zu groß für ZIP (über 4 GB)".into())
}

impl<W: Write + Seek> Writer<W> {
    pub fn to(out: W, at: chrono::NaiveDateTime) -> Self {
        use chrono::{Datelike, Timelike};
        let time = ((at.hour() << 11) | (at.minute() << 5) | (at.second() / 2)) as u16;
        let date = (((at.year().max(1980) - 1980) as u32) << 9 | (at.month() << 5) | at.day()) as u16;
        Self { out, entries: Vec::new(), time, date }
    }

    fn head(&self, e: &Entry) -> Vec<u8> {
        let mut o = Vec::with_capacity(30 + e.name.len());
        o.extend_from_slice(&LOCAL.to_le_bytes());
        o.extend_from_slice(&20u16.to_le_bytes()); // version needed
        o.extend_from_slice(&UTF8.to_le_bytes());
        o.extend_from_slice(&e.method.to_le_bytes());
        o.extend_from_slice(&self.time.to_le_bytes());
        o.extend_from_slice(&self.date.to_le_bytes());
        o.extend_from_slice(&e.crc.to_le_bytes());
        o.extend_from_slice(&e.csize.to_le_bytes());
        o.extend_from_slice(&e.size.to_le_bytes());
        o.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes()); // extra
        o.extend_from_slice(e.name.as_bytes());
        o
    }

    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        let deflated = miniz_oxide::deflate::compress_to_vec(data, 6);
        let (method, body): (u16, &[u8]) = if deflated.len() < data.len() { (8, &deflated) } else { (0, data) };
        let e = Entry {
            name: name.to_string(),
            crc: crc32(data),
            method,
            csize: small(body.len() as u64)?,
            size: small(data.len() as u64)?,
            offset: small(self.out.stream_position().map_err(io)?)?,
        };
        self.out.write_all(&self.head(&e)).map_err(io)?;
        self.out.write_all(body).map_err(io)?;
        self.entries.push(e);
        Ok(())
    }

    /// Adds everything `from` has to give, without ever having all of it in memory.
    pub fn add_from(&mut self, name: &str, mut from: impl Read) -> Result<(), String> {
        use miniz_oxide::deflate::{core::CompressorOxide, stream::deflate};
        use miniz_oxide::{MZFlush, MZStatus};
        let offset = self.out.stream_position().map_err(io)?;
        let mut e = Entry { name: name.to_string(), crc: 0, method: 8, csize: 0, size: 0, offset: small(offset)? };
        self.out.write_all(&self.head(&e)).map_err(io)?;
        let mut packer = Box::new(CompressorOxide::default());
        packer.set_format_and_level(miniz_oxide::DataFormat::Raw, 6);
        let (mut input, mut output) = (vec![0u8; 1 << 17], vec![0u8; 1 << 17]);
        let (mut size, mut csize) = (0u64, 0u64);
        loop {
            let n = match from.read(&mut input) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                r => r.map_err(io)?,
            };
            e.crc = crc_on(e.crc, &input[..n]);
            size += n as u64;
            let (mut rest, flush) = (&input[..n], if n == 0 { MZFlush::Finish } else { MZFlush::None });
            let done = loop {
                let r = deflate(&mut packer, rest, &mut output, flush);
                self.out.write_all(&output[..r.bytes_written]).map_err(io)?;
                csize += r.bytes_written as u64;
                rest = &rest[r.bytes_consumed..];
                match r.status {
                    Ok(MZStatus::StreamEnd) => break true,
                    // everything taken, and nothing waits for more room
                    Ok(_) if n > 0 && rest.is_empty() && r.bytes_written < output.len() => break false,
                    Ok(_) => {}
                    Err(_) if n > 0 && rest.is_empty() => break false,
                    Err(e) => return Err(format!("ZIP: {e:?}")),
                }
            };
            if done {
                break;
            }
        }
        (e.size, e.csize) = (small(size)?, small(csize)?);
        // only now the sizes are known
        self.out.seek(SeekFrom::Start(offset)).map_err(io)?;
        self.out.write_all(&self.head(&e)).map_err(io)?;
        self.out.seek(SeekFrom::End(0)).map_err(io)?;
        self.entries.push(e);
        Ok(())
    }

    /// Writes the list of contents, the archive is complete then.
    pub fn close(mut self) -> Result<W, String> {
        let start = small(self.out.stream_position().map_err(io)?)?;
        let o = &mut Vec::new();
        for e in &self.entries {
            o.extend_from_slice(&CENTRAL.to_le_bytes());
            o.extend_from_slice(&20u16.to_le_bytes()); // made by
            o.extend_from_slice(&20u16.to_le_bytes()); // needed
            o.extend_from_slice(&UTF8.to_le_bytes());
            o.extend_from_slice(&e.method.to_le_bytes());
            o.extend_from_slice(&self.time.to_le_bytes());
            o.extend_from_slice(&self.date.to_le_bytes());
            o.extend_from_slice(&e.crc.to_le_bytes());
            o.extend_from_slice(&e.csize.to_le_bytes());
            o.extend_from_slice(&e.size.to_le_bytes());
            o.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            o.extend_from_slice(&[0; 8]); // extra, comment, disk, internal attributes
            o.extend_from_slice(&0u32.to_le_bytes()); // external attributes
            o.extend_from_slice(&e.offset.to_le_bytes());
            o.extend_from_slice(e.name.as_bytes());
        }
        let size = o.len() as u32;
        let n = u16::try_from(self.entries.len()).map_err(|_| "Zu viele Dateien für ZIP")?;
        o.extend_from_slice(&END.to_le_bytes());
        o.extend_from_slice(&[0; 4]); // disk numbers
        o.extend_from_slice(&n.to_le_bytes());
        o.extend_from_slice(&n.to_le_bytes());
        o.extend_from_slice(&size.to_le_bytes());
        o.extend_from_slice(&start.to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes()); // comment
        self.out.write_all(o).map_err(io)?;
        self.out.flush().map_err(io)?;
        Ok(self.out)
    }
}

fn u16_at(b: &[u8], i: usize) -> Result<u16, String> {
    b.get(i..i + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or_else(|| "ZIP-Datei ist beschädigt".to_string())
}

fn u32_at(b: &[u8], i: usize) -> Result<u32, String> {
    b.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or_else(|| "ZIP-Datei ist beschädigt".to_string())
}

/// Names of all files in the archive.
pub fn names(zip: &[u8]) -> Result<Vec<String>, String> {
    Ok(central(zip)?.into_iter().map(|e| e.name).collect())
}

fn central(zip: &[u8]) -> Result<Vec<Entry>, String> {
    let bad = || "Keine gültige ZIP-Datei".to_string();
    if zip.len() < 22 {
        return Err(bad());
    }
    let lowest = zip.len().saturating_sub(22 + 65535);
    let end = (lowest..=zip.len() - 22).rev().find(|&i| u32_at(zip, i).ok() == Some(END)).ok_or_else(bad)?;
    entries(zip, u32_at(zip, end + 16)? as usize, u16_at(zip, end + 10)? as usize)
}

/// The list of contents: `n` files, from byte `p` on.
fn entries(list: &[u8], mut p: usize, n: usize) -> Result<Vec<Entry>, String> {
    let bad = || "Keine gültige ZIP-Datei".to_string();
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        if u32_at(list, p)? != CENTRAL {
            return Err(bad());
        }
        let name_len = u16_at(list, p + 28)? as usize;
        let extra = u16_at(list, p + 30)? as usize;
        let comment = u16_at(list, p + 32)? as usize;
        let name = list.get(p + 46..p + 46 + name_len).ok_or_else(bad)?;
        out.push(Entry {
            name: String::from_utf8_lossy(name).into_owned(),
            method: u16_at(list, p + 10)?,
            crc: u32_at(list, p + 16)?,
            csize: u32_at(list, p + 20)?,
            size: u32_at(list, p + 24)?,
            offset: u32_at(list, p + 42)?,
        });
        p += 46 + name_len + extra + comment;
    }
    Ok(out)
}

/// Unpacks one file of an archive without ever having all of it in memory. False if the archive has
/// no such file.
pub fn unpack(mut zip: impl Read + Seek, name: &str, mut to: impl Write) -> Result<bool, String> {
    use miniz_oxide::inflate::stream::{inflate, InflateState};
    use miniz_oxide::{DataFormat, MZFlush, MZStatus};
    let not_one = |_| "Keine gültige ZIP-Datei".to_string();
    let len = zip.seek(SeekFrom::End(0)).map_err(io)?;
    let tail_at = len.saturating_sub(22 + 65535);
    let mut tail = Vec::new();
    zip.seek(SeekFrom::Start(tail_at)).map_err(io)?;
    zip.read_to_end(&mut tail).map_err(io)?;
    let end = (0..tail.len().saturating_sub(21)).rev().find(|&i| u32_at(&tail, i) == Ok(END)).ok_or(()).map_err(not_one)?;
    let start = u32_at(&tail, end + 16)? as u64;
    let mut list = vec![0; (tail_at + end as u64).checked_sub(start).ok_or(()).map_err(not_one)? as usize];
    zip.seek(SeekFrom::Start(start)).map_err(io)?;
    zip.read_exact(&mut list).map_err(io)?;
    let Some(e) = entries(&list, 0, u16_at(&tail, end + 10)? as usize)?.into_iter().find(|e| e.name == name) else { return Ok(false) };

    let bad = || format!("{name} im ZIP ist beschädigt");
    let mut head = [0; 30];
    zip.seek(SeekFrom::Start(e.offset.into())).map_err(io)?;
    zip.read_exact(&mut head).map_err(|_| bad())?;
    if u32_at(&head, 0)? != LOCAL {
        return Err(bad());
    }
    zip.seek_relative(u16_at(&head, 26)? as i64 + u16_at(&head, 28)? as i64).map_err(io)?;
    let mut packed = zip.take(e.csize.into());
    let (mut crc, mut size) = (0, 0u64);
    let mut keep = |data: &[u8]| {
        crc = crc_on(crc, data);
        size += data.len() as u64;
        if size > e.size.into() { Err(bad()) } else { to.write_all(data).map_err(io) }
    };
    let (mut input, mut output) = (vec![0u8; 1 << 17], vec![0u8; 1 << 17]);
    match e.method {
        0 => loop {
            let n = packed.read(&mut input).map_err(io)?;
            if n == 0 {
                break;
            }
            keep(&input[..n])?;
        },
        8 => {
            let mut state = InflateState::new_boxed(DataFormat::Raw);
            // what of the input is not unpacked yet
            let mut rest = 0..0;
            loop {
                if rest.is_empty() {
                    rest = 0..packed.read(&mut input).map_err(io)?;
                }
                let r = inflate(&mut state, &input[rest.clone()], &mut output, MZFlush::None);
                rest.start += r.bytes_consumed;
                keep(&output[..r.bytes_written])?;
                match r.status {
                    Ok(MZStatus::StreamEnd) => break,
                    Ok(_) if r.bytes_consumed + r.bytes_written > 0 => {}
                    _ => return Err(bad()),
                }
            }
        }
        m => return Err(format!("{name}: ZIP-Komprimierung {m} wird nicht unterstützt")),
    }
    if size != u64::from(e.size) || crc != e.crc {
        return Err(bad());
    }
    to.flush().map_err(io)?;
    Ok(true)
}

/// Content of one file, `None` if the archive has no such file.
#[cfg(test)]
pub fn read(zip: &[u8], name: &str) -> Result<Option<Vec<u8>>, String> {
    central(zip)?.into_iter().find(|e| e.name == name).map(|e| extract(zip, &e)).transpose()
}

fn extract(zip: &[u8], e: &Entry) -> Result<Vec<u8>, String> {
    let bad = || format!("{} im ZIP ist beschädigt", e.name);
    let h = e.offset as usize;
    if u32_at(zip, h)? != LOCAL {
        return Err(bad());
    }
    let start = h + 30 + u16_at(zip, h + 26)? as usize + u16_at(zip, h + 28)? as usize;
    let body = zip.get(start..start + e.csize as usize).ok_or_else(bad)?;
    let data = match e.method {
        0 => body.to_vec(),
        8 => miniz_oxide::inflate::decompress_to_vec_with_limit(body, e.size as usize).map_err(|_| bad())?,
        m => return Err(format!("{}: ZIP-Komprimierung {m} wird nicht unterstützt", e.name)),
    };
    if data.len() != e.size as usize || crc32(&data) != e.crc {
        return Err(bad());
    }
    Ok(data)
}

/// Reader for archives from customers. A ZIP of one megabyte can unpack to gigabytes and many
/// names can point to the same data, so everything read together has a limit. Names are found
/// without regard to case and a leading slash, as in 3MF packages.
pub struct Reader<'a> {
    zip: &'a [u8],
    entries: HashMap<String, Entry>,
    left: usize,
}

impl<'a> Reader<'a> {
    pub fn new(zip: &'a [u8], limit: usize) -> Result<Self, String> {
        let mut entries = HashMap::new();
        for e in central(zip)? {
            entries.entry(Self::key(&e.name)).or_insert(e);
        }
        Ok(Self { zip, entries, left: limit })
    }

    fn key(name: &str) -> String {
        name.trim_start_matches('/').to_lowercase()
    }

    /// Content of one file of at most `max` bytes, `None` if the archive has no such file.
    pub fn read(&mut self, name: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
        let Some(e) = self.entries.get(&Self::key(name)) else { return Ok(None) };
        if e.size as usize > max.min(self.left) {
            return Err(format!("{} ist entpackt zu groß", e.name));
        }
        self.left -= e.size as usize;
        extract(self.zip, e).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let at = chrono::NaiveDate::from_ymd_opt(2026, 12, 8).unwrap().and_hms_opt(6, 45, 10).unwrap();
        let mut w = Writer::new(at);
        let big = "Rechnung ".repeat(5000);
        w.add("layra.db", big.as_bytes()).unwrap();
        w.add("rechnungen/2026/Rechnung-PL-2026-0001.pdf", b"%PDF-1.4 x").unwrap();
        let z = w.finish();
        assert!(z.len() < big.len());
        assert_eq!(names(&z).unwrap(), ["layra.db", "rechnungen/2026/Rechnung-PL-2026-0001.pdf"]);
        assert_eq!(read(&z, "layra.db").unwrap().unwrap(), big.as_bytes());
        assert_eq!(read(&z, "rechnungen/2026/Rechnung-PL-2026-0001.pdf").unwrap().unwrap(), b"%PDF-1.4 x");
        assert_eq!(read(&z, "fehlt").unwrap(), None);
        let piecewise = |z: &[u8], name: &str| {
            let mut out = Vec::new();
            unpack(Cursor::new(z), name, &mut out).map(|there| there.then_some(out))
        };
        assert_eq!(piecewise(&z, "layra.db").unwrap().unwrap(), big.as_bytes());
        assert_eq!(piecewise(&z, "rechnungen/2026/Rechnung-PL-2026-0001.pdf").unwrap().unwrap(), b"%PDF-1.4 x", "not packed");
        assert_eq!(piecewise(&z, "fehlt").unwrap(), None);
        for no_zip in [&b""[..], b"kein zip", &[0; 40], &z[..z.len() - 1], &z[100..]] {
            assert!(piecewise(no_zip, "layra.db").is_err());
        }
        let mut broken = z.clone();
        broken[40] ^= 0xff;
        assert!(read(&broken, "layra.db").is_err() && piecewise(&broken, "layra.db").is_err());
        assert!(names(b"kein zip").is_err());

        // limited reader: one file, all files together, and a wrong size in the directory
        let mut r = Reader::new(&z, big.len() + 5).unwrap();
        assert!(r.read("layra.db", 100).is_err(), "larger than allowed for one file");
        assert_eq!(r.read("/Layra.DB", usize::MAX).unwrap().unwrap(), big.as_bytes());
        assert!(r.read("layra.db", usize::MAX).is_err(), "nothing left for a second time");
        assert_eq!(r.read("fehlt", usize::MAX).unwrap(), None);
        let dir = z.windows(4).position(|w| w == CENTRAL.to_le_bytes()).unwrap();
        let mut lie = z.clone();
        lie[dir + 24..dir + 28].copy_from_slice(&10u32.to_le_bytes());
        assert!(Reader::new(&lie, 1000).unwrap().read("layra.db", 1000).is_err());
        // written piece by piece: well and badly compressible, longer than the buffers, and empty
        let mut seed = 7u32;
        let noise: Vec<u8> = (0..700_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        let long: Vec<u8> = [&noise[..], big.as_bytes(), &vec![0; 900_000], &noise[..200_000]].concat();
        let mut w = Writer::new(at);
        w.add("vorher", b"x").unwrap();
        w.add_from("lang", &long[..]).unwrap();
        w.add_from("leer", std::io::empty()).unwrap();
        w.add("nachher", big.as_bytes()).unwrap();
        let z = w.finish();
        assert!(z.len() < 1_000_000, "{}", z.len());
        for (name, want) in [("vorher", &b"x"[..]), ("lang", &long), ("leer", b""), ("nachher", big.as_bytes())] {
            assert!(read(&z, name).unwrap().unwrap() == want, "{name}");
            assert!(piecewise(&z, name).unwrap().unwrap() == want, "{name}");
        }
        // Python's / Info-ZIP's unzip can read it as well
        if let Ok(p) = std::env::var("LAYRA_SAMPLE_ZIP") {
            std::fs::write(p, &z).unwrap();
        }
    }
}
