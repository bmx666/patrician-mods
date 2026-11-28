//! Containers and their archives.
//!
//! A container (`arc_CreateContainerEx(path, flags)`) holds archives added with `arc_AppendArchive`; their entries
//! are merged into one name table, a later archive replacing the entries of the same name. `flags` add the files on
//! disk: bit 0 = before the archives, bit 2 = after them (a name is then a path relative to the current folder).
//!
//! Archive format: [`cpr`] (Ascaron archive V0.9). The original also reads an older format (magic `BAUM`, XOR-coded
//! names, entries of type 4 compressed); no archive of either game uses it, so it is not read here. Compressed
//! entries of type 2 ([`cpr::LZ`], `aimcodec::cprlz`; unused by the games, written by `cprtool pack --lz`) are read
//! as streams chunk by chunk, as by the original (see the crate docs). The original serves a type 2 entry only as a
//! stream (its `arc_CreateMemMapped` gives stored entries alone); here it is mapped as well, decoded whole when
//! mapped ([`Container::decoded`]); the contents are shared by every mapping of the entry and freed with the last one.
//!
//! Names are compared after [`fold`]ing, as the original does with its 256-byte table. The table is the one
//! `pcore::archiver` writes into the Patrician II `archiver.dll` (a superset of the Patrician III table: case, `/`
//! = `\`, the German letters of CP1252 and OEM, which the game's `textures.ini` and archives mix).
//!
//! Name table: a hash map for lookups, plus the original's 256 buckets (hash = sum of the folded bytes, newest
//! entry first) only for the order of `arc_GetNextFileName`.
use crate::sys::Mapping;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};

/// Stored entry (type 1): served in place from the mapped archive.
pub const STORED: u8 = cpr::STORED;
const HEADER: u32 = 0x20;
const DIR_HEAD: u32 = 16;
const BUCKETS: usize = 256;

static TABLE: LazyLock<[u8; 256]> = LazyLock::new(pcore::archiver::table);

/// Name as compared by the archiver.
pub fn fold(name: &[u8]) -> Vec<u8> {
    let t = &*TABLE;
    name.iter().map(|&c| t[c as usize]).collect()
}

fn bucket(key: &[u8]) -> usize {
    key.iter().fold(0u8, |h, &c| h.wrapping_add(c)) as usize
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

/// Opens the archive at the ANSI path `path`: the header and a first directory block with entries are required.
pub unsafe fn open_archive(path: *const u8) -> Option<Arc<Mapping>> {
    let map = Mapping::open(path)?;
    let b = map.bytes();
    let magic = cpr::MAGIC.len();
    if b.len() < HEADER as usize || !b.starts_with(cpr::MAGIC) || b[magic] != 0 {
        return None;
    }
    if b.len() - (HEADER as usize) < DIR_HEAD as usize || u32_at(b, HEADER as usize + 8) == Some(0) {
        return None;
    }
    Some(Arc::new(map))
}

/// Raw entry of a directory block: offset of the name in the archive, data offset and size, type.
struct Raw {
    name: u32,
    offset: u32,
    size: u32,
    kind: u8,
}

/// Every live entry of the archive, in file order. As the original: a block without entries ends the archive,
/// entries are read while inside the used part of the block, deleted entries (offset -1) and entries reaching
/// past the end of the file are left out.
fn walk(b: &[u8], mut f: impl FnMut(Raw)) {
    let len = b.len() as u64;
    let mut at = HEADER as u64;
    while at < len && len - at >= DIR_HEAD as u64 {
        let dir = at as usize;
        let (Some(bsz), Some(used), Some(count), Some(dsz)) =
            (u32_at(b, dir), u32_at(b, dir + 4), u32_at(b, dir + 8), u32_at(b, dir + 12))
        else {
            break;
        };
        if count == 0 {
            break;
        }
        let mut pos = DIR_HEAD;
        loop {
            let e = dir + pos as usize;
            let (Some(offset), Some(size), Some(&kind)) = (u32_at(b, e), u32_at(b, e + 4), b.get(e + 8)) else {
                break;
            };
            let Some(n) = b.get(e + 12..).and_then(|s| s.iter().position(|&c| c == 0)) else {
                break;
            };
            pos = pos.saturating_add(13 + n as u32);
            if offset != u32::MAX && offset as u64 + size as u64 <= len {
                f(Raw { name: (e + 12) as u32, offset, size, kind });
            }
            if pos >= used {
                break;
            }
        }
        let next = bsz as u64 + dsz as u64;
        if next == 0 {
            break;
        }
        at += next;
    }
}

pub struct Entry {
    /// Index into [`Container::archives`].
    pub archive: usize,
    /// Offset of the NUL-terminated name in the archive.
    pub name: u32,
    pub offset: u32,
    pub size: u32,
    pub kind: u8,
}

pub struct Container {
    pub flags: u32,
    pub archives: Vec<Arc<Mapping>>,
    /// Every entry ever added; replaced ones stay here, out of `index` and `buckets`.
    entries: Vec<Entry>,
    index: HashMap<Vec<u8>, usize>,
    /// Entry ids per bucket, oldest first.
    buckets: Vec<Vec<usize>>,
    /// Decoded contents of coded entries while in use, by (archive, data offset).
    decoded: Mutex<HashMap<(usize, u32), Weak<[u8]>>>,
}

/// Position of an `arc_GetFirstFileStart` walk: bucket (-1 = done) and entries already returned from it.
pub struct Walk {
    bucket: i32,
    done: usize,
}

impl Container {
    pub fn new(flags: u32) -> Container {
        Container {
            flags,
            archives: Vec::new(),
            entries: Vec::new(),
            index: HashMap::new(),
            buckets: vec![Vec::new(); BUCKETS],
            decoded: Mutex::new(HashMap::new()),
        }
    }

    /// Adds the entries of an opened archive.
    pub fn append(&mut self, map: Arc<Mapping>) {
        let archive = self.archives.len();
        self.archives.push(map.clone());
        let b = map.bytes();
        walk(b, |r| {
            let end = b[r.name as usize..].iter().position(|&c| c == 0).unwrap_or(0);
            let key = fold(&b[r.name as usize..r.name as usize + end]);
            let slot = bucket(&key);
            let id = self.entries.len();
            self.entries.push(Entry { archive, name: r.name, offset: r.offset, size: r.size, kind: r.kind });
            if let Some(old) = self.index.insert(key, id) {
                self.buckets[slot].retain(|&x| x != old);
            }
            self.buckets[slot].push(id);
        });
    }

    pub fn find(&self, name: &[u8]) -> Option<&Entry> {
        self.index.get(&fold(name)).map(|&id| &self.entries[id])
    }

    /// Whether `e` is served in place from the mapped archive: a stored entry. Else it is decoded
    /// ([`Container::decoded`]).
    pub fn in_place(&self, e: &Entry) -> bool {
        e.kind == STORED
    }

    /// Stored bytes of `e` in its archive.
    pub fn raw(&self, e: &Entry) -> &[u8] {
        &self.archives[e.archive].bytes()[e.offset as usize..e.offset as usize + e.size as usize]
    }

    /// Contents of a coded entry (not [`STORED`]), decoded on the first open and shared while in use; None when it
    /// cannot be decoded.
    pub fn decoded(&self, e: &Entry) -> Option<Arc<[u8]>> {
        let key = (e.archive, e.offset);
        let lock = || self.decoded.lock().unwrap_or_else(|x| x.into_inner());
        if let Some(d) = lock().get(&key).and_then(Weak::upgrade) {
            return Some(d);
        }
        // Decoded without the lock: two threads may decode the same entry, the later one is kept.
        let d = cpr::decode(e.kind, self.raw(e));
        let d: Arc<[u8]> = d.ok()?.into();
        let mut cache = lock();
        cache.retain(|_, w| w.strong_count() > 0);
        cache.insert(key, Arc::downgrade(&d));
        Some(d)
    }

    /// Address of the name of `e` (in the mapped archive).
    pub fn name_of(&self, e: &Entry) -> *const u8 {
        self.archives[e.archive].at(e.name)
    }

    pub fn first(&self) -> Walk {
        Walk { bucket: 0, done: 0 }
    }

    /// Name of the next entry of the walk, null at the end.
    pub fn next(&self, w: &mut Walk) -> *const u8 {
        while w.bucket >= 0 {
            let list = &self.buckets[w.bucket as usize];
            if w.done < list.len() {
                let id = list[list.len() - 1 - w.done];
                w.done += 1;
                return self.name_of(&self.entries[id]);
            }
            w.bucket += 1;
            w.done = 0;
            if w.bucket as usize >= BUCKETS {
                w.bucket = -1;
            }
        }
        core::ptr::null()
    }
}
