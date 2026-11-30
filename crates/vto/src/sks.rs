//! The `.sks` video file (`SK10`) and the playback clock of `SKDN_RenderVideoFrame`, without Win32 calls, so both
//! can be tested on any host (`cargo test -p vto --target <host>`).
//!
//! File layout (little-endian dwords):
//!
//! | Offset | Contents |
//! |---|---|
//! | 0 | `"SK10"` |
//! | 4, 8, 12, 16 | width, height, frames per second, frame count `n` |
//! | 20, 24, 28 | 0 (reserved) |
//! | 32 | `n + 1` pairs `(offset, size)`: frame `i` = `size` bytes at `offset`; the last pair = (file size, filler) |
//! | 40 + 8n | the frames: one JFIF JPEG stream each |
//!
//! All 89 files of both games: 400 x 300, 15 fps, baseline JPEG 4:2:0, frames stored back to back, no sound.

/// `"SK10"`.
pub const MAGIC: u32 = u32::from_le_bytes(*b"SK10");
/// Size of the fixed header (the part the original reads first and `SKDN_GetVideoInfos` returns).
pub const HEADER: usize = 32;

/// `SKDN_StartVideo` flag: start over at the first frame after the last one.
pub const LOOP: u32 = 1;
/// Set by `SKDN_StartVideo` on every video (meaning unknown, kept for `SKDN_GetVideoInfos`).
pub const STARTED: u32 = 2;
/// `SKDN_StartVideo` flag: decode the current frame again even when it is the one shown last.
pub const REDRAW: u32 = 4;

/// Results of `SKDN_RenderVideoFrame`, as the original returns them. The games only test for [`END`].
pub const DRAWN: i32 = 0;
/// Nothing drawn: no texture lock, a bad frame or not started.
pub const NOT_DRAWN: i32 = 1;
/// The frame due is the one shown last; nothing drawn.
pub const SAME: i32 = 50;
/// The last frame of a video without [`LOOP`] is due (drawn now or before).
pub const END: i32 = 100;

fn dword(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

/// A whole `.sks` file in memory.
pub struct Video {
    data: Vec<u8>,
    /// The 8 header dwords.
    pub header: [u32; 8],
    /// Milliseconds per frame (`1000 / fps`, integer, as the original).
    pub frame_ms: u32,
}

impl Video {
    /// Checks the header and the frame table; `None` for anything the original cannot play (it would also divide by
    /// zero for 0 fps). Frame contents are checked when they are drawn.
    pub fn parse(data: Vec<u8>) -> Option<Video> {
        if data.len() < HEADER {
            return None;
        }
        let mut header = [0u32; 8];
        for (i, h) in header.iter_mut().enumerate() {
            *h = dword(&data, 4 * i);
        }
        let [magic, width, height, fps, frames, ..] = header;
        if magic != MAGIC || width == 0 || height == 0 || !(1..=1000).contains(&fps) || frames == 0 {
            return None;
        }
        let table_end = (frames as u64 + 1) * 8 + HEADER as u64;
        if table_end > data.len() as u64 {
            return None;
        }
        Some(Video { data, header, frame_ms: 1000 / fps })
    }

    pub fn width(&self) -> u32 {
        self.header[1]
    }

    pub fn height(&self) -> u32 {
        self.header[2]
    }

    pub fn frames(&self) -> u32 {
        self.header[4]
    }

    /// The JPEG stream of frame `index`, `None` when its table entry points outside the file.
    pub fn frame(&self, index: u32) -> Option<&[u8]> {
        if index >= self.frames() {
            return None;
        }
        let at = HEADER + 8 * index as usize;
        let (offset, size) = (dword(&self.data, at) as usize, dword(&self.data, at + 4) as usize);
        let end = offset.checked_add(size)?;
        (size != 0 && end <= self.data.len()).then(|| &self.data[offset..end])
    }
}

/// What `SKDN_RenderVideoFrame` does at a given time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Decode frame `index` of the file into the texture; `last` = the final frame of a video without [`LOOP`].
    Draw { index: u32, last: bool },
    /// Return this result without drawing.
    Done(i32),
}

/// Playback state of one video between `SKDN_StartVideo` and `SKDN_CloseVideo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    /// `SKDN_StartVideo` flags | [`STARTED`]; 0 before the start.
    pub flags: u32,
    /// `timeGetTime` at the start.
    pub start: u32,
    /// Frame number (counted from the start, not wrapped by [`LOOP`]) shown last, -1 = none.
    pub shown: i32,
    /// Frames skipped because they were due while an earlier one was shown.
    pub dropped: i32,
}

impl Clock {
    pub const IDLE: Clock = Clock { flags: 0, start: 0, shown: -1, dropped: 0 };

    pub fn start(flags: u32, now: u32) -> Clock {
        Clock { flags: flags | STARTED, start: now, shown: -1, dropped: 0 }
    }

    /// The frame due at `now` (`timeGetTime`), as the original computes it: elapsed milliseconds (wrapping, signed)
    /// / `frame_ms`, the last frame held once a video without [`LOOP`] is over. Updates `shown` and `dropped`.
    ///
    /// The original also subtracts a pause time and moves the start when it lags more than 2 frames behind a frame
    /// counter; both values are only ever set to 0, so that branch never runs and is left out.
    pub fn step(&mut self, now: u32, frame_ms: u32, frames: u32) -> Step {
        if self.flags == 0 {
            return Step::Done(NOT_DRAWN);
        }
        let frame_ms = frame_ms.max(1) as i32;
        let mut due = (now.wrapping_sub(self.start) as i32 / frame_ms).max(0);
        let mut last = false;
        if self.flags & LOOP == 0 && due >= frames as i32 {
            due = frames as i32 - 1;
            last = true;
        }
        let skipped = due.wrapping_sub(self.shown).wrapping_sub(1);
        if skipped > 0 {
            self.dropped = self.dropped.wrapping_add(skipped);
        }
        let same = skipped < 0 && self.flags & REDRAW == 0;
        self.shown = due;
        if same {
            return Step::Done(if last { END } else { SAME });
        }
        Step::Draw { index: due as u32 % frames, last }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(frames: &[&[u8]]) -> Vec<u8> {
        let n = frames.len() as u32;
        let mut out = Vec::new();
        for v in [MAGIC, 400, 300, 15, n, 0, 0, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let mut at = 40 + 8 * n;
        for f in frames {
            out.extend_from_slice(&at.to_le_bytes());
            out.extend_from_slice(&(f.len() as u32).to_le_bytes());
            at += f.len() as u32;
        }
        out.extend_from_slice(&at.to_le_bytes());
        out.extend_from_slice(&0xcdcd_cdcdu32.to_le_bytes());
        for f in frames {
            out.extend_from_slice(f);
        }
        out
    }

    #[test]
    fn parses_header_and_frames() {
        let v = Video::parse(file(&[b"ab", b"cde"])).unwrap();
        assert_eq!((v.width(), v.height(), v.frames(), v.frame_ms), (400, 300, 2, 66));
        assert_eq!(v.frame(0), Some(&b"ab"[..]));
        assert_eq!(v.frame(1), Some(&b"cde"[..]));
        assert_eq!(v.frame(2), None);
    }

    #[test]
    fn rejects_bad_files() {
        assert!(Video::parse(vec![0; 16]).is_none());
        let mut f = file(&[b"ab"]);
        f[0] = b'X';
        assert!(Video::parse(f).is_none());
        let mut f = file(&[b"ab"]);
        f[12] = 0; // 0 fps
        assert!(Video::parse(f).is_none());
        let f = file(&[b"ab"]);
        assert!(Video::parse(f[..40].to_vec()).is_none()); // table cut
        let mut f = file(&[b"ab"]);
        f[36] = 0xff; // frame size past the end
        assert_eq!(Video::parse(f).unwrap().frame(0), None);
    }

    #[test]
    fn clock_plays_once_and_ends() {
        let mut c = Clock::start(0, 1000);
        assert_eq!(c.step(1000, 66, 3), Step::Draw { index: 0, last: false });
        assert_eq!(c.step(1010, 66, 3), Step::Done(SAME));
        assert_eq!(c.step(1000 + 66 * 2, 66, 3), Step::Draw { index: 2, last: false });
        assert_eq!(c.dropped, 1);
        assert_eq!(c.step(1000 + 66 * 9, 66, 3), Step::Done(END));
    }

    #[test]
    fn clock_loops_and_redraws() {
        let mut c = Clock::start(LOOP | REDRAW, u32::MAX - 10);
        assert_eq!(c.step(u32::MAX - 10, 66, 3), Step::Draw { index: 0, last: false });
        assert_eq!(c.step(u32::MAX - 5, 66, 3), Step::Draw { index: 0, last: false });
        assert_eq!(c.step(66 * 4 - 11, 66, 3), Step::Draw { index: 1, last: false });
    }

    #[test]
    fn clock_before_start_and_in_the_past() {
        let mut idle = Clock::IDLE;
        assert_eq!(idle.step(5, 66, 3), Step::Done(NOT_DRAWN));
        let mut c = Clock::start(0, 1000);
        assert_eq!(c.step(900, 66, 3), Step::Draw { index: 0, last: false });
    }
}
