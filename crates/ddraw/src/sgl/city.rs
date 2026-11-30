//! City view bindings of the executables (`memory_texture.cpp`, spec/ddraw.md §4): the City Map bottom band patch
//! (Patrician III) and the city water effect on the GPU (Patrician II and III).

use super::api::{debug, lock, unimplemented, State};
use super::{nonempty, water_tiles};
use crate::compositor::Clip;
use crate::game::{self, Executable};
use crate::resolution::hook;
use crate::screen::PixelRect;
use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

#[repr(C)]
#[derive(Default)]
struct MemoryInfo {
    base: usize,
    allocation_base: usize,
    allocation_protect: u32,
    region_size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

const MEM_COMMIT: u32 = 0x1000;

#[link(name = "kernel32")]
extern "system" {
    fn VirtualQuery(address: *const c_void, info: *mut MemoryInfo, size: usize) -> usize;
}

/// `size` bytes at `address` lie in committed memory.
fn committed(address: usize, size: usize) -> bool {
    let mut info = MemoryInfo::default();
    // SAFETY: writes one `MemoryInfo`.
    let written = unsafe { VirtualQuery(address as *const c_void, &mut info, size_of::<MemoryInfo>()) };
    written == size_of::<MemoryInfo>() && info.state == MEM_COMMIT && info.base + info.region_size >= address + size
}

fn patrician2() -> bool {
    game::executable() == Executable::Patrician2
}

// --- City Map bottom band ------------------------------------------------------------------------------------------

static CITY_VERIFIED: AtomicBool = AtomicBool::new(false);

/// Patrician3.exe at its preferred base with the City Map scroll code in place. Patrician II has its own executable:
/// none of the Patrician3.exe patches apply.
pub(super) fn verify_executable() {
    const ADDRESS: usize = 0x59_2fcf;
    const ORIGINAL: [u8; 39] = [
        0x6a, 0xfd, 0xe8, 0xea, 0x89, 0xf2, 0xff, 0x6a, 0xfd, 0xe8, 0xd3, 0x89, 0xf2, 0xff, 0x8b, 0x44, //
        0x24, 0x18, 0x8b, 0x4c, 0x24, 0x1c, 0x8b, 0x54, 0x24, 0x20, 0x6a, 0x04, 0x57, 0x53, 0x55, 0x50, //
        0x51, 0x52, 0xe8, 0x5a, 0x83, 0xf2, 0xff,
    ];
    if patrician2() {
        return;
    }
    // SAFETY: module handle query of the process.
    if unsafe { pcore::ffi::GetModuleHandleW(core::ptr::null()) } as usize != 0x40_0000
        || !committed(ADDRESS, ORIGINAL.len())
    {
        return;
    }
    // SAFETY: committed memory (checked).
    let code = unsafe { core::slice::from_raw_parts(ADDRESS as *const u8, ORIGINAL.len()) };
    CITY_VERIFIED.store(code == ORIGINAL, Relaxed);
}

/// One replaced instruction sequence: same registers, the band end one larger.
struct Site {
    address: usize,
    original: &'static [u8],
    replacement: &'static [u8],
}

/// City Map bottom band (R2). Three City Map passes in Patrician3.exe walk tile rows, 11 pixels apart, down to the
/// bottom of the view and then through a band below it. From each band cell they also step further down to cells whose
/// sprites reach up into the view: 0x590F30 renders the ground and terrain objects into the map buffer, 0x591440 draws
/// buildings and walls, and 0x590100 is the third pass with the same structure. Each band ends at view bottom +
/// [view+0x514] = 21 pixels, which holds two rows (one of each parity) unless the view height is 1 modulo 11. The
/// 2560x1440 City Map view is 1398 = 11 * 127 + 1 pixels high, so one row parity below the bottom edge was skipped:
/// every other column of mountains, buildings and walls entering at the bottom was never drawn, and scrolling carried
/// those gaps up through the picture. Each band end, at loop entry and at the loop's back edge, is widened to 22
/// pixels. That always covers exactly two rows, so no row is visited twice at any view height.
const SITES: [Site; 6] = [
    // 0x590100 pass, entry: mov eax,[esi+18]; mov ebp,[esi+514]; mov ebx,[esi+30]; add eax,ebp; add eax,ebx
    // -> mov ebp,[esi+514]; mov ebx,[esi+30]; lea eax,[ebp+ebx+1]; add eax,[esi+18]
    Site {
        address: 0x59_0233,
        original: &[0x8b, 0x46, 0x18, 0x8b, 0xae, 0x14, 0x05, 0, 0, 0x8b, 0x5e, 0x30, 0x03, 0xc5, 0x03, 0xc3],
        replacement: &[0x8b, 0xae, 0x14, 0x05, 0, 0, 0x8b, 0x5e, 0x30, 0x8d, 0x44, 0x1d, 0x01, 0x03, 0x46, 0x18],
    },
    // 0x590100 pass, back edge: mov ecx,[esi+18]; lea eax,[eax+ebx*4]; mov ebx,[esi+30]; add ecx,ebp; xor dl,1;
    // add ecx,ebx -> lea eax,[eax+ebx*4]; mov ebx,[esi+30]; xor dl,1; lea ecx,[ebp+ebx+1]; add ecx,[esi+18]
    Site {
        address: 0x59_04d1,
        original: &[0x8b, 0x4e, 0x18, 0x8d, 0x04, 0x98, 0x8b, 0x5e, 0x30, 0x03, 0xcd, 0x80, 0xf2, 0x01, 0x03, 0xcb],
        replacement: &[0x8d, 0x04, 0x98, 0x8b, 0x5e, 0x30, 0x80, 0xf2, 0x01, 0x8d, 0x4c, 0x1d, 0x01, 0x03, 0x4e, 0x18],
    },
    // Ground pass, entry: mov edx,[esi+30]; mov ebp,[esi+514]; mov edi,[esi+18]; add edx,ebp; add edx,edi
    // -> mov ebp,[esi+514]; mov edi,[esi+18]; lea edx,[ebp+edi+1]; add edx,[esi+30]
    Site {
        address: 0x59_1039,
        original: &[0x8b, 0x56, 0x30, 0x8b, 0xae, 0x14, 0x05, 0, 0, 0x8b, 0x7e, 0x18, 0x03, 0xd5, 0x03, 0xd7],
        replacement: &[0x8b, 0xae, 0x14, 0x05, 0, 0, 0x8b, 0x7e, 0x18, 0x8d, 0x54, 0x3d, 0x01, 0x03, 0x56, 0x30],
    },
    // Ground pass, back edge: mov edx,[esi+30]; lea ebx,[ebx+ecx*4]; mov cl,[esp+13]; add edx,ebp; xor cl,1;
    // add edx,edi -> lea ebx,[ebx+ecx*4]; mov cl,[esp+13]; xor cl,1; lea edx,[ebp+edi+1]; add edx,[esi+30]
    Site {
        address: 0x59_12bd,
        original: &[
            0x8b, 0x56, 0x30, 0x8d, 0x1c, 0x8b, 0x8a, 0x4c, 0x24, 0x13, 0x03, 0xd5, 0x80, 0xf1, 0x01, 0x03, 0xd7,
        ],
        replacement: &[
            0x8d, 0x1c, 0x8b, 0x8a, 0x4c, 0x24, 0x13, 0x80, 0xf1, 0x01, 0x8d, 0x54, 0x3d, 0x01, 0x03, 0x56, 0x30,
        ],
    },
    // Building pass, entry: mov ecx,[esi+30]; mov eax,[esi+514]; mov ebx,[esi+18]; add ecx,eax; add ecx,ebx
    // -> mov eax,[esi+514]; mov ebx,[esi+18]; lea ecx,[eax+ebx+1]; add ecx,[esi+30]
    Site {
        address: 0x59_1611,
        original: &[0x8b, 0x4e, 0x30, 0x8b, 0x86, 0x14, 0x05, 0, 0, 0x8b, 0x5e, 0x18, 0x03, 0xc8, 0x03, 0xcb],
        replacement: &[0x8b, 0x86, 0x14, 0x05, 0, 0, 0x8b, 0x5e, 0x18, 0x8d, 0x4c, 0x18, 0x01, 0x03, 0x4e, 0x30],
    },
    // Building pass, back edge: mov eax,[esi+30]; xor dl,1; add eax,ecx; mov [esp+14],edi; add eax,ebx
    // -> lea eax,[ecx+ebx+1]; add eax,[esi+30]; xor dl,1; mov [esp+14],edi
    Site {
        address: 0x59_1940,
        original: &[0x8b, 0x46, 0x30, 0x80, 0xf2, 0x01, 0x03, 0xc1, 0x89, 0x7c, 0x24, 0x14, 0x03, 0xc3],
        replacement: &[0x8d, 0x44, 0x19, 0x01, 0x03, 0x46, 0x30, 0x80, 0xf2, 0x01, 0x89, 0x7c, 0x24, 0x14],
    },
];

/// Applies [`SITES`] once, after [`verify_executable`] and only when every site holds its original bytes.
pub(super) fn patch_bottom_band() {
    static ATTEMPTED: AtomicBool = AtomicBool::new(false);
    if !CITY_VERIFIED.load(Relaxed) || ATTEMPTED.swap(true, Relaxed) {
        return;
    }
    // SAFETY: the verified executable's code section holds every site.
    let matches = SITES.iter().all(|s| unsafe { pcore::mem::bytes(s.address as u32, s.original.len()) } == s.original);
    if !matches {
        debug("Patrician III D3D11: City Map bottom band patch skipped (unexpected executable)\n");
        return;
    }
    for site in &SITES {
        // SAFETY: as above; same length as the original sequence.
        if unsafe { pcore::mem::write(site.address as u32, site.replacement) }.is_err() {
            return;
        }
    }
}

// --- water effect --------------------------------------------------------------------------------------------------

/// City water effect. Once per frame the city view (Patrician III 0x588960) locks the offscreen surface (handle -4,
/// flags 3) and calls the effect (0x59e8e0), which redraws its listed 8x8 water tiles in place from displaced pixels of
/// the same surface. A whole-surface lock costs a full readback (waiting for the GPU) and a full upload per frame.
/// With this binding the lock defers synchronization and the effect runs on the GPU with the original's in-place write
/// order, so the CPU never waits for the GPU. When the GPU pass cannot run, the original runs on the CPU after a
/// readback of the tiles plus the largest displacement, and the tiles it wrote are uploaded. Patrician 2.exe has the
/// same effect function (0x56c0d0) instruction for instruction, apart from the address of its saturation table, and
/// the same lock, effect call and unlock in its city view (0x555f78 to 0x555fc4).
#[derive(Default)]
pub(super) struct Water {
    pub(super) installed: bool,
    pub(super) lock_deferred: bool,
    pub(super) deferred_texture: usize,
    /// Clipped tiles of the current call and their grid keys; kept to reuse the allocations.
    tiles: Vec<PixelRect>,
    keys: Vec<u32>,
    clips: Vec<Clip>,
}

struct Addresses {
    /// Return address of the effect's `sgl_LockTexture` call.
    lock_return: usize,
    /// The game's `sgl_LockTexture` stub called right before `lock_return`.
    lock_stub: usize,
    call_site: usize,
    function: usize,
    /// The colour channels go through a saturation table indexed from -255 to 510.
    saturation_table: usize,
}

fn addresses() -> Addresses {
    if patrician2() {
        Addresses {
            lock_return: 0x55_5f7d,
            lock_stub: 0x4a_7d20,
            call_site: 0x55_5fbd,
            function: 0x56_c0d0,
            saturation_table: 0x75_2d3f,
        }
    } else {
        Addresses {
            lock_return: 0x58_89e7,
            lock_stub: 0x4b_bb00,
            call_site: 0x58_8a25,
            function: 0x59_e8e0,
            saturation_table: 0x6e_52c7,
        }
    }
}

pub(super) fn lock_return() -> usize {
    addresses().lock_return
}

// Effect object: width and height at +4 and +8, height bytes at +0x24 in rows of width + 2 bytes, tile list count at
// +0x2c and (x, y) shorts every 8 bytes from +0x34, clamp tables at +0xbbb8 (x, byte offsets) and +0xbbbc (y, row
// offsets) with the pitch they were built for at +0xbbc0, pixel offsets at +0xbbc4 and +0xbbc8.
const WIDTH: usize = 0x4;
const HEIGHT: usize = 0x8;
const HEIGHTS: usize = 0x24;
const TILE_COUNT: usize = 0x2c;
const TILE_LIST: usize = 0x34;
const TABLE_X: usize = 0xbbb8;
const TABLE_Y: usize = 0xbbbc;
const TABLE_PITCH: usize = 0xbbc0;
const OFFSET_X: usize = 0xbbc4;
const OFFSET_Y: usize = 0xbbc8;
/// Height differences of -255..255 displace reads by at most 126 pixels horizontally and 127 vertically.
const READ_MARGIN: i32 = 128;

/// # Safety
/// `object + offset` readable.
unsafe fn read<T: Copy>(object: *const u8, offset: usize) -> T {
    (object.add(offset) as *const T).read_unaligned()
}

/// The GPU pass computes the clamp tables and the saturation table instead of reading them; it runs only while the
/// game's tables hold those values for this call.
///
/// # Safety
/// `object`: the effect object.
unsafe fn tables_match(object: *const u8, width: i32, height: i32, pitch: i32) -> bool {
    static SATURATION_MATCHES: AtomicBool = AtomicBool::new(false);
    if !SATURATION_MATCHES.load(Relaxed) {
        let table = addresses().saturation_table as *const u8;
        if (-255..=510).any(|value: isize| *table.offset(value) != value.clamp(0, 255) as u8) {
            return false;
        }
        SATURATION_MATCHES.store(true, Relaxed);
    }
    if width <= 0 || height <= 0 || read::<i32>(object, TABLE_PITCH) != pitch {
        return false;
    }
    let table_x = read::<u32>(object, TABLE_X) as usize as *const i32;
    let table_y = read::<u32>(object, TABLE_Y) as usize as *const i32;
    if table_x.is_null() || table_y.is_null() {
        return false;
    }
    // Entries 0..254 hold positions -255..-1; position p is at p + 255, up to width + 254 (height + 254 for rows).
    let (w, h) = (width as usize, height as usize);
    let x = |i: usize| *table_x.add(i);
    let y = |i: usize| *table_y.add(i);
    x(0) == 0
        && x(254) == 0
        && x(255) == 0
        && x(255 + w - 1) == (width - 1) * 4
        && x(255 + w + 254) == (width - 1) * 4
        && y(0) == 0
        && y(254) == 0
        && y(255) == 0
        && y(255 + h - 1) == (height - 1) * pitch
        && y(255 + h + 254) == (height - 1) * pitch
}

fn clip(r: PixelRect) -> Clip {
    Clip { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

type Effect = unsafe extern "fastcall" fn(*mut u8, *mut c_void, *mut u8, i32, i32, *const PixelRect, i32);

/// Replaces the effect call (`fastcall`: the object in ecx, an unused edx).
unsafe extern "fastcall" fn water_effect(object: *mut u8, unused: *mut c_void, pixels: *mut u8, offset_x: i32, offset_y: i32,
    bounds: *const PixelRect, pitch: i32) {
    let mut written = PixelRect::default();
    let mut partial = false;
    {
        let mut state = lock();
        let State { textures, renderer, water, .. } = &mut *state;
        let texture = if water.lock_deferred { textures.get_mut(&water.deferred_texture) } else { None };
        if let (Some(texture), false, Some(&bounds)) = (texture, object.is_null(), bounds.as_ref()) {
            let count = read::<i32>(object, TILE_COUNT);
            let (shift_x, shift_y) = (read::<i32>(object, OFFSET_X), read::<i32>(object, OFFSET_Y));
            // The GPU pass needs every written pixel once: a tile listed twice is rewritten from its own output.
            let mut listed = count <= 1 << 20;
            let list = (0..count.clamp(0, 1 << 20) as usize).map(|i| {
                let tile = object.add(TILE_LIST + i * 8);
                ((tile as *const i16).read_unaligned(), (tile.add(2) as *const i16).read_unaligned())
            });
            written = water_tiles(list, (shift_x + offset_x, shift_y + offset_y), bounds, &mut water.tiles,
                &mut water.keys, &mut listed);
            let image = &texture.image;
            let (width, height) = (read::<i32>(object, WIDTH), read::<i32>(object, HEIGHT));
            let heights = read::<u32>(object, HEIGHTS) as usize as *const u8;
            // h(x, y) is heights[(y + shift_y + offset_y) * (width + 2) + x + shift_x + offset_x].
            let height_row = i64::from(written.top) + i64::from(shift_y) + i64::from(offset_y);
            let height_column = i64::from(written.left) + i64::from(shift_x) + i64::from(offset_x);
            if nonempty(written)
                && listed
                && !heights.is_null()
                && pixels.cast_const() == image.pixels.as_ptr()
                && pitch > 0
                && pitch as u32 == image.pitch
                && height_row >= 0
                && height_column >= 0
                && tables_match(object, width, height, pitch)
            {
                let row = width as usize + 2;
                let start = heights.add(height_row as usize * row + height_column as usize);
                let len = (written.bottom - written.top) as usize * row + (written.right - written.left) as usize + 1;
                let heights = core::slice::from_raw_parts(start, len);
                water.clips.clear();
                water.clips.extend(water.tiles.iter().map(|&t| clip(t)));
                if renderer
                    .draw_water(water.deferred_texture, image, &water.clips, clip(written), heights, width as u32 + 2,
                        width as u32, height as u32)
                    .is_ok()
                {
                    water.lock_deferred = false;
                    return;
                }
            }
            partial = true;
            if nonempty(written) {
                let region = Clip {
                    left: written.left.saturating_sub(READ_MARGIN),
                    top: written.top.saturating_sub(READ_MARGIN),
                    right: written.right.saturating_add(READ_MARGIN),
                    bottom: written.bottom.saturating_add(READ_MARGIN),
                };
                if renderer.synchronize_region_to_cpu(water.deferred_texture, &mut texture.image, region).is_err() {
                    unimplemented("water effect: D3D11 region readback");
                }
            }
        }
    }
    let original: Effect = core::mem::transmute(addresses().function);
    original(object, unused, pixels, offset_x, offset_y, bounds, pitch);
    if !partial {
        return;
    }
    let mut state = lock();
    let State { textures, renderer, water, .. } = &mut *state;
    if let Some(texture) = textures.get(&water.deferred_texture) {
        if nonempty(written) && renderer.upload_region(water.deferred_texture, &texture.image, clip(written)).is_err() {
            unimplemented("water effect: D3D11 region upload");
        }
    }
    water.lock_deferred = false;
}

/// Redirects the effect call after checking both call sites: Patrician III needs the bound (verified) executable,
/// Patrician II its own executable with both sites committed.
pub(super) fn install_water(state: &mut State) {
    if state.water.installed {
        return;
    }
    let a = addresses();
    let bound = if patrician2() {
        committed(a.lock_return - 5, 5) && committed(a.call_site, 5)
    } else {
        hook::active()
    };
    if !bound {
        return;
    }
    // SAFETY: committed code of the checked executable.
    let (call, lock_call) =
        unsafe { (pcore::mem::bytes(a.call_site as u32, 5), pcore::mem::bytes(a.lock_return as u32 - 5, 5)) };
    let target = |site: usize, bytes: &[u8]| {
        (site + 5).wrapping_add(i32::from_le_bytes(bytes[1..5].try_into().unwrap()) as usize)
    };
    if call[0] != 0xe8
        || target(a.call_site, call) != a.function
        || lock_call[0] != 0xe8
        || target(a.lock_return - 5, lock_call) != a.lock_stub
    {
        return;
    }
    let relative = (water_effect as Effect as *const () as usize).wrapping_sub(a.call_site + 5) as u32;
    // SAFETY: the call's displacement in the checked executable.
    if unsafe { pcore::mem::write(a.call_site as u32 + 1, &relative.to_le_bytes()) }.is_ok() {
        state.water.installed = true;
    }
}

/// Restores the effect call.
pub(super) fn remove_water(state: &mut State) {
    if !state.water.installed {
        return;
    }
    let a = addresses();
    let relative = a.function.wrapping_sub(a.call_site + 5) as u32;
    // SAFETY: the call displacement written by `install_water`.
    let _ = unsafe { pcore::mem::write(a.call_site as u32 + 1, &relative.to_le_bytes()) };
    state.water = Water::default();
}
