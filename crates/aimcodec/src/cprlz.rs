//! LZ coder of the compressed entries of `.cpr` archives (entry type 2), the format that the original `archiver.dll`
//! of Patrician II / III reads (`FUN_10005564` and the stream class of vtable `0x1001634c` in the Patrician III
//! build). No archive of either game uses it; the original packing tool is not shipped.
//!
//! An entry is `u32 size` (the contents) and then chunks `{u32 n, n bytes}`; chunk `i` gives the bytes
//! `i * CHUNK ..` of the contents, [`CHUNK`] of them (the last one the rest). The original reads chunk
//! `position / CHUNK` and does not check the size a chunk reports. A chunk is
//! `{u32 size, u32 flags, u32 classes}` and then:
//! - flags bit 31: `size` stored bytes, XORed with 0x35 when bit 30 is set too (the original encoder stores inputs
//!   under 32 bytes that way);
//! - else a bit stream in little-endian dwords, lowest bit first, that produces `size` bytes: flag 0 + 8-bit
//!   literal, or flag 1 + 3-bit class + offset (`width[class]` bits above the class base) + length (2 plus fields of
//!   2, 3, 4, ... bits, continued while a field is all ones). A match copies from `offset + 1` bytes back, within
//!   the chunk. `classes` holds 8 nibbles: `width[i]` = nibble 0 + ... + nibble `i`; base 0 = 0, base `i` = base
//!   `i - 1` + `1 << width[i - 1]`.
//!
//! The bit format is the one of the AIM chunks ([`crate::lz`], whose classes are those of the first original table,
//! `1..8`), with the class widths in the chunk. The original encoder takes them from a table of 8 by the input size
//! ([`ORIGINAL_WIDTHS`]) and parses greedily. [`encode`] writes chunks that the original reads, smaller: it finds
//! every useful match of a chunk once, then for each width table (the original ones, then ones fitted to the matches
//! it used) parses the chunk optimally (fewest bits), and keeps the smallest result, or the stored chunk.
//!
//! The original decoder fetches the next dword as soon as the current one is used up, also after the last code: a
//! stream that ends on a dword boundary gets one more (zero) dword, so that it never reads past the entry.

/// Bytes of the contents per chunk (the original reader's buffer, `0x1a00` + 0x1000 of slack).
pub const CHUNK: usize = 0x1a00;
/// Width tables of the original encoder; the row is the first whose limit ([`ORIGINAL_LIMITS`]) is above the input
/// size, else the last.
pub const ORIGINAL_WIDTHS: [[u8; 8]; 8] = [
    [1, 2, 3, 4, 5, 6, 7, 8],
    [1, 3, 4, 5, 6, 7, 8, 9],
    [1, 3, 4, 5, 6, 8, 9, 10],
    [1, 3, 5, 6, 8, 9, 10, 12],
    [1, 3, 5, 7, 8, 10, 12, 13],
    [1, 3, 5, 7, 9, 10, 12, 14],
    [1, 3, 5, 7, 9, 11, 13, 15],
    [1, 3, 5, 7, 9, 12, 15, 17],
];
/// Input sizes of the rows of [`ORIGINAL_WIDTHS`].
pub const ORIGINAL_LIMITS: [usize; 8] = [800, 1600, 3500, 8000, 15000, 30000, 70000, 200000];
/// Flags of a stored chunk.
const STORED: u32 = 0x8000_0000;
/// With [`STORED`]: the bytes are XORed with 0x35.
const XORED: u32 = 0x4000_0000;
/// Widest class read here. The original tables go to 17; past 31 the x86 decoder breaks.
const MAX_WIDTH: u32 = 24;
/// Widest class written: `1 << 13` covers every distance in a chunk.
const MAX_ENCODE_WIDTH: u8 = 13;
/// Longest length field read. The original takes the masks from a table of 20 (`0..=19`): field 19 is the last.
const MAX_FIELD: u32 = 19;
/// Candidates looked at per position when matches are searched.
const MAX_CHAIN: usize = 1024;
/// Inside a match this long, the next positions take its rest as their only match, without a search (runs would
/// make the search quadratic); the last `LONG_MATCH` bytes of it are searched again.
const LONG_MATCH: usize = 256;
/// Every length up to this one is tried in the parse; longer ones only at the end of a length-code group and the
/// longest match.
const ALL_LENGTHS: usize = 64;

/// Why an entry cannot be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Error {}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at.checked_add(4)?).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Contents of the entry `data`; Err when it is broken or its size is above `max_size`. Bytes after the last
/// chunk are ignored, as by the original.
pub fn decode(data: &[u8], max_size: usize) -> Result<Vec<u8>, Error> {
    let (size, chunks) = chunks(data, max_size)?;
    let mut out = vec![0u8; size];
    for (part, at) in out.chunks_mut(CHUNK).zip(chunks) {
        decode_chunk(&data[at], part)?;
    }
    Ok(out)
}

/// Size of the contents of the entry `data` and the place of every chunk in `data`, not decoded: chunk `i` gives
/// the bytes `i * CHUNK ..` ([`decode_chunk`]). For a reader that decodes the chunk it is at, as the original
/// stream does. Err when the chunks do not fit in `data` or the size is above `max_size`.
pub fn chunks(data: &[u8], max_size: usize) -> Result<(usize, Vec<std::ops::Range<usize>>), Error> {
    let size = u32_at(data, 0).ok_or(Error("compressed entry truncated"))? as usize;
    if size > max_size {
        return Err(Error("compressed entry too large"));
    }
    let count = size.div_ceil(CHUNK);
    // Each chunk takes 16 bytes at least: refused before the list is allocated.
    if count > (data.len() - 4) / 16 {
        return Err(Error("compressed entry truncated"));
    }
    let mut list = Vec::with_capacity(count);
    let mut at = 4usize;
    for _ in 0..count {
        let n = u32_at(data, at).ok_or(Error("compressed entry truncated"))? as usize;
        let start = at + 4;
        let end = start.checked_add(n).filter(|&end| end <= data.len()).ok_or(Error("compressed entry truncated"))?;
        list.push(start..end);
        at = end;
    }
    Ok((size, list))
}

/// Decodes the chunk `src` into `out`, which must be the size the chunk reports.
pub fn decode_chunk(src: &[u8], out: &mut [u8]) -> Result<(), Error> {
    let (Some(size), Some(flags), Some(classes)) = (u32_at(src, 0), u32_at(src, 4), u32_at(src, 8)) else {
        return Err(Error("compressed chunk truncated"));
    };
    if size as usize != out.len() {
        return Err(Error("compressed chunk: wrong size"));
    }
    let body = &src[12..];
    if flags & STORED != 0 {
        let raw = body.get(..out.len()).ok_or(Error("compressed chunk truncated"))?;
        let key = if flags & XORED != 0 { 0x35 } else { 0 };
        for (o, &b) in out.iter_mut().zip(raw) {
            *o = b ^ key;
        }
        return Ok(());
    }
    let mut width = [0u32; 8];
    let mut base = [0u32; 8];
    let mut w = 0;
    for i in 0..8 {
        w += (classes >> (4 * i)) & 0xf;
        if w > MAX_WIDTH {
            return Err(Error("compressed chunk: class too wide"));
        }
        width[i] = w;
        if i > 0 {
            base[i] = base[i - 1] + (1 << width[i - 1]);
        }
    }
    let mut r = BitReader { src: body, at: 0, acc: 0, count: 0 };
    let n = out.len();
    let mut o = 0;
    while o < n {
        if r.bits(1)? == 0 {
            out[o] = r.bits(8)? as u8;
            o += 1;
            continue;
        }
        let class = r.bits(3)? as usize;
        let offset = r.bits(width[class])? as usize + base[class] as usize;
        let mut length = 2usize;
        let mut k = 2;
        loop {
            let all = (1u32 << k) - 1;
            let v = r.bits(k)?;
            length += v as usize;
            if v != all {
                break;
            }
            k += 1;
            if k > MAX_FIELD {
                return Err(Error("compressed chunk: length too long"));
            }
        }
        if offset >= o {
            return Err(Error("compressed chunk: match before the start"));
        }
        // A match past the end is cut there; the original writes it into the slack of its buffer and stops.
        for _ in 0..length.min(n - o) {
            out[o] = out[o - offset - 1];
            o += 1;
        }
    }
    Ok(())
}

/// Bits read lowest first from little-endian dwords; a dword is fetched only when its bits are needed.
struct BitReader<'a> {
    src: &'a [u8],
    at: usize,
    acc: u64,
    count: u32,
}

impl BitReader<'_> {
    fn bits(&mut self, k: u32) -> Result<u32, Error> {
        if self.count < k {
            let word = u32_at(self.src, self.at).ok_or(Error("compressed chunk truncated"))?;
            self.at += 4;
            self.acc |= (word as u64) << self.count;
            self.count += 32;
        }
        let v = (self.acc & ((1u64 << k) - 1)) as u32;
        self.acc >>= k;
        self.count -= k;
        Ok(v)
    }
}

/// Bits written lowest first into little-endian dwords.
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    count: u32,
}

impl BitWriter {
    fn put(&mut self, value: u32, k: u32) {
        debug_assert!(k <= 32 && (k == 32 || value >> k == 0));
        self.acc |= (value as u64) << self.count;
        self.count += k;
        while self.count >= 32 {
            self.out.extend_from_slice(&(self.acc as u32).to_le_bytes());
            self.acc >>= 32;
            self.count -= 32;
        }
    }

    /// The bytes, with the last dword: partly used, or a zero one when the stream ends on a dword boundary (the
    /// original fetches it).
    fn finish(mut self) -> Vec<u8> {
        self.out.extend_from_slice(&(self.acc as u32).to_le_bytes());
        self.out
    }
}

/// Stored bytes of the entry of `src`; None when it is empty, over 4 GB, or would not be smaller than `src`.
pub fn encode(src: &[u8]) -> Option<Vec<u8>> {
    let size = u32::try_from(src.len()).ok().filter(|&n| n > 0)?;
    let mut out = size.to_le_bytes().to_vec();
    let mut scratch = Scratch::default();
    for part in src.chunks(CHUNK) {
        let c = encode_chunk_with(part, &mut scratch);
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(&c);
        if out.len() >= src.len() {
            return None;
        }
    }
    Some(out)
}

/// The chunk of `src` (1 to [`CHUNK`] bytes): packed, or stored when packing does not make it smaller.
pub fn encode_chunk(src: &[u8]) -> Vec<u8> {
    encode_chunk_with(src, &mut Scratch::default())
}

/// The chunk of `src` stored.
fn stored(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + src.len());
    for v in [src.len() as u32, STORED, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(src);
    out
}

/// Buffers reused from chunk to chunk.
#[derive(Default)]
struct Scratch {
    head: Vec<u32>,
    prev: Vec<u32>,
    /// Matches of every position: `(distance, length)`, distance rising and length rising.
    matches: Vec<(u16, u16)>,
    /// Start of the matches of position `i` in `matches`; one more entry for the end.
    first: Vec<u32>,
    cost: Vec<u32>,
    step: Vec<(u16, u16)>,
}

/// Bits of the length field of a match of `length` (2 or more) bytes.
fn length_bits(length: usize) -> u32 {
    let mut v = length - 2;
    let mut k = 2;
    let mut bits = 0;
    loop {
        let all = (1usize << k) - 1;
        if v < all {
            return bits + k;
        }
        bits += k;
        v -= all;
        k += 1;
    }
}

/// Longest length with as many length-field bits as `length` (2 or more).
fn group_end(length: usize) -> usize {
    let mut v = length - 2;
    let mut start = 0;
    let mut k = 2;
    loop {
        let all = (1usize << k) - 1;
        if v < all {
            return 2 + start + all - 1;
        }
        start += all;
        v -= all;
        k += 1;
    }
}

/// Class widths and the bases they give.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Table {
    width: [u8; 8],
    base: [u32; 8],
}

impl Table {
    /// The table of `width`, None when the chunk header cannot hold it (falling widths or a step over 15).
    fn new(width: [u8; 8]) -> Option<Table> {
        let mut base = [0u32; 8];
        for i in 0..8 {
            let step = if i == 0 { width[0] } else { width[i].checked_sub(width[i - 1])? };
            if step > 15 || width[i] > MAX_ENCODE_WIDTH {
                return None;
            }
            if i > 0 {
                base[i] = base[i - 1] + (1 << width[i - 1]);
            }
        }
        Some(Table { width, base })
    }

    fn nibbles(&self) -> u32 {
        (0..8).fold(0, |v, i| v | ((self.width[i] - if i == 0 { 0 } else { self.width[i - 1] }) as u32) << (4 * i))
    }

    /// Class of `offset` (`distance - 1`), None past the last class.
    fn class(&self, offset: u32) -> Option<usize> {
        let c = (0..8).rev().find(|&c| offset >= self.base[c])?;
        (offset - self.base[c] < 1 << self.width[c]).then_some(c)
    }
}

fn encode_chunk_with(src: &[u8], s: &mut Scratch) -> Vec<u8> {
    let n = src.len();
    debug_assert!((1..=CHUNK).contains(&n));
    let plain = stored(src);
    if n < 4 {
        return plain;
    }
    find_matches(src, s);
    let mut best: Option<(u32, Table)> = None;
    let try_table = |t: Table, s: &mut Scratch, best: &mut Option<(u32, Table)>| -> bool {
        let bits = parse(n, &t, s);
        if best.is_none_or(|(b, _)| bits < b) {
            *best = Some((bits, t));
            return true;
        }
        false
    };
    // The rows wider than a chunk needs (14 bits and more) reach no farther in it.
    for t in ORIGINAL_WIDTHS.into_iter().filter_map(Table::new) {
        try_table(t, s, &mut best);
    }
    // Widths fitted to the matches of the best parse, then parsed again with them, while that gets smaller.
    for _ in 0..4 {
        let (_, t) = best.expect("a table was tried");
        parse(n, &t, s);
        let used = chosen(n, s);
        let fitted = fit(&t, &used);
        if fitted == t || !try_table(fitted, s, &mut best) {
            break;
        }
    }
    let (bits, t) = best.expect("a table was tried");
    if bits as usize / 32 * 4 + 4 + 12 >= plain.len() {
        return plain;
    }
    parse(n, &t, s);
    let mut w = BitWriter { out: Vec::with_capacity(12 + n), acc: 0, count: 0 };
    for v in [n as u32, 0, t.nibbles()] {
        w.out.extend_from_slice(&v.to_le_bytes());
    }
    let mut i = 0;
    for (dist, len) in steps(n, s) {
        if len == 1 {
            w.put(0, 1);
            w.put(src[i] as u32, 8);
        } else {
            let offset = dist as u32 - 1;
            let class = t.class(offset).expect("parsed matches are in reach");
            w.put(1, 1);
            w.put(class as u32, 3);
            w.put(offset - t.base[class], t.width[class] as u32);
            let mut v = len as u32 - 2;
            let mut k = 2;
            loop {
                let all = (1u32 << k) - 1;
                if v < all {
                    w.put(v, k);
                    break;
                }
                w.put(all, k);
                v -= all;
                k += 1;
            }
        }
        i += len as usize;
    }
    let packed = w.finish();
    if packed.len() < plain.len() {
        packed
    } else {
        plain
    }
}

/// Fills `s.matches` / `s.first`: for each position, the nearest match of each length that no nearer one reaches
/// (at least 2 bytes, within the chunk), over chains of equal byte pairs; see [`LONG_MATCH`].
fn find_matches(src: &[u8], s: &mut Scratch) {
    const NONE: u32 = u32::MAX;
    let n = src.len();
    s.head.clear();
    s.head.resize(1 << 16, NONE);
    s.prev.clear();
    s.prev.resize(n, NONE);
    s.matches.clear();
    s.first.clear();
    // Distance and end of the last long match.
    let mut long = (0usize, 0usize);
    for i in 0..n {
        s.first.push(s.matches.len() as u32);
        if i + 1 >= n {
            continue;
        }
        let key = (src[i] as usize) << 8 | src[i + 1] as usize;
        if i + LONG_MATCH < long.1 {
            s.matches.push((long.0 as u16, (long.1 - i) as u16));
            s.prev[i] = s.head[key];
            s.head[key] = i as u32;
            continue;
        }
        let limit = n - i;
        let mut best = 1;
        let mut candidate = s.head[key];
        let mut steps = 0;
        while candidate != NONE && steps < MAX_CHAIN {
            let c = candidate as usize;
            if src[c + best] == src[i + best] {
                let same = src[c + 2..].iter().zip(&src[i + 2..]).take(limit - 2).take_while(|(a, b)| a == b);
                let len = 2 + same.count();
                if len > best {
                    best = len;
                    s.matches.push(((i - c) as u16, len as u16));
                    if len >= LONG_MATCH {
                        long = (i - c, i + len);
                    }
                    if len == limit {
                        break;
                    }
                }
            }
            candidate = s.prev[c];
            steps += 1;
        }
        s.prev[i] = s.head[key];
        s.head[key] = i as u32;
    }
    s.first.push(s.matches.len() as u32);
}

/// Optimal parse of the chunk with the table `t` into `s.cost` / `s.step`; returns its bits (without the header).
/// `step[j]` = the code that ends at `j`: `(0, 1)` a literal, else `(distance, length)`.
fn parse(n: usize, t: &Table, s: &mut Scratch) -> u32 {
    s.cost.clear();
    s.cost.resize(n + 1, u32::MAX);
    s.step.clear();
    s.step.resize(n + 1, (0, 0));
    s.cost[0] = 0;
    for i in 0..n {
        let here = s.cost[i];
        if here + 9 < s.cost[i + 1] {
            s.cost[i + 1] = here + 9;
            s.step[i + 1] = (0, 1);
        }
        // Per class (cheapest first), the longest match in reach and the lengths no cheaper class gives.
        let list = &s.matches[s.first[i] as usize..s.first[i + 1] as usize];
        let mut done = 1usize;
        let mut m = 0;
        for c in 0..8 {
            let reach = t.base[c] + (1 << t.width[c]);
            let mut longest = None;
            // Classes are contiguous: the matches before `reach` not taken by earlier classes are this one's, and
            // the last of them is the longest.
            while m < list.len() && (list[m].0 as u32 - 1) < reach {
                longest = Some(list[m]);
                m += 1;
            }
            let Some((dist, len)) = longest else { continue };
            let len = len as usize;
            if len <= done {
                continue;
            }
            let head = here + 4 + t.width[c] as u32;
            let mut l = done + 1;
            while l <= len {
                let total = head + length_bits(l);
                if total < s.cost[i + l] {
                    s.cost[i + l] = total;
                    s.step[i + l] = (dist, l as u16);
                }
                // Past ALL_LENGTHS: the first and the last length of each length-code group, and the longest.
                l = if l < ALL_LENGTHS || l == len || group_end(l) == l { l + 1 } else { group_end(l).min(len) };
            }
            done = len;
        }
    }
    s.cost[n]
}

/// The codes of the parse in `s.step`, in order.
fn steps(n: usize, s: &Scratch) -> Vec<(u16, u16)> {
    let mut out = Vec::new();
    let mut j = n;
    while j > 0 {
        let st = s.step[j];
        out.push(st);
        j -= st.1 as usize;
    }
    out.reverse();
    out
}

/// `(offset, length)` of the matches of the parse in `s.step`.
fn chosen(n: usize, s: &Scratch) -> Vec<(u32, usize)> {
    steps(n, s).into_iter().filter(|&(_, l)| l > 1).map(|(d, l)| (d as u32 - 1, l as usize)).collect()
}

/// Bits of the matches `used` with the table `t`; a match out of reach is counted as literals.
fn cost_of(t: &Table, used: &[(u32, usize)]) -> u64 {
    used.iter()
        .map(|&(offset, len)| match t.class(offset) {
            Some(c) => 4 + t.width[c] as u64 + length_bits(len) as u64,
            None => 9 * len as u64,
        })
        .sum()
}

/// Table near `start` with the fewest bits for the matches `used`: steps of one width (a nibble of the header up or
/// down, or one class wider or narrower) while one of them lowers the cost.
fn fit(start: &Table, used: &[(u32, usize)]) -> Table {
    let mut t = *start;
    let mut cost = cost_of(&t, used);
    loop {
        let mut better = None;
        for i in 0..8 {
            for delta in [-1i8, 1] {
                // Nibble i up or down (class i and all after it), or class i alone.
                let mut all = t.width;
                for w in &mut all[i..] {
                    *w = w.wrapping_add_signed(delta);
                }
                let mut one = t.width;
                one[i] = all[i];
                for w in [all, one] {
                    if let Some(c) = Table::new(w) {
                        let k = cost_of(&c, used);
                        if k < better.map_or(cost, |(b, _)| b) {
                            better = Some((k, c));
                        }
                    }
                }
            }
        }
        match better {
            Some((k, c)) => {
                cost = k;
                t = c;
            }
            None => return t,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random bytes.
    fn noise(len: usize, seed: u32) -> Vec<u8> {
        let mut s = seed | 1;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s >> 24) as u8
            })
            .collect()
    }

    /// Text-like bytes: words from a small vocabulary.
    fn text(len: usize, seed: u32) -> Vec<u8> {
        const WORDS: [&str; 12] = [
            "Lübeck ", "Hanse ", "ship ", "cog ", "grain ", "beer ", "wool ", "price=", "120\r\n", "[Town]\r\n", "the ",
            "of ",
        ];
        let pick = noise(len, seed);
        let mut out = Vec::with_capacity(len + 16);
        let mut i = 0;
        while out.len() < len {
            out.extend_from_slice(WORDS[pick[i % len] as usize % WORDS.len()].as_bytes());
            i += 1;
        }
        out.truncate(len);
        out
    }

    fn roundtrip(src: &[u8]) -> Option<Vec<u8>> {
        let entry = encode(src);
        if let Some(e) = &entry {
            assert!(e.len() < src.len());
            assert_eq!(decode(e, usize::MAX).unwrap(), src);
        }
        entry
    }

    fn chunk_roundtrip(src: &[u8]) -> Vec<u8> {
        let c = encode_chunk(src);
        let mut out = vec![0xaau8; src.len()];
        decode_chunk(&c, &mut out).unwrap();
        assert_eq!(out, src);
        c
    }

    /// The original encoder's way: greedy, longest match (nearest among equals), the table of the input size.
    fn greedy_bits(src: &[u8]) -> usize {
        let row = ORIGINAL_LIMITS.iter().position(|&l| src.len() < l).unwrap_or(7);
        let t = Table::new(ORIGINAL_WIDTHS[row]).unwrap();
        let reach = t.base[7] + (1 << t.width[7]);
        let (mut i, mut bits) = (0, 0);
        while i < src.len() {
            let mut best = (1, 0);
            for d in 1..=i.min(reach as usize) {
                let l = (0..src.len() - i).take_while(|&k| src[i - d + k] == src[i + k]).count();
                if l > best.0 {
                    best = (l, d);
                }
            }
            if best.0 >= 2 {
                bits += 4 + t.width[t.class(best.1 as u32 - 1).unwrap()] as usize + length_bits(best.0) as usize;
                i += best.0;
            } else {
                bits += 9;
                i += 1;
            }
        }
        bits
    }

    #[test]
    fn short_and_empty_inputs() {
        assert!(encode(&[]).is_none());
        for len in 1..40 {
            chunk_roundtrip(&noise(len, len as u32));
            chunk_roundtrip(&vec![7u8; len]);
        }
    }

    #[test]
    fn incompressible_input_is_not_packed() {
        assert!(roundtrip(&noise(20000, 9)).is_none());
        let c = chunk_roundtrip(&noise(CHUNK, 4));
        assert_eq!(c.len(), CHUNK + 12);
    }

    #[test]
    fn chunk_edges() {
        for len in [CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 2 * CHUNK + 5, 5 * CHUNK + 777] {
            let src = text(len, len as u32);
            let e = roundtrip(&src).expect("text packs");
            assert_eq!(u32::from_le_bytes(e[..4].try_into().unwrap()) as usize, len);
        }
    }

    #[test]
    fn runs_and_long_lengths() {
        for len in [4, 5, 6, 12, 13, 27, 28, 64, 65, 100, 1000, CHUNK, 3 * CHUNK] {
            let src = vec![0u8; len];
            let e = roundtrip(&src);
            if len >= 64 {
                let e = e.expect("a run packs");
                assert!(e.len() < 40 * len.div_ceil(CHUNK), "a run of {len} packs into {} bytes", e.len());
            }
        }
    }

    #[test]
    fn every_distance_in_a_chunk() {
        let picked = |d: &usize| *d < 40 || d.is_power_of_two() || (d + 1).is_power_of_two() || d % 397 == 0;
        for dist in (1..CHUNK / 2).filter(picked) {
            let mut src = noise(dist, dist as u32);
            while src.len() < (2 * dist + 50).min(CHUNK) {
                let v = src[src.len() - dist];
                src.push(v);
            }
            chunk_roundtrip(&src);
        }
    }

    #[test]
    fn beats_the_original_encoder() {
        for (name, src) in [("text", text(CHUNK, 1)), ("text small", text(1500, 2)), ("picture", picture(CHUNK))] {
            let c = chunk_roundtrip(&src);
            let ours = (c.len() - 12) * 8;
            let theirs = (greedy_bits(&src) / 32 * 4 + 4) * 8;
            assert!(ours <= theirs, "{name}: {ours} bits, original way {theirs}");
        }
    }

    /// 8-bit picture rows: gradients with noise in the low bits.
    fn picture(len: usize) -> Vec<u8> {
        let n = noise(len, 5);
        (0..len).map(|i| ((i % 64) as u8 * 3 / 2 + (i / 64) as u8) ^ (n[i] & 1)).collect()
    }

    #[test]
    fn decode_known_streams() {
        // Stored, XORed (as the original encoder stores short inputs).
        let mut c = vec![];
        for v in [3u32, STORED | XORED, 0] {
            c.extend_from_slice(&v.to_le_bytes());
        }
        c.extend_from_slice(&[b'a' ^ 0x35, b'b' ^ 0x35, b'c' ^ 0x35]);
        let mut out = [0u8; 3];
        decode_chunk(&c, &mut out).unwrap();
        assert_eq!(&out, b"abc");
        // Packed, size 5, widths 0,1,...: literal 'A', then class 0 (width 0: offset 0) length 4 (field 2 bits = 2).
        let classes = 0x1111_1110u32;
        let mut v: u32 = 0;
        let mut at = 0;
        for (value, k) in [(0u32, 1u32), (0x41, 8), (1, 1), (0, 3), (2, 2)] {
            v |= value << at;
            at += k;
        }
        let mut c = vec![];
        for x in [5u32, 0, classes, v] {
            c.extend_from_slice(&x.to_le_bytes());
        }
        let mut out = [0u8; 5];
        decode_chunk(&c, &mut out).unwrap();
        assert_eq!(&out, b"AAAAA");
        // The same stream as an entry.
        let mut e = 5u32.to_le_bytes().to_vec();
        e.extend_from_slice(&(c.len() as u32).to_le_bytes());
        e.extend_from_slice(&c);
        assert_eq!(decode(&e, 100).unwrap(), b"AAAAA");
        assert!(decode(&e, 4).is_err());
    }

    #[test]
    fn packed_chunks_end_with_the_dword_the_original_fetches() {
        // bits / 32 full dwords and one more: the partly used one, or a zero one after a stream that fills its last.
        for seed in 0..200 {
            let src = text(100 + seed as usize * 7, seed);
            let c = encode_chunk(&src);
            if u32_at(&c, 4).unwrap() & STORED != 0 {
                continue;
            }
            let t = u32_at(&c, 8).unwrap();
            let mut s = Scratch::default();
            find_matches(&src, &mut s);
            let width: Vec<u8> = (0..8).scan(0u8, |w, i| {
                *w += (t >> (4 * i) & 0xf) as u8;
                Some(*w)
            }).collect();
            let bits = parse(src.len(), &Table::new(width.try_into().unwrap()).unwrap(), &mut s) as usize;
            assert_eq!(c.len() - 12, bits / 32 * 4 + 4, "seed {seed}: {bits} bits");
        }
    }

    #[test]
    fn chunks_decode_one_by_one() {
        let src = text(4 * CHUNK + 321, 9);
        let e = encode(&src).unwrap();
        let (size, list) = chunks(&e, usize::MAX).unwrap();
        assert_eq!((size, list.len()), (src.len(), 5));
        for (i, at) in list.into_iter().enumerate().rev() {
            let want = &src[i * CHUNK..src.len().min((i + 1) * CHUNK)];
            let mut out = vec![0u8; want.len()];
            decode_chunk(&e[at], &mut out).unwrap();
            assert_eq!(out, want, "chunk {i}");
        }
        assert!(chunks(&e[..e.len() - 1], usize::MAX).is_err());
        assert!(chunks(&e, src.len() - 1).is_err());
    }

    #[test]
    fn broken_entries_are_refused() {
        let src = text(3 * CHUNK, 3);
        let e = encode(&src).unwrap();
        for cut in [0, 3, 4, 7, 8, 20, e.len() / 2, e.len() - 1] {
            assert!(decode(&e[..cut], usize::MAX).is_err(), "cut at {cut}");
        }
        // Garbage does not panic.
        for seed in 0..200 {
            let mut junk = noise(300, seed);
            junk[..4].copy_from_slice(&(100 + seed).to_le_bytes());
            junk[4..8].copy_from_slice(&292u32.to_le_bytes());
            junk[8..12].copy_from_slice(&(100 + seed).to_le_bytes());
            junk[12..16].copy_from_slice(&(seed & 0x3fff_ffff).to_le_bytes());
            let _ = decode(&junk, usize::MAX);
        }
        // A match before the start of the chunk.
        let mut c = vec![];
        // Flag 1, class 0, offset 0 (width 1), length field 0: a match of 2 at the first byte.
        for x in [4u32, 0, 0x1111_1111, 1] {
            c.extend_from_slice(&x.to_le_bytes());
        }
        assert!(decode_chunk(&c, &mut [0u8; 4]).is_err());
    }
}
