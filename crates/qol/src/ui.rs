//! Window layout improvements.
use crate::util::*;
use pcore::game::Base;
use pcore::{ini::Ini, paths};

/// Opacity of the building window backdrop: `[qol] building_backdrop_opacity` = whole percent 0..100. Missing, empty,
/// negative, above 100 or not a whole number = feature off (original opacity: P2 51 %, P3 63 %).
const BACKDROP_KEY: &str = "building_backdrop_opacity";

/// Building windows (church, office, tavern, smith, guild, ...): the interior picture shows through the layer behind
/// the texts, which makes black text hard to read. The layer opacity := `[qol] building_backdrop_opacity`, its top fade
/// scaled to it.
/// - Patrician II: beige D2C18Ah backdrop, a top fade of 82h rows with alpha = row, then one FillSolidRect with alpha
///   82h (51 % opaque).
/// - Patrician III (animation.ini `BackTexID` = `pergament.aim` over the `BGID` interior): a top fade of A0h rows with
///   alpha = row, then the rest of the parchment with alpha A0h (63 % opaque).
pub fn building_backdrop(p: &mut Plan, base: Base) -> Result<(), String> {
    let a = backdrop_alpha()?;
    match base {
        Base::P2 => {
            p.check(0x45d828, &hex("0d8ac1d200"))?; // or eax,0D2C18Ah (follows the hook)
            p.patch(0x45d883, &hex("688ac1d282"), &cat(&[&hex("688ac1d2"), &[a as u8]]))?; // push 82D2C18Ah
            p.mid(0x45d820, 8, &hex("25ff000000c1e018"), &[], &[], backdrop_fade_p2, a) // and eax,0FFh; shl eax,18h
        }
        Base::P3 => {
            p.check(0x465de5, &hex("8b4c2410"))?; // mov ecx,[esp+10h] (row, precedes the hook)
            p.check(0x465df2, &hex("81c9ffffff00"))?; // or ecx,0FFFFFFh (follows the hook)
            p.patch(0x465e73, &hex("68ffffffa0"), &cat(&[&hex("68ffffff"), &[a as u8]]))?; // push 0A0FFFFFFh
            p.mid(0x465de9, 9, &hex("81e1ff000000c1e118"), &[], &[], backdrop_fade_p3, a) // and ecx,0FFh; shl ecx,18h
        }
    }
}

/// Alpha 0..FFh of [`BACKDROP_KEY`]; `Err` (feature off) when missing or invalid.
fn backdrop_alpha() -> Result<u32, String> {
    let ini = Ini::load(paths::settings().as_deref());
    let v = match ini.get("qol", BACKDROP_KEY) {
        None | Some("") => return Err(format!("{BACKDROP_KEY} not set, original opacity")),
        Some(v) => v,
    };
    match v.parse::<u32>() {
        Ok(pct) if pct <= 100 => Ok((pct * 255 + 50) / 100),
        _ => Err(format!("{BACKDROP_KEY}={v} is not 0..100, original opacity")),
    }
}

unsafe extern "C" fn backdrop_fade_p2(ctx: *mut Ctx, a: u32) {
    let c = &mut *ctx;
    c.eax = ((c.eax & 0xff) * a / 0x82) << 24;
}

unsafe extern "C" fn backdrop_fade_p3(ctx: *mut Ctx, a: u32) {
    let c = &mut *ctx;
    c.ecx = ((c.ecx & 0xff) * a / 0xa0) << 24;
}

/// Patrician III trade route file dialog (list dialog mode 4): Load / Save / Delete use the large button style 3
/// (96x18) instead of the medium style 2 (48x18), and the window gets the minimum width MINW (title or file names may
/// still widen it).
pub fn trade_route_dialog(p: &mut Plan, _: Base) -> Result<(), String> {
    const MINW: u16 = 340;
    p.check(0x66de55, &hex("0302"))?; // style bytes: large 3, medium 2
    for va in [0x4708e9, 0x470921, 0x470959] {
        p.patch(va, &cat(&[&hex("8a0d"), &le(0x66de56)]), &cat(&[&hex("8a0d"), &le(0x66de55)]))?;
    }
    p.check(0x46fa2d, &hex("eb07"))?; // jmp short 46fa36
    p.mid(0x46fa2f, 7, &hex("66899ee4000000"), &[], &[], route_width, MINW as u32) // mov [esi+0E4h],bx
}

unsafe extern "C" fn route_width(ctx: *mut Ctx, minw: u32) {
    wr16((*ctx).esi + 0xe4, minw as u16);
}
