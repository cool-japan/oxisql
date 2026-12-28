//! The trees of a database: every table is one, and every index.

use super::pages::{number, Image, PageSet};
use super::values::varint;

/// An entry of a tree: a row of a table, or what an index has for a row.
pub(crate) struct Entry<'e> {
    /// Only a table has rowids.
    pub(crate) rowid: i64,
    pub(crate) payload: &'e [u8],
    /// The page in which it begins, and where in it.
    pub(crate) place: (u32, usize),
}

/// What a walk has seen besides the entries.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Shape {
    pub(crate) entries: u64,
    /// Somebody who looks for a rowid does not find every row.
    pub(crate) unordered: bool,
    /// What is wrong with the tree or a page of it, though it can be read.
    pub(crate) flaw: Option<String>,
}

type Each<'f> = dyn FnMut(Entry) -> Result<(), String> + 'f;

/// Reads trees and keeps in mind which pages they have.
pub(crate) struct Walker<'a> {
    image: &'a Image<'a>,
    pub(crate) used: PageSet,
    pointers: Option<Pointers<'a>>,
    tree: Tree,
    overflow: Vec<u8>,
}

/// The tree that is being read.
#[derive(Default)]
struct Tree {
    index: bool,
    shape: Shape,
    /// The next rowid has to be larger.
    last: Option<i64>,
    /// How deep the first leaf was.
    leaves: Option<usize>,
}

/// More levels than any tree needs.
const DEEPEST: usize = 40;

impl<'a> Walker<'a> {
    pub(crate) fn new(image: &'a Image<'a>) -> Self {
        Self {
            image,
            used: PageSet::new(image.pages),
            pointers: Pointers::of(image),
            tree: Tree::default(),
            overflow: Vec::new(),
        }
    }

    /// Reads the tree of a table in its order, which is that of the rowids.
    ///
    /// # Errors
    ///
    /// When a page is damaged, and whatever `each` returns.
    pub(crate) fn table(&mut self, root: u32, each: &mut Each) -> Result<Shape, String> {
        self.walk(root, false, each)
    }

    /// Reads the tree of an index, or of a table `WITHOUT ROWID`, in its order.
    pub(crate) fn index(&mut self, root: u32, each: &mut Each) -> Result<Shape, String> {
        self.walk(root, true, each)
    }

    /// Reads either of them.
    pub(crate) fn walk(
        &mut self,
        root: u32,
        index: bool,
        each: &mut Each,
    ) -> Result<Shape, String> {
        self.tree = Tree {
            index,
            ..Tree::default()
        };
        self.take(root, Pointer::Root, 0)?;
        self.page(root, 0, each)?;
        Ok(std::mem::take(&mut self.tree.shape))
    }

    /// The pages that are free.
    pub(crate) fn free(&mut self) -> Result<(), String> {
        let (mut trunk, mut left) = (self.image.field(32), self.image.field(36));
        while trunk != 0 {
            self.take(trunk, Pointer::Free, 0)?;
            let page = self.image.page(trunk)?;
            let leaves = number::<4>(&page, 4).unwrap_or_default() as usize;
            if leaves > self.image.usable / 4 - 2 {
                return Err(format!(
                    "page {trunk} says that it lists {leaves} free pages"
                ));
            }
            for leaf in 0..leaves {
                let leaf = number::<4>(&page, 8 + 4 * leaf).unwrap_or_default();
                if leaf == 0 || leaf > self.image.pages {
                    return Err(format!("page {leaf} is listed as free and does not exist"));
                }
                self.take(leaf, Pointer::Free, 0)?;
            }
            left = left.wrapping_sub(leaves as u32 + 1);
            trunk = number::<4>(&page, 0).unwrap_or_default();
        }
        match left {
            0 => Ok(()),
            _ => Err("the number of free pages in the head of the file is wrong".to_owned()),
        }
    }

    /// The pages that nothing refers to.
    pub(crate) fn unused(&self) -> u64 {
        let map = |page: &u32| {
            self.pointers
                .as_ref()
                .is_some_and(|pointers| pointers.map_of(*page) == *page)
        };
        let nobody = |page: &u32| *page != self.image.locked_page() && !map(page);
        self.used.others().filter(nobody).count() as u64
    }

    /// How many pages the map of an `auto_vacuum` file has at a wrong place.
    pub(crate) fn misplaced(&self) -> u64 {
        self.pointers.as_ref().map_or(0, |pointers| pointers.wrong)
    }

    fn take(&mut self, page: u32, kind: Pointer, parent: u32) -> Result<(), String> {
        if !self.used.insert(page) {
            return Err(format!("page {page} is used twice"));
        }
        if let Some(pointers) = &mut self.pointers {
            pointers.check(page, kind, parent)?;
        }
        Ok(())
    }

    fn page(&mut self, page: u32, depth: usize, each: &mut Each) -> Result<(), String> {
        let bytes = self.image.page(page)?;
        let bytes = &bytes[..self.image.usable];
        let head = if page == 1 { 100 } else { 0 };
        let cells = match (bytes[head], self.tree.index) {
            (13, false) | (10, true) => Cells {
                bytes,
                head,
                leaf: true,
            },
            (5, false) | (2, true) => Cells {
                bytes,
                head,
                leaf: false,
            },
            _ => return Err(format!("page {page} is not a page of this tree")),
        };
        if depth > DEEPEST {
            return Err(format!("the tree has more than {DEEPEST} levels"));
        }
        let mut places = Vec::with_capacity(cells.count());
        for i in 0..cells.count() {
            let cell = cells.at(i).and_then(|at| {
                Some((
                    at,
                    Cell::of(&bytes[at..], cells.leaf, self.tree.index, bytes.len())?,
                ))
            });
            let (at, cell) = cell.ok_or_else(|| format!("entry {i} of page {page} is damaged"))?;
            places.push((at, at + cell.length.max(4)));
            if cell.child != 0 {
                self.take(cell.child, Pointer::Page, page)?;
                self.page(cell.child, depth + 1, each)?;
                if !self.tree.index {
                    // Everything in front of it has rowids up to this one, everything behind it larger ones.
                    self.tree.shape.unordered |=
                        self.tree.last.is_some_and(|last| last > cell.rowid);
                    self.tree.last = Some(cell.rowid);
                    continue;
                }
            }
            if !self.tree.index {
                self.tree.shape.unordered |= self.tree.last.is_some_and(|last| last >= cell.rowid);
                self.tree.last = Some(cell.rowid);
            }
            self.tree.shape.entries += 1;
            let mut overflow = std::mem::take(&mut self.overflow);
            let payload = match cell.next {
                0 => cell.local,
                _ => {
                    self.chain(&cell, page, &mut overflow)?;
                    &overflow
                }
            };
            each(Entry {
                rowid: cell.rowid,
                payload,
                place: (page, at + cell.start),
            })?;
            self.overflow = overflow;
        }
        if cells.leaf {
            if *self.tree.leaves.get_or_insert(depth) != depth {
                self.flaw(|| format!("page {page} is on another level than the other leaves"));
            }
        } else {
            let child = number::<4>(bytes, head + 8).unwrap_or_default();
            self.take(child, Pointer::Page, page)?;
            self.page(child, depth + 1, each)?;
        }
        if let Err(flaw) = cells.account_for(&mut places) {
            self.flaw(|| format!("page {page}: {flaw}"));
        }
        Ok(())
    }

    fn flaw(&mut self, text: impl FnOnce() -> String) {
        self.tree.shape.flaw.get_or_insert_with(text);
    }

    /// Puts together what does not fit into the page of the entry.
    fn chain(&mut self, cell: &Cell, page: u32, whole: &mut Vec<u8>) -> Result<(), String> {
        whole.clear();
        whole.extend_from_slice(cell.local);
        let (mut next, mut before) = (cell.next, (Pointer::First, page));
        while whole.len() < cell.size {
            self.take(next, before.0, before.1)?;
            let bytes = self.image.page(next)?;
            let length = (cell.size - whole.len()).min(self.image.usable - 4);
            whole.extend_from_slice(&bytes[4..4 + length]);
            before = (Pointer::Later, next);
            next = number::<4>(&bytes, 0).unwrap_or_default();
        }
        match next {
            0 => Ok(()),
            _ => Err(format!(
                "the pages behind page {page} go on after the end of their entry"
            )),
        }
    }
}

/// The page of a tree.
struct Cells<'p> {
    bytes: &'p [u8],
    /// Where its head begins.
    head: usize,
    leaf: bool,
}

impl Cells<'_> {
    fn field(&self, at: usize) -> usize {
        number::<2>(self.bytes, at).unwrap_or_default() as usize
    }

    fn count(&self) -> usize {
        self.field(self.head + 3)
    }

    /// Where the places of the entries are listed.
    fn list(&self) -> usize {
        self.head + if self.leaf { 8 } else { 12 }
    }

    /// Where an entry begins.
    fn at(&self, entry: usize) -> Option<usize> {
        let at = number::<2>(self.bytes, self.list() + 2 * entry)? as usize;
        (at >= self.list() + 2 * self.count() && at < self.bytes.len()).then_some(at)
    }

    /// Every byte behind the beginning of the content belongs to one entry, or is known as free.
    fn account_for(&self, places: &mut Vec<(usize, usize)>) -> Result<(), String> {
        let mut free = self.field(self.head + 1);
        while free != 0 {
            let (next, size) = (self.field(free), self.field(free + 2));
            if size < 4 || free + size > self.bytes.len() || next != 0 && next <= free + size + 3 {
                return Err("the list of its free bytes is damaged".to_owned());
            }
            places.push((free, free + size));
            free = next;
        }
        places.sort_unstable();
        let content = match self.field(self.head + 5) {
            0 => 65_536,
            content => content,
        };
        if content < self.list() + 2 * self.count() || content > self.bytes.len() {
            return Err("the beginning of its content is wrong".to_owned());
        }
        let (mut end, mut lost) = (content, 0);
        for (from, to) in places {
            if *from < end {
                return Err(format!("byte {from} is used twice"));
            }
            lost += *from - end;
            end = *to;
        }
        lost += self
            .bytes
            .len()
            .checked_sub(end)
            .ok_or("an entry goes on after its end")?;
        match self.bytes[self.head + 7] {
            said if usize::from(said) == lost => Ok(()),
            said => Err(format!(
                "{lost} bytes between its entries are free, and it says {said}"
            )),
        }
    }
}

/// The parts of an entry in its page.
struct Cell<'p> {
    /// The page with what comes before it. 0 in a leaf.
    child: u32,
    rowid: i64,
    /// Where the content begins.
    start: usize,
    /// The bytes of the whole content.
    size: usize,
    /// Those of them that are here.
    local: &'p [u8],
    /// The page with the others. 0 if there are none.
    next: u32,
    /// The bytes that it takes in the page.
    length: usize,
}

impl<'p> Cell<'p> {
    /// `bytes` go from the beginning of the entry to the end of the page, which has `usable` bytes.
    fn of(bytes: &'p [u8], leaf: bool, index: bool, usable: usize) -> Option<Self> {
        let (mut child, mut at) = (0, 0);
        if !leaf {
            child = number::<4>(bytes, 0).filter(|child| *child != 0)?;
            at = 4;
        }
        let mut next = || {
            let (value, length) = varint(bytes.get(at..)?)?;
            at += length;
            Some(value)
        };
        if !leaf && !index {
            let rowid = next()? as i64;
            return Some(Self {
                child,
                rowid,
                start: at,
                size: 0,
                local: &[],
                next: 0,
                length: at,
            });
        }
        let size = usize::try_from(next()?)
            .ok()
            .filter(|size| *size <= i32::MAX as usize)?;
        let rowid = if index { 0 } else { next()? as i64 };
        let most = match index {
            true => (usable - 12) * 64 / 255 - 23,
            false => usable - 35,
        };
        if size <= most {
            let local = bytes.get(at..at + size)?;
            return Some(Self {
                child,
                rowid,
                start: at,
                size,
                local,
                next: 0,
                length: at + size,
            });
        }
        let least = (usable - 12) * 32 / 255 - 23;
        let here = match least + (size - least) % (usable - 4) {
            here if here <= most => here,
            _ => least,
        };
        let local = bytes.get(at..at + here)?;
        let next = number::<4>(bytes, at + here).filter(|next| *next != 0)?;
        Some(Self {
            child,
            rowid,
            start: at,
            size,
            local,
            next,
            length: at + here + 4,
        })
    }
}

/// What a page is for the map of an `auto_vacuum` file.
#[derive(Clone, Copy)]
enum Pointer {
    Root = 1,
    Free = 2,
    First = 3,
    Later = 4,
    Page = 5,
}

/// The map of an `auto_vacuum` file: which page refers to which.
struct Pointers<'a> {
    image: &'a Image<'a>,
    /// The page of the map that was read last.
    map: (u32, Vec<u8>),
    wrong: u64,
}

impl<'a> Pointers<'a> {
    fn of(image: &'a Image<'a>) -> Option<Self> {
        (image.field(52) != 0).then(|| Self {
            image,
            map: (0, Vec::new()),
            wrong: 0,
        })
    }

    /// The page of the map that has this one.
    fn map_of(&self, page: u32) -> u32 {
        if page < 2 {
            return 0;
        }
        let each = (self.image.usable / 5) as u32 + 1;
        let map = (page - 2) / each * each + 2;
        map + u32::from(map == self.image.locked_page())
    }

    fn check(&mut self, page: u32, kind: Pointer, parent: u32) -> Result<(), String> {
        let map = self.map_of(page);
        if page == 1 || map == 0 {
            return Ok(());
        }
        if map == page {
            return Err(format!("page {page} is used twice"));
        }
        if self.map.0 != map {
            self.map = (map, self.image.page(map)?);
        }
        let at = 5 * (page.wrapping_sub(map).wrapping_sub(1) as usize);
        let there = (
            self.map.1.get(at).copied(),
            number::<4>(&self.map.1, at + 1),
        );
        self.wrong += u64::from(there != (Some(kind as u8), Some(parent)));
        Ok(())
    }
}
