//! The pages of a database as they are after its last commit, whether they are in the file or still in its log.

use crate::io::right_pages;
use std::collections::HashMap;
use std::io;

/// Where the bytes of a database come from.
pub(crate) trait Source {
    fn length(&self) -> io::Result<u64>;

    /// Reads from `pos` on until the buffer is full or the file ends.
    fn read(&self, pos: u64, buffer: &mut [u8]) -> io::Result<usize>;

    /// The same for the log, which can be missing.
    fn read_log(&self, pos: u64, buffer: &mut [u8]) -> io::Result<usize>;
}

/// An image in memory.
impl Source for &[u8] {
    fn length(&self) -> io::Result<u64> {
        Ok(self.len() as u64)
    }

    fn read(&self, pos: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let from = usize::try_from(pos).ok().and_then(|pos| self.get(pos..));
        let mut from = from.unwrap_or_default();
        io::Read::read(&mut from, buffer)
    }

    fn read_log(&self, _pos: u64, _buffer: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

/// The big-endian number of `N` bytes at `at`.
pub(crate) fn number<const N: usize>(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(N)?)?;
    Some(
        bytes
            .iter()
            .fold(0, |number, byte| number << 8 | u32::from(*byte)),
    )
}

pub(crate) struct Image<'a> {
    source: &'a dyn Source,
    length: u64,
    /// The pages of which the log has a newer state, and where it is.
    log: HashMap<u32, u64>,
    pub(crate) page_size: usize,
    /// The bytes of a page without those that are reserved at its end.
    pub(crate) usable: usize,
    pub(crate) pages: u32,
    /// The first hundred bytes.
    pub(crate) head: [u8; 100],
}

impl<'a> Image<'a> {
    /// `None`: the file is empty.
    ///
    /// # Errors
    ///
    /// When it is not a database, or cannot be read.
    pub(crate) fn of(source: &'a dyn Source) -> Result<Option<Self>, String> {
        let failed = |error: io::Error| error.to_string();
        let length = source.length().map_err(failed)?;
        let mut head = [0; 100];
        let there = source.read(0, &mut head).map_err(failed)?;
        if there == 0 {
            return Ok(None);
        }
        if there < head.len() || !head.starts_with(b"SQLite format 3\0") {
            return Err("file is not a database".to_owned());
        }
        let log = committed(source).map_err(failed)?;
        let (log, size_in_log, pages) = match log {
            Some(Log {
                places,
                page_size,
                pages,
            }) => (places, Some(page_size), Some(pages)),
            None => (HashMap::new(), None, None),
        };
        if let Some(at) = log.get(&1) {
            source.read_log(*at, &mut head).map_err(failed)?;
        }
        let page_size = match number::<2>(&head, 16) {
            Some(1) => 65_536,
            size => size.unwrap_or_default() as usize,
        };
        let reserved = usize::from(head[20]);
        if !(512..=65_536).contains(&page_size)
            || !page_size.is_power_of_two()
            || page_size - reserved < 480
        {
            return Err(format!("the head of the file is damaged: a page size of {page_size}, {reserved} of it reserved"));
        }
        if size_in_log.is_some_and(|size| size != page_size) {
            return Err("the pages in the log have another size than those in the file".to_owned());
        }
        let in_head = || right_pages(&head, length).or(number::<4>(&head, 28));
        Ok(Some(Self {
            source,
            length,
            log,
            page_size,
            usable: page_size - reserved,
            pages: pages.or_else(in_head).unwrap_or_default(),
            head,
        }))
    }

    pub(crate) fn page(&self, page: u32) -> Result<Vec<u8>, String> {
        if page == 0 || page > self.pages {
            return Err(format!(
                "it goes on at page {page}, and the file has {} pages",
                self.pages
            ));
        }
        let mut bytes = vec![0; self.page_size];
        let read = match self.place(page) {
            (true, at) => self.source.read_log(at, &mut bytes),
            (false, at) => self.source.read(at, &mut bytes),
        };
        match read {
            Ok(length) if length == bytes.len() => Ok(bytes),
            Ok(_) => Err(format!("page {page} is missing: the file is too short")),
            Err(error) => Err(format!("page {page} cannot be read: {error}")),
        }
    }

    /// Where a page begins: in the log (`true`), if that has a newer state of it, or in the file.
    pub(crate) fn place(&self, page: u32) -> (bool, u64) {
        match self.log.get(&page) {
            Some(at) => (true, *at),
            None => (
                false,
                u64::from(page.saturating_sub(1)) * self.page_size as u64,
            ),
        }
    }

    /// The pages that are neither in the file nor in the log, though they belong to the database.
    pub(crate) fn missing(&self) -> usize {
        let in_file = (self.length / self.page_size as u64).min(u64::from(self.pages)) as u32;
        (in_file + 1..=self.pages)
            .filter(|page| !self.log.contains_key(page))
            .count()
    }

    /// Every page of the database is in the log.
    pub(crate) fn is_all_in_log(&self) -> bool {
        (1..=self.pages).all(|page| self.log.contains_key(&page))
    }

    /// A number in the head.
    pub(crate) fn field(&self, at: usize) -> u32 {
        number::<4>(&self.head, at).unwrap_or_default()
    }

    /// The page with the bytes that programs lock. It is never used.
    pub(crate) fn locked_page(&self) -> u32 {
        (0x4000_0000 / self.page_size) as u32 + 1
    }
}

/// What a log holds up to its last commit.
struct Log {
    places: HashMap<u32, u64>,
    page_size: usize,
    pages: u32,
}

/// Reads the log by SQLite's rule: it counts up to the first frame whose checksum does not follow from all before it, and of
/// that up to the last commit.
fn committed(source: &dyn Source) -> io::Result<Option<Log>> {
    let mut head = [0; 32];
    if source.read_log(0, &mut head)? < head.len() {
        return Ok(None);
    }
    let field = |at| number::<4>(&head, at).unwrap_or_default();
    let big = match field(0) {
        0x377f_0682 => false,
        0x377f_0683 => true,
        _ => return Ok(None),
    };
    let page_size = field(8) as usize;
    let mut sum = checksum(big, &head[..24], (0, 0));
    let right = sum == (field(24), field(28)) && field(4) == 3_007_000;
    if !right || !(512..=65_536).contains(&page_size) || !page_size.is_power_of_two() {
        return Ok(None);
    }
    let frame = 24 + page_size;
    let mut buffer = vec![0; frame * (1usize << 20).div_ceil(frame)];
    let mut log = Log {
        places: HashMap::new(),
        page_size,
        pages: 0,
    };
    let mut open = Vec::new();
    let mut pos = head.len() as u64;
    'log: loop {
        let length = source.read_log(pos, &mut buffer)?;
        for frame in buffer[..length].chunks_exact(frame) {
            let field = |at| number::<4>(frame, at).unwrap_or_default();
            sum = checksum(big, &frame[24..], checksum(big, &frame[..8], sum));
            let (page, pages) = (field(0), field(4));
            if frame[8..16] != head[16..24] || sum != (field(16), field(20)) || page == 0 {
                break 'log;
            }
            open.push((page, pos + 24));
            if pages != 0 {
                log.places.extend(open.drain(..));
                log.pages = pages;
            }
            pos += frame.len() as u64;
        }
        if length < buffer.len() {
            break;
        }
    }
    Ok((log.pages != 0).then_some(log))
}

fn checksum(big: bool, bytes: &[u8], before: (u32, u32)) -> (u32, u32) {
    let word = |bytes: &[u8]| match big {
        true => u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        false => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
    };
    bytes.chunks_exact(8).fold(before, |(a, b), pair| {
        let a = a.wrapping_add(word(&pair[..4])).wrapping_add(b);
        let b = b.wrapping_add(word(&pair[4..])).wrapping_add(a);
        (a, b)
    })
}

/// A set of pages.
pub(crate) struct PageSet {
    bits: Vec<u64>,
    pages: u32,
}

impl PageSet {
    pub(crate) fn new(pages: u32) -> Self {
        Self {
            bits: vec![0; pages as usize / 64 + 1],
            pages,
        }
    }

    /// `false`: it was there already.
    pub(crate) fn insert(&mut self, page: u32) -> bool {
        let new = !self.contains(page);
        if let Some(word) = self.bits.get_mut(page as usize / 64) {
            *word |= 1 << (page % 64);
        }
        new
    }

    pub(crate) fn contains(&self, page: u32) -> bool {
        let word = self.bits.get(page as usize / 64);
        word.is_some_and(|word| word & 1 << (page % 64) != 0)
    }

    /// The pages of the database that are not in it.
    pub(crate) fn others(&self) -> impl Iterator<Item = u32> + '_ {
        (1..=self.pages).filter(|page| !self.contains(*page))
    }
}
