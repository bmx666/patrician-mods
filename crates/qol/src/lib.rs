//! `mods\qol.dll`: quality-of-life features and fixes of original bugs, one DLL for Patrician II and III.
//!
//! Loaded by `winmm.dll`, `patrician-launcher.exe` or the P3Modding modloader, which call `start`. Every feature
//! checks the original bytes at all its sites first and is skipped as a whole when they differ. Each feature has a
//! key in `mods\settings.ini` `[qol]` (default 1 = on; `building_backdrop_opacity` = percent, missing = off), except
//! the fixes of original bugs, which are always on; the result of each one is written to `mods\loader.log`. The
//! `archiver.dll` name lookup is fixed first ([`pcore::archiver`]): the widescreen files are served from disk, which
//! broke it.

use pcore::game::{Base, Game};
use pcore::hook::Plan;
use pcore::{ini::Ini, log, paths, pe};
use std::sync::atomic::{AtomicBool, Ordering};

mod fixes;
mod keys;
mod plate;
mod stream;
mod ui;
mod util;
mod wide;

const TAG: &str = "qol";

struct Feature {
    key: &'static str,
    /// Has a `[qol]` key in `settings.ini`; false = always on (fixes of original bugs).
    setting: bool,
    what: &'static str,
    games: &'static [Base],
    install: fn(&mut Plan, Base) -> Result<(), String>,
}

const BOTH: &[Base] = &[Base::P2, Base::P3];

const FEATURES: &[Feature] = &[
    Feature { key: "music_fade", setting: false, what: "music and ambience fades, tutorial voice in its own stream, menu music always back", games: BOTH, install: fixes::music_fade },
    Feature { key: "tutorial_ambience", setting: false, what: "building ambience no longer stuck in the tutorial", games: BOTH, install: fixes::tutorial_ambience },
    Feature { key: "single_game_title", setting: false, what: "single game screen title", games: BOTH, install: fixes::single_game_title },
    Feature { key: "shipyard_knots", setting: true, what: "shipyard shows the real base speed in knots", games: BOTH, install: fixes::shipyard_knots },
    Feature { key: "panel_frames", setting: false, what: "no crash at the church after re-entering the tutorial", games: &[Base::P2], install: fixes::panel_frames },
    Feature { key: "panel_view", setting: false, what: "church opens without the stray priest frame", games: &[Base::P2], install: fixes::panel_view },
    Feature { key: "campaign_speed", setting: false, what: "campaign starts with the game speed of the settings", games: &[Base::P2], install: fixes::campaign_speed },
    Feature { key: "ev_kind2c_div", setting: false, what: "no crash in the yearly building-demand event when towns have no value", games: &[Base::P2], install: fixes::ev_kind2c_div },
    Feature { key: "ev_kind2c_office_div", setting: false, what: "no crash in the building-demand event for a town without offices", games: &[Base::P2], install: fixes::ev_kind2c_office_div },
    Feature { key: "ev_kind20_div", setting: false, what: "no crash at council election start when all candidate weights are 0", games: BOTH, install: fixes::ev_kind20_div },
    Feature { key: "ev_kind21_clamp", setting: false, what: "guild election vote counts no longer garbage with many voters", games: &[Base::P2], install: fixes::ev_kind21_clamp },
    Feature { key: "ev_kind28_loop", setting: false, what: "no freeze in the object purchase event (record search)", games: BOTH, install: fixes::ev_kind28_loop },
    Feature { key: "ev_kind27_loop", setting: false, what: "no freeze in the kind 27h object event (record search)", games: BOTH, install: fixes::ev_kind27_loop },
    Feature { key: "ev_kind1e_bulk", setting: false, what: "partner goods letter sent when any good is bulk", games: BOTH, install: fixes::ev_kind1e_bulk },
    Feature { key: "ev_kind1e_record", setting: false, what: "ship-near-town event follow-up goes to the right merchant", games: BOTH, install: fixes::ev_kind1e_record },
    Feature { key: "ev_e_period", setting: false, what: "contest event: out-of-range period index uses period 0", games: BOTH, install: fixes::ev_e_period },
    Feature { key: "ev_e_home_node", setting: false, what: "contest event type 3: no null read without a kind 20h node", games: BOTH, install: fixes::ev_e_home_node },
    Feature { key: "ev_e_best_town", setting: false, what: "contest event type 5: winner's town in the message", games: BOTH, install: fixes::ev_e_best_town },
    Feature { key: "ev_5_rec_bound", setting: false, what: "event 05h letter 4Ah: record index bounded", games: BOTH, install: fixes::ev_5_rec_bound },
    Feature { key: "ev_18_quarter_bound", setting: false, what: "event 18h: quarter table scan bounded", games: BOTH, install: fixes::ev_18_quarter_bound },
    Feature { key: "letters_replay_null", setting: false, what: "queued letters: no null write on failed allocation", games: BOTH, install: fixes::letters_replay_null },
    Feature { key: "route_del_next", setting: false, what: "route stop delete retowns with the real next stop", games: BOTH, install: fixes::route_del_next },
    Feature { key: "credits_fade_div", setting: false, what: "credits fade: no divide by zero", games: BOTH, install: fixes::credits_fade_div },
    Feature { key: "mouse_clip_h", setting: false, what: "mouse clip rectangle height clamped correctly", games: BOTH, install: fixes::mouse_clip_h },
    Feature { key: "ev_vm_op04_div", setting: false, what: "event script op 04h: no divide by zero", games: BOTH, install: fixes::ev_vm_op04_div },
    Feature { key: "ev_vm_op08_sel", setting: false, what: "event script op 08h: no garbage selection", games: BOTH, install: fixes::ev_vm_op08_sel },
    Feature { key: "ev_vm_op09_div", setting: false, what: "event script op 09h: no divide by zero", games: BOTH, install: fixes::ev_vm_op09_div },
    Feature { key: "ev_vm_op0e_div", setting: false, what: "event script op 0Eh: no divide by zero", games: BOTH, install: fixes::ev_vm_op0e_div },
    Feature { key: "ev_vm_op16_range", setting: false, what: "event script op 16h: no out of range node read", games: BOTH, install: fixes::ev_vm_op16_range },
    Feature { key: "ev_vm_op1e_sign", setting: false, what: "event script op 1Eh: unsigned ship index check", games: BOTH, install: fixes::ev_vm_op1e_sign },
    Feature { key: "ev_vm_op25_sign", setting: false, what: "event script op 25h: unsigned record index check", games: BOTH, install: fixes::ev_vm_op25_sign },
    Feature { key: "ev_vm_op36_end", setting: false, what: "event script op 36h: ship chain end check", games: &[Base::P2], install: fixes::ev_vm_op36_end },
    Feature { key: "ev_vm_stars_neg", setting: false, what: "event letter %k: negative star count ignored", games: BOTH, install: fixes::ev_vm_stars_neg },
    Feature { key: "ev_vm_ship_sign", setting: false, what: "event letter %s: unsigned ship index check", games: &[Base::P2], install: fixes::ev_vm_ship_sign },
    Feature { key: "ev_vm_bad_op", setting: false, what: "event script unknown op skipped (no hang)", games: &[Base::P2], install: fixes::ev_vm_bad_op },
    Feature { key: "nav_hull_div", setting: false, what: "no crash on a ship with hull max 0 in the sea map group checks", games: BOTH, install: fixes::nav_hull_div },
    Feature { key: "nav_mouse", setting: false, what: "sea map mouse: no stack garbage rect, odd ship kind no longer crashes", games: BOTH, install: fixes::nav_mouse },
    Feature { key: "nav_path_size", setting: false, what: "route detour buffer large enough (no heap overrun)", games: BOTH, install: fixes::nav_path_size },
    Feature { key: "nav_label_rect", setting: false, what: "sea map label blit no longer uses a stack garbage rect", games: BOTH, install: fixes::nav_label_rect },
    Feature { key: "nav_town_marks", setting: false, what: "sea map town markers start from zeroed texture / rect", games: BOTH, install: fixes::nav_town_marks },
    Feature { key: "nav_town_icons", setting: false, what: "sea map town icons start from zeroed texture / rect", games: BOTH, install: fixes::nav_town_icons },
    Feature { key: "nav_ships_draw", setting: false, what: "route ship sprites start from zeroed texture / rect", games: BOTH, install: fixes::nav_ships_draw },
    Feature { key: "nav_frame", setting: false, what: "sea map frame: zeroed locals, no hover crash on odd ship kind", games: BOTH, install: fixes::nav_frame },
    Feature { key: "nav_order", setting: false, what: "ship order: zeroed sprite rect, empty id list freed", games: BOTH, install: fixes::nav_order },
    Feature { key: "nav_ships_list", setting: false, what: "sea map ship list starts from zeroed rect / frame", games: BOTH, install: fixes::nav_ships_list },
    Feature { key: "nav_seen_draw", setting: false, what: "seen foreign ships start from zeroed texture / rect", games: BOTH, install: fixes::nav_seen_draw },
    Feature { key: "nav_icon_rects", setting: false, what: "sea map icon rect starts zeroed", games: BOTH, install: fixes::nav_icon_rects },
    Feature { key: "nav_icon_tips", setting: false, what: "sea map icon tooltip rect starts zeroed", games: BOTH, install: fixes::nav_icon_tips },
    Feature { key: "nav_groups_msg", setting: false, what: "no garbage message box for unknown group message kinds", games: BOTH, install: fixes::nav_groups_msg },
    Feature { key: "ship_speed", setting: true, what: "ship panel speed in tenths of a knot", games: BOTH, install: fixes::ship_speed },
    Feature { key: "convoy_speed", setting: false, what: "convoy has its path speed after a battle", games: BOTH, install: fixes::convoy_speed },
    Feature { key: "captain_link", setting: false, what: "captain keeps his link when a convoy joins a pirate hideout", games: &[Base::P2], install: fixes::captain_link },
    Feature { key: "hideout_search", setting: false, what: "damaged pirate group finds its own hideout", games: &[Base::P2], install: fixes::hideout_search },
    Feature { key: "message_queue", setting: false, what: "texts of waiting messages stay valid", games: BOTH, install: fixes::message_queue },
    Feature { key: "files_lst_skip", setting: false, what: "no hang on a missing file of files.lst", games: BOTH, install: fixes::files_lst_skip },
    Feature { key: "letter_month", setting: false, what: "waiting letters (hot seat) expire at the right time", games: BOTH, install: fixes::letter_month },
    Feature { key: "letters_waiting", setting: false, what: "all waiting letters (hot seat) are shown", games: BOTH, install: fixes::letters_waiting },
    Feature { key: "letter_icon", setting: false, what: "letter icon blinks only for letters with a text", games: &[Base::P2], install: fixes::letter_icon },
    Feature { key: "map_groups", setting: false, what: "sea map group lists freed, no crash on closing the map", games: BOTH, install: fixes::map_groups },
    Feature { key: "archive_error", setting: false, what: "message for a missing or damaged game archive", games: BOTH, install: fixes::archive_error },
    Feature { key: "building_backdrop_opacity", setting: false, what: "backdrop behind building window texts at the opacity of settings.ini", games: BOTH, install: ui::building_backdrop },
    Feature { key: "trade_route_dialog", setting: false, what: "wider trade route file dialog, large buttons", games: &[Base::P3], install: ui::trade_route_dialog },
    Feature { key: "wasd", setting: true, what: "WASD scrolls the town / sea map", games: BOTH, install: keys::wasd },
    Feature { key: "speed_keys", setting: true, what: "game speed hotkeys + / -", games: BOTH, install: keys::speed_keys },
    Feature { key: "speed_plate", setting: true, what: "game speed buttons below the top bar", games: BOTH, install: plate::speed_plate },
    Feature { key: "stream_open", setting: false, what: "music / voice stream falls back between .mp3 and .aac", games: BOTH, install: stream::stream_open },
    Feature { key: "widescreen", setting: true, what: "third resolution = [display] width x height, any aspect ratio", games: BOTH, install: wide::widescreen },
];

/// P3Modding interface: called once after loading; 0 = success.
#[no_mangle]
pub extern "C" fn start() -> u32 {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return 0;
    }
    let Some(game) = pe::current().and_then(|(_, info)| Game::identify(&info)) else {
        log::write(TAG, "unsupported executable: nothing patched");
        return 1;
    };
    let base = game.base();
    match pcore::archiver::fix_names(base) {
        Ok(msg) => log::write(TAG, &format!("archiver_names: {msg}")),
        Err(e) => log::write(TAG, &format!("archiver_names: skipped, {e}")),
    }
    let ini = Ini::load(paths::settings().as_deref());
    let (mut on, mut failed) = (0, 0);
    for f in FEATURES.iter().filter(|f| f.games.contains(&base)) {
        if f.setting && !ini.flag("qol", f.key, true) {
            log::write(TAG, &format!("{}: off in settings.ini", f.key));
            continue;
        }
        let mut plan = Plan::new();
        match (f.install)(&mut plan, base).and_then(|()| plan.commit()) {
            Ok(n) => {
                on += 1;
                log::write(TAG, &format!("{}: on ({}, {n} patches)", f.key, f.what));
            }
            Err(e) => {
                failed += 1;
                log::write(TAG, &format!("{}: skipped, {e}", f.key));
            }
        }
    }
    log::write(TAG, &format!("{}: {on} feature(s) on, {failed} skipped", game.name()));
    0
}
