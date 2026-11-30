//! Bytes a decoder reads: a file on disk (streams) or a memory image (samples), read at any offset.
//!
//! File reads go through a window of [`WINDOW`] bytes: the frame scans at open read a few bytes per frame, the
//! decoders whole frames in order; both stay inside the window most of the time.

use std::io::{Read, Seek, SeekFrom};

/// Read-ahead window of a file source.
pub const WINDOW: usize = 64 << 10;

pub enum Source {
    Memory(Vec<u8>),
    File { file: std::fs::File, len: u64, window: Vec<u8>, at: u64 },
}

impl Source {
    pub fn memory(data: Vec<u8>) -> Self {
        Self::Memory(data)
    }

    pub fn file(file: std::fs::File) -> Option<Self> {
        let len = file.metadata().ok()?.len();
        Some(Self::File { file, len, window: Vec::new(), at: 0 })
    }

    pub fn len(&self) -> u64 {
        match self {
            Self::Memory(d) => d.len() as u64,
            Self::File { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fills `dest` from `offset`; fewer bytes only at the end of the data (or on a read error).
    pub fn read_at(&mut self, offset: u64, dest: &mut [u8]) -> usize {
        match self {
            Self::Memory(d) => {
                let start = offset.min(d.len() as u64) as usize;
                let n = dest.len().min(d.len() - start);
                dest[..n].copy_from_slice(&d[start..start + n]);
                n
            }
            Self::File { file, len, window, at } => {
                if offset >= *len {
                    return 0;
                }
                let want = dest.len().min((*len - offset) as usize);
                let inside = offset >= *at && offset + want as u64 <= *at + window.len() as u64;
                if !inside {
                    if want >= WINDOW {
                        return read_file(file, offset, &mut dest[..want]);
                    }
                    window.resize(WINDOW, 0);
                    let n = read_file(file, offset, window);
                    window.truncate(n);
                    *at = offset;
                }
                let start = (offset - *at) as usize;
                let n = want.min(window.len().saturating_sub(start));
                dest[..n].copy_from_slice(&window[start..start + n]);
                n
            }
        }
    }

    /// `n` bytes from `offset` (fewer at the end of the data).
    pub fn bytes(&mut self, offset: u64, n: usize) -> Vec<u8> {
        let mut v = vec![0u8; n];
        let got = self.read_at(offset, &mut v);
        v.truncate(got);
        v
    }

    /// Fixed-size read; None when the data ends before.
    pub fn array<const N: usize>(&mut self, offset: u64) -> Option<[u8; N]> {
        let mut a = [0u8; N];
        (self.read_at(offset, &mut a) == N).then_some(a)
    }
}

fn read_file(file: &mut std::fs::File, offset: u64, dest: &mut [u8]) -> usize {
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return 0;
    }
    let mut done = 0;
    while done < dest.len() {
        match file.read(&mut dest[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    done
}

/// Size of the ID3v2 tag at `offset` (header, body, footer); 0 = none.
pub fn id3v2_len(src: &mut Source, offset: u64) -> u64 {
    let Some(h) = src.array::<10>(offset) else { return 0 };
    if &h[..3] != b"ID3" || h[3] == 0xFF || h[4] == 0xFF || h[6..10].iter().any(|&b| b & 0x80 != 0) {
        return 0;
    }
    let body = h[6..10].iter().fold(0u64, |a, &b| a << 7 | u64::from(b));
    let footer = if h[5] & 0x10 != 0 { 10 } else { 0 };
    10 + body + footer
}

/// Start of the audio data: after every ID3v2 tag at the start.
pub fn skip_id3v2(src: &mut Source, mut offset: u64) -> u64 {
    loop {
        let n = id3v2_len(src, offset);
        if n == 0 || offset + n > src.len() {
            return offset;
        }
        offset += n;
    }
}

/// End of the audio data: before an ID3v1 tag and an APEv2 tag at the end.
pub fn trim_tail_tags(src: &mut Source, start: u64, mut end: u64) -> u64 {
    if end >= start + 128 {
        if let Some(t) = src.array::<3>(end - 128) {
            if &t == b"TAG" {
                end -= 128;
            }
        }
    }
    if end >= start + 32 {
        if let Some(f) = src.array::<32>(end - 32) {
            if &f[..8] == b"APETAGEX" {
                let size = u64::from(u32::from_le_bytes([f[12], f[13], f[14], f[15]]));
                let header = if u32::from_le_bytes([f[20], f[21], f[22], f[23]]) & 0x8000_0000 != 0 { 32 } else { 0 };
                if size + header <= end - start {
                    end -= size + header;
                }
            }
        }
    }
    end
}
