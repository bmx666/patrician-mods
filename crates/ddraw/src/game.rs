//! The running game (spec/ddraw.md §4): identification by the executable's link time, PE header / section reads and
//! the frame limiter rewrite. Everything but [`executable`] is host-testable.

/// Patrician II gets its own addresses and none of the Patrician3.exe hooks; every other program, including the SGL
/// test programs, keeps the Patrician III behaviour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Executable {
    Other,
    Patrician2,
    Patrician3,
}

/// Patrician3.exe of the GOG and Steam releases.
pub const PATRICIAN3_TIMESTAMP: u32 = 0x3f54_4d3c;
/// Patrician 2.exe.
pub const PATRICIAN2_TIMESTAMP: u32 = 0x3f1f_b3a2;

const MACHINE_I386: u16 = 0x14c;
const DOS_HEADER: usize = 64;
/// `PE\0\0` + `IMAGE_FILE_HEADER`.
const NT_PREFIX: usize = 24;
const SECTION_HEADER: usize = 40;

/// The parts of an i386 `IMAGE_FILE_HEADER` the renderer uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileHeader {
    pub timestamp: u32,
    sections: u16,
    /// Offset of the section table.
    table: usize,
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?))
}

/// The file header of a PE image (file bytes or mapped headers); `None` without DOS / NT signatures or for another
/// machine.
pub fn file_header(bytes: &[u8]) -> Option<FileHeader> {
    if bytes.len() < DOS_HEADER || u16_at(bytes, 0)? != 0x5a4d {
        return None;
    }
    let nt = u32_at(bytes, 0x3c)? as usize;
    let header = bytes.get(nt..)?;
    if u32_at(header, 0)? != 0x4550 || u16_at(header, 4)? != MACHINE_I386 {
        return None;
    }
    Some(FileHeader {
        timestamp: u32_at(header, 8)?,
        sections: u16_at(header, 6)?,
        table: nt.checked_add(NT_PREFIX)?.checked_add(u16_at(header, 20)? as usize)?,
    })
}

pub fn identify(timestamp: u32) -> Executable {
    match timestamp {
        PATRICIAN3_TIMESTAMP => Executable::Patrician3,
        PATRICIAN2_TIMESTAMP => Executable::Patrician2,
        _ => Executable::Other,
    }
}

/// Raw data of the section `name` (compared as `strncmp(.., 8)`) of the PE file `bytes` linked at `timestamp`; `None`
/// for another link time, a missing section or a table / section past the end of the file.
pub fn section<'a>(bytes: &'a [u8], timestamp: u32, name: &[u8]) -> Option<&'a [u8]> {
    let header = file_header(bytes).filter(|header| header.timestamp == timestamp)?;
    let name = &name[..name.len().min(8)];
    for index in 0..header.sections as usize {
        let entry = bytes.get(header.table + index * SECTION_HEADER..)?.get(..SECTION_HEADER)?;
        let raw = &entry[..8];
        if raw[..raw.iter().position(|&b| b == 0).unwrap_or(8)] != *name {
            continue;
        }
        let (size, start) = (u32_at(entry, 16)? as usize, u32_at(entry, 20)? as usize);
        return bytes.get(start..start.checked_add(size)?);
    }
    None
}

/// The running executable, read once: link time of the module loaded at its preferred base 0x400000.
#[cfg(windows)]
pub fn executable() -> Executable {
    use std::sync::OnceLock;
    static VALUE: OnceLock<Executable> = OnceLock::new();
    *VALUE.get_or_init(|| {
        // SAFETY: the process module is mapped; its headers lie in the first page, so `e_lfanew` is only followed
        // inside it.
        unsafe {
            let base = pcore::ffi::GetModuleHandleW(std::ptr::null()) as *const u8;
            if base as usize != 0x40_0000 {
                return Executable::Other;
            }
            let nt = (base.add(0x3c) as *const u32).read_unaligned() as usize;
            if nt > 0x1000 - NT_PREFIX {
                return Executable::Other;
            }
            let headers = std::slice::from_raw_parts(base, (nt + NT_PREFIX).max(DOS_HEADER));
            file_header(headers).map_or(Executable::Other, |header| identify(header.timestamp))
        }
    })
}

pub fn renderer_name(executable: Executable) -> &'static str {
    match executable {
        Executable::Patrician2 => "Patrician II D3D11 renderer",
        _ => "Patrician III D3D11 renderer",
    }
}

/// The frame limiter, run once per frame: if fewer than 20 ms passed since the previous frame it sleeps for the rest,
/// otherwise Sleep(1). Bytes: `cmp ecx, 20 / jae +0x18 / sub eax, esi / add eax, 20`.
pub const LIMITER_ORIGINAL: [u8; 10] = [0x83, 0xf9, 0x14, 0x73, 0x18, 0x2b, 0xc6, 0x83, 0xc0, 0x14];
const LIMITER_COMPARE: usize = 2;
const LIMITER_SLEEP: usize = 9;
pub const LIMITER_DEFAULT_MS: u8 = 20;

/// Limiter RVA: FUN_004a93c0 (Patrician II), FUN_004bd180 (otherwise).
pub fn limiter_rva(executable: Executable) -> usize {
    if executable == Executable::Patrician2 {
        0xa93e9
    } else {
        0xbd1a9
    }
}

/// Minimum frame time for `max_fps`: `None` = the original 20 ms, 0 = no wait, 10..=1000 = nearest millisecond;
/// other values are rejected.
pub fn frame_limit_ms(max_fps: Option<u32>) -> Option<u8> {
    match max_fps {
        None => Some(LIMITER_DEFAULT_MS),
        Some(0) => Some(0),
        Some(fps @ 10..=1000) => Some(((1000 + fps / 2) / fps) as u8),
        Some(_) => None,
    }
}

/// `current` limiter bytes rewritten to `milliseconds`; `None` when they differ from the original in more than the
/// two millisecond operands.
pub fn limiter_bytes(current: [u8; 10], milliseconds: u8) -> Option<[u8; 10]> {
    let mut bytes = current;
    bytes[LIMITER_COMPARE] = LIMITER_DEFAULT_MS;
    bytes[LIMITER_SLEEP] = LIMITER_DEFAULT_MS;
    if bytes != LIMITER_ORIGINAL {
        return None;
    }
    bytes[LIMITER_COMPARE] = milliseconds;
    bytes[LIMITER_SLEEP] = milliseconds;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DOS header, file header at 64, one `.rdata` section (4 bytes at 128).
    fn image(timestamp: u32, machine: u16) -> Vec<u8> {
        let mut bytes = vec![0u8; 132];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c] = 64;
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[68..70].copy_from_slice(&machine.to_le_bytes());
        bytes[70] = 1;
        bytes[72..76].copy_from_slice(&timestamp.to_le_bytes());
        bytes[88..94].copy_from_slice(b".rdata");
        bytes[104] = 4;
        bytes[108] = 128;
        bytes[128..].copy_from_slice(&[1, 2, 3, 4]);
        bytes
    }

    #[test]
    fn headers_and_identity() {
        let p3 = image(PATRICIAN3_TIMESTAMP, MACHINE_I386);
        let header = file_header(&p3).unwrap();
        assert_eq!(identify(header.timestamp), Executable::Patrician3);
        assert_eq!(identify(PATRICIAN2_TIMESTAMP), Executable::Patrician2);
        assert_eq!(identify(0), Executable::Other);
        assert_eq!(file_header(&image(PATRICIAN3_TIMESTAMP, 0x8664)), None);
        assert_eq!(file_header(&p3[..80]), None);
        let mut no_mz = p3.clone();
        no_mz[0] = 0;
        assert_eq!(file_header(&no_mz), None);
        assert_eq!(renderer_name(Executable::Patrician2), "Patrician II D3D11 renderer");
        assert_eq!(renderer_name(Executable::Other), "Patrician III D3D11 renderer");
    }

    #[test]
    fn sections() {
        let bytes = image(7, MACHINE_I386);
        assert_eq!(section(&bytes, 7, b".rdata"), Some(&[1, 2, 3, 4][..]));
        assert_eq!(section(&bytes, 8, b".rdata"), None);
        assert_eq!(section(&bytes, 7, b".text"), None);
        let mut truncated = bytes.clone();
        truncated[104] = 5;
        assert_eq!(section(&truncated, 7, b".rdata"), None);
        let mut eight = bytes.clone();
        eight[88..96].copy_from_slice(b"abcdefgh");
        assert_eq!(section(&eight, 7, b"abcdefghi"), Some(&[1, 2, 3, 4][..]));
    }

    #[test]
    fn frame_limit() {
        assert_eq!(frame_limit_ms(None), Some(20));
        assert_eq!(frame_limit_ms(Some(0)), Some(0));
        assert_eq!(frame_limit_ms(Some(10)), Some(100));
        assert_eq!(frame_limit_ms(Some(60)), Some(17));
        assert_eq!(frame_limit_ms(Some(144)), Some(7));
        assert_eq!(frame_limit_ms(Some(1000)), Some(1));
        assert_eq!(frame_limit_ms(Some(9)), None);
        assert_eq!(frame_limit_ms(Some(1001)), None);
        assert_eq!(limiter_rva(Executable::Patrician2), 0xa93e9);
        assert_eq!(limiter_rva(Executable::Patrician3), 0xbd1a9);
    }

    #[test]
    fn limiter_rewrite() {
        let patched = limiter_bytes(LIMITER_ORIGINAL, 7).unwrap();
        assert_eq!(patched, [0x83, 0xf9, 7, 0x73, 0x18, 0x2b, 0xc6, 0x83, 0xc0, 7]);
        assert_eq!(limiter_bytes(patched, 20), Some(LIMITER_ORIGINAL));
        let mut other = LIMITER_ORIGINAL;
        other[3] = 0x72;
        assert_eq!(limiter_bytes(other, 7), None);
    }
}
