//! The Archipelago client: a game in an Archipelago room, through metaxy's
//! bridge (metaxy docs/SPEC.md, Part D) and eidos's `ap_link`, `ap_send`
//! and the event `ap`.
//!
//! - A new game started to join a room (mode `archipelago`) gets the room
//!   from eidos's `mode_code`: `ap <host:port> <slot> <password>`, the
//!   password `-` when there is none. The mod opens the link and keeps the
//!   room in the save.
//! - After the server's `RoomInfo` the mod sends `Connect` with the game of
//!   the cartridge's version. A save already played in a room only connects
//!   to the same seed (RoomInfo's `seed_name`).
//! - `Connected` carries the slot's data (the apworld's slot_data reads as
//!   the generator's `PlayerOut`). The mod stores it as a world file, so a
//!   later start applies it offline at once, and applies it as an
//!   eidos-only world is applied. Then it sends every check of the save.
//! - Items from other players come in `ReceivedItems` by index (0-based);
//!   the save keeps how many were given, so a list sent again from 0 gives
//!   nothing twice. A packet past that count asks for the whole list
//!   (`Sync`). The player's own items come from the game (items_handling 1).
//! - The names in "You found <item> for <player>!" come from
//!   `LocationScouts` (the items of other games at this player's
//!   locations) and the data package of each of those games, asked one game
//!   at a time; they are kept in a file for offline play.
//! - The goal is `StatusUpdate` 30 (CLIENT_GOAL), sent when reached and
//!   again on each connect.
//! - When the link ends the mod links again every 30 seconds, unless the
//!   room refused the slot or plays another seed.
//! - Every failure is a pop-up, and the state is a row of the mod's
//!   Archipelago tab in Settings. The tab takes another room address, slot
//!   name (until the first connect) and password, and its Connect row links
//!   with them.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::online::Mod;
use crate::{version_of, Game, Host, SaveState};
use arkh_gen::gen::{PlayerOut, World};

// the `ap` event's kinds (BW_AP_*)
pub const LINKED: u32 = 0;
pub const MESSAGE: u32 = 1;
pub const ERROR: u32 = 2;
pub const CLOSED: u32 = 3;

pub const GAME_BLACK: &str = "Pokemon Black (arkhipelagos)";
pub const GAME_WHITE: &str = "Pokemon White (arkhipelagos)";
/// slot_data's `format`
pub const SLOT_FORMAT: &str = "arkhipelagos-slot/1";
/// Archipelago's items_handling: items from other worlds and the slot's
/// starting items (this player's own items are given by the game's checks)
pub const ITEMS_HANDLING: u32 = 0b101;
/// The same for a game begun before arkhipelagos 0.1.5: the starting items
/// come first in the server's list, so asking for them would move the index
/// the save counts by.
pub const ITEMS_HANDLING_OLD: u32 = 0b001;
/// ClientStatus.CLIENT_GOAL
pub const CLIENT_GOAL: u32 = 30;
/// Frames between two link attempts (30 seconds).
pub const RETRY_FRAMES: u32 = 30 * 60;
/// Frames a link may take to connect before it counts as ended (a minute).
pub const LINK_FRAMES: u32 = 60 * 60;
/// While the game has no world, a failure is shown again every so many tries.
const TELL_AGAIN: u32 = 10;
/// The title of the client's pop-ups.
pub const TITLE: &str = "Archipelago";
/// The rows of the mod's Archipelago tab (mod/settings.txt).
pub const STATUS_KEY: &str = "ap.status";
pub const ROOM_KEY: &str = "ap.room";
pub const SLOT_KEY: &str = "ap.slot";
pub const PASS_KEY: &str = "ap.pass";
pub const CONNECT_KEY: &str = "ap.connect";
const FIX_IT: &str = "Save, then Settings > Archipelago on the title menu.";
/// The longest item name a line shows (the text box is narrow).
pub const LABEL_MAX: usize = 20;

/// The room a game plays in, kept in the save.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Room {
    /// the room's address as typed: `host:port` (or a room link)
    pub room: String,
    /// the slot's name in the room
    pub slot: String,
    /// "" when there is none
    #[serde(default)]
    pub password: String,
    /// the room's seed (RoomInfo `seed_name`), once connected
    #[serde(default)]
    pub seed: String,
    /// the Archipelago slot number, once connected
    #[serde(default)]
    pub player: u32,
    /// the items_handling this game was begun with (0: before 0.1.5)
    #[serde(default)]
    pub handling: u32,
}

/// Read eidos's `mode_code` line: `ap <host:port> <slot> <password>`. The
/// slot may hold spaces; the password is the last word (`-`: none).
pub fn parse_code(line: &str) -> Option<Room> {
    let words: Vec<&str> = line.split_whitespace().collect();
    if words.len() < 4 || words[0] != "ap" {
        return None;
    }
    let password = words[words.len() - 1];
    Some(Room {
        room: words[1].to_string(),
        slot: words[2..words.len() - 1].join(" "),
        password: if password == "-" { String::new() } else { password.to_string() },
        handling: ITEMS_HANDLING,
        ..Default::default()
    })
}

/// The Archipelago game of a cartridge.
pub fn game_name(code: &[u8; 4]) -> &'static str {
    if version_of(code) == "white" {
        GAME_WHITE
    } else {
        GAME_BLACK
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// waiting to link again (`retry` frames left)
    Waiting,
    /// the link was asked for; RoomInfo and Connected not yet
    Linking,
    /// Connect sent
    Connecting,
    Connected,
    /// the room refused this slot, or plays another seed: no more tries
    Stopped,
}

/// The names a room gives, kept in a file for offline play.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Names {
    /// player names by slot
    pub players: BTreeMap<u32, String>,
    /// the item of another game at a location of this player, by location
    pub labels: BTreeMap<u32, String>,
}

fn names_file(seed: &str, player: u32) -> String {
    format!("ap-{seed}-{player}-names.json")
}

fn world_file(seed: &str, player: u32) -> String {
    format!("ap-{seed}-{player}.json")
}

/// What the Archipelago tab's rows ask for (empty: as it is).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub room: String,
    pub slot: String,
    pub password: String,
}

/// The client: the room and the link's state.
pub struct Client {
    pub room: Room,
    pub phase: Phase,
    pub retry: u32,
    /// slot number -> game, of this room
    pub games: BTreeMap<u32, String>,
    /// location -> (item, receiving player), the items of others found here
    pub scouted: BTreeMap<u32, (i64, u32)>,
    /// the games whose names are still to ask for, and the one asked
    pub asking: VecDeque<String>,
    pub asked: Option<String>,
    /// games whose data package ended the link (too big for the bridge):
    /// not asked again this run
    pub skip: BTreeSet<String>,
    /// this outage was shown; the tries since then
    pub told: bool,
    pub tries: u32,
    /// why the room refused a game that has no world yet: shown each minute,
    /// as the first time is often in the introduction
    pub refusal: String,
}

impl Client {
    pub fn new(room: Room) -> Client {
        Client {
            room,
            phase: Phase::Waiting,
            retry: 0,
            games: BTreeMap::new(),
            scouted: BTreeMap::new(),
            asking: VecDeque::new(),
            asked: None,
            skip: BTreeSet::new(),
            told: false,
            tries: 0,
            refusal: String::new(),
        }
    }
}

/// Send one message (a JSON array of commands).
pub fn send(host: &mut dyn Host, cmds: Value) -> bool {
    host.ap_send(&cmds.to_string())
}

/// The game's lines take plain characters: names cut to `max` and
/// characters past Latin replaced.
pub fn label_text(s: &str, max: usize) -> String {
    let clean: String = s.chars().map(|c| if (' '..'\u{250}').contains(&c) { c } else { '?' }).collect();
    if clean.chars().count() <= max {
        clean
    } else {
        let mut t: String = clean.chars().take(max.saturating_sub(3)).collect();
        t.push_str("...");
        t
    }
}

impl Game {
    /// A check sent to the room (a connected link).
    pub(crate) fn ap_checks(&self, host: &mut dyn Host, ids: &[u32]) {
        if self.state.ap.is_some() && self.ap_live && !ids.is_empty() {
            send(host, json!([{"cmd": "LocationChecks", "locations": ids}]));
        }
    }

    /// The goal sent to the room (a connected link).
    pub(crate) fn ap_goal(&self, host: &mut dyn Host) {
        if self.state.ap.is_some() && self.ap_live && self.state.goal {
            send(host, json!([{"cmd": "StatusUpdate", "status": CLIENT_GOAL}]));
        }
    }
}

impl Mod {
    /// A new game in mode `archipelago`: the room from `mode_code`.
    pub fn ap_new_game(&mut self, host: &mut dyn Host) {
        host.member_clear_all();
        let line = host.mode_code().unwrap_or_default();
        let Some(room) = parse_code(&line) else {
            host.log("arkhipelagos: an Archipelago game without a room (mode_code); the plain game");
            return;
        };
        host.log(&format!("arkhipelagos: Archipelago room {} as {}", room.room, room.slot));
        self.ap = Some(Client::new(room));
        self.ap_link(host);
    }

    /// A loaded save that plays in a room: its world (if it was connected
    /// once) is applied already; link again.
    pub fn ap_resume(&mut self, host: &mut dyn Host, room: Room) {
        if let Some(g) = self.game.as_mut() {
            if let Some(b) = host.file_read(&names_file(&room.seed, room.player)) {
                if let Ok(n) = serde_json::from_slice::<Names>(&b) {
                    g.names = n.players;
                    g.labels = n.labels;
                }
            }
        }
        self.ap = Some(Client::new(room));
        self.ap_take_change();
        self.ap_link(host);
    }

    fn ap_link(&mut self, host: &mut dyn Host) {
        let Some(c) = self.ap.as_mut() else { return };
        // a link of an earlier game, or a world session, may still be open
        // on the port's connection: metaxy refuses a second L on it
        host.world_leave();
        c.tries += 1;
        if host.ap_link(&c.room.room, &c.room.slot, &c.room.password) {
            c.phase = Phase::Linking;
            c.retry = LINK_FRAMES;
            host.setting_show(STATUS_KEY, "Connecting");
        } else {
            host.log("arkhipelagos: the Archipelago link was not opened (no relay?); trying again later");
            c.phase = Phase::Waiting;
            c.retry = RETRY_FRAMES;
            self.ap_tell(host, "No connection to the relay", "No connection to the relay. Trying again.");
        }
    }

    /// Show a failure: the tab's Status, and a pop-up the first time of an
    /// outage (again now and then while the game has no world: it would be
    /// played unrandomised).
    fn ap_tell(&mut self, host: &mut dyn Host, status: &str, text: &str) {
        host.setting_show(STATUS_KEY, status);
        let bare = self.game.is_none();
        let Some(c) = self.ap.as_mut() else { return };
        if c.told && !(bare && c.tries >= TELL_AGAIN) {
            return;
        }
        c.told = true;
        c.tries = 0;
        self.say(TITLE, text.to_string());
    }

    /// An error of the link: "<reason> <text>" (metaxy SPEC, section 33).
    pub fn ap_error(&mut self, host: &mut dyn Host, text: &str) {
        host.log(&format!("arkhipelagos: Archipelago link: {text}"));
        let room = self.ap.as_ref().map(|c| c.room.room.clone()).unwrap_or_default();
        match text.split_whitespace().next().unwrap_or("") {
            "ap-unreachable" => self.ap_tell(host, "Room not reachable", &format!("Can't reach {}. Trying again.", label_text(&room, 60))),
            "unavailable" => self.ap_tell(host, "Not available on this relay", "This relay does not connect to Archipelago."),
            "busy" => self.ap_tell(host, "Relay busy", "The relay is busy. Trying again."),
            _ => self.ap_tell(host, "Connection lost", "Connection lost. Your checks are kept. Trying again."),
        }
    }

    /// The room does not take this game: no more tries until the player
    /// changes something in the Archipelago tab.
    fn ap_refused(&mut self, host: &mut dyn Host, status: &str, text: &str) {
        host.setting_show(STATUS_KEY, status);
        if let Some(c) = self.ap.as_mut() {
            c.phase = Phase::Stopped;
            c.retry = LINK_FRAMES;
            c.refusal = text.to_string();
        }
        self.say(TITLE, text.to_string());
    }

    /// The Archipelago tab's Connect, with what the tab's rows hold (an
    /// empty row keeps what the game has).  eidos shows a mod's tab on the
    /// title menu only: the rows wait for the save that is continued next.
    pub fn ap_connect_button(&mut self, host: &mut dyn Host) {
        let mut take = |key: &str| {
            let t = host.setting_text(key).unwrap_or_default().trim().to_string();
            host.setting_clear(key);
            t
        };
        let change = Change { room: take(ROOM_KEY), slot: take(SLOT_KEY), password: take(PASS_KEY) };
        if self.ap.is_none() {
            if change == Change::default() {
                host.setting_show(STATUS_KEY, "Nothing to change");
            } else {
                self.pending = Some(change);
                host.setting_show(STATUS_KEY, "Ready. Continue your save.");
            }
            return;
        }
        self.pending = Some(change);
        self.ap_take_change();
        if let Some(g) = self.game.as_mut() {
            g.ap_live = false;
        }
        self.ap_link(host);
    }

    /// The tab's change goes into the client.  The save takes it once the
    /// room has accepted it (`ap_connected`).
    fn ap_take_change(&mut self) {
        let Some(change) = self.pending.take() else { return };
        let bare = self.game.is_none();
        let Some(c) = self.ap.as_mut() else { return };
        if !change.room.is_empty() {
            // a port alone is a room of the host the game has
            c.room.room = match change.room.parse::<u16>() {
                Ok(port) => {
                    let host = c.room.room.rsplit_once(':').map(|(h, _)| h).unwrap_or("archipelago.gg");
                    format!("{host}:{port}")
                }
                Err(_) => change.room,
            };
        }
        if !change.password.is_empty() {
            c.room.password = change.password;
        }
        if bare {
            // never connected: any slot and seed
            c.room.seed.clear();
        }
        c.told = false;
        c.tries = 0;
        if !change.slot.is_empty() && change.slot != c.room.slot {
            if bare {
                c.room.slot = change.slot;
            } else {
                self.say(TITLE, "This save keeps its slot.\nStart a new game for another one.".into());
            }
        }
    }

    /// Each frame: link again when it is time.
    pub fn ap_tick(&mut self, host: &mut dyn Host) {
        let bare = self.game.is_none();
        let Some(c) = self.ap.as_mut() else { return };
        if c.phase == Phase::Waiting {
            if c.retry > 0 {
                c.retry -= 1;
            } else {
                self.ap_link(host);
            }
        } else if matches!(c.phase, Phase::Linking | Phase::Connecting) {
            // no answer, and no end of the link either
            if c.retry > 0 {
                c.retry -= 1;
            } else {
                self.ap_closed(host);
            }
        } else if c.phase == Phase::Stopped && bare {
            if c.retry > 0 {
                c.retry -= 1;
            } else {
                c.retry = LINK_FRAMES;
                let text = c.refusal.clone();
                self.say(TITLE, text);
            }
        }
    }

    /// The link ended: wait and link again (unless stopped).
    pub fn ap_closed(&mut self, host: &mut dyn Host) {
        let Some(c) = self.ap.as_mut() else { return };
        if let Some(g) = self.game.as_mut() {
            g.ap_live = false;
        }
        if c.phase == Phase::Stopped {
            return;
        }
        host.log("arkhipelagos: the Archipelago link closed; linking again in 30 seconds");
        c.phase = Phase::Waiting;
        c.retry = RETRY_FRAMES;
        // a data package that ended the link (over the bridge's 2 MB) is
        // not asked for again: its items keep the "Far Item" name
        if let Some(game) = c.asked.take() {
            host.log(&format!("arkhipelagos: the link closed while {game}'s names came; not asking again"));
            c.skip.insert(game);
            // the mod's own doing, over in 30 seconds: not shown
            c.told = true;
        }
        c.asking.clear();
        self.ap_tell(host, "Connection lost", "Connection lost. Your checks are kept. Trying again.");
    }

    /// The event `ap`.
    pub fn on_ap(&mut self, host: &mut dyn Host, kind: u32, body: &[u8]) {
        if self.ap.is_none() {
            return;
        }
        match kind {
            LINKED => host.log("arkhipelagos: linked to the Archipelago room"),
            MESSAGE => {
                let cmds: Value = match serde_json::from_slice(body) {
                    Ok(v) => v,
                    Err(e) => {
                        host.log(&format!("arkhipelagos: an Archipelago message that is not JSON: {e}"));
                        return;
                    }
                };
                // a message is an array of commands; one alone is taken too
                let list = match cmds {
                    Value::Array(a) => a,
                    v => vec![v],
                };
                for cmd in &list {
                    self.ap_command(host, cmd);
                }
            }
            ERROR => self.ap_error(host, &String::from_utf8_lossy(body)),
            CLOSED => self.ap_closed(host),
            _ => {}
        }
    }

    fn ap_command(&mut self, host: &mut dyn Host, cmd: &Value) {
        match cmd["cmd"].as_str().unwrap_or("") {
            "RoomInfo" => self.ap_room_info(host, cmd),
            "Connected" => {
                if let Err(e) = self.ap_connected(host, cmd) {
                    host.log(&format!("arkhipelagos: Connected: {e}"));
                    self.ap_refused(host, "Room data not usable", &format!("This room can't be played: {e}"));
                }
            }
            "ConnectionRefused" => {
                host.log(&format!("arkhipelagos: the room refused the slot: {}", cmd["errors"]));
                let slot = self.ap.as_ref().map(|c| label_text(&c.room.slot, 24)).unwrap_or_default();
                let has = |e: &str| cmd["errors"].as_array().is_some_and(|a| a.iter().any(|x| x == e));
                let (status, text) = if has("InvalidSlot") {
                    ("Wrong slot name", format!("No slot named {slot} in this room.\n{FIX_IT}"))
                } else if has("InvalidPassword") {
                    ("Wrong password", format!("Wrong room password.\n{FIX_IT}"))
                } else if has("InvalidGame") {
                    let v = if version_of(&host.game_code()) == "white" { "White" } else { "Black" };
                    ("Wrong game", format!("{slot} is not a Pokemon {v} slot.\n{FIX_IT}"))
                } else {
                    ("Refused by the room", format!("The room refused this game: {}", cmd["errors"]))
                };
                self.ap_refused(host, status, &text);
            }
            "ReceivedItems" => self.ap_received(host, cmd),
            "LocationInfo" => self.ap_location_info(host, cmd),
            "DataPackage" => self.ap_data_package(host, cmd),
            "PrintJSON" => {
                let t: String = self.ap_text(cmd).chars().take(200).collect();
                host.log(&format!("arkhipelagos: room: {t}"));
                self.ap_show_print(cmd, &t);
            }
            "InvalidPacket" => host.log(&format!("arkhipelagos: the room says: {cmd}")),
            _ => {}
        }
    }

    fn ap_room_info(&mut self, host: &mut dyn Host, cmd: &Value) {
        let code = host.game_code();
        let Some(c) = self.ap.as_mut() else { return };
        let seed = cmd["seed_name"].as_str().unwrap_or("").to_string();
        if !c.room.seed.is_empty() && c.room.seed != seed {
            host.log(&format!(
                "arkhipelagos: the room at {} plays another seed ({seed}) than this save ({}); not connecting",
                c.room.room, c.room.seed
            ));
            self.ap_refused(host, "Another multiworld's room", &format!("This room is not this save's multiworld.\n{FIX_IT}"));
            return;
        }
        let connect = json!([{
            "cmd": "Connect",
            "password": c.room.password,
            "game": game_name(&code),
            "name": c.room.slot,
            "uuid": format!("arkhipelagos-{}", c.room.slot),
            "version": {"class": "Version", "major": 0, "minor": 6, "build": 0},
            "items_handling": if c.room.handling == 0 { ITEMS_HANDLING_OLD } else { c.room.handling },
            "tags": [],
            "slot_data": true,
        }]);
        c.room.seed = seed;
        c.phase = Phase::Connecting;
        if !send(host, connect) {
            host.log("arkhipelagos: Connect was not sent");
        }
    }

    fn ap_connected(&mut self, host: &mut dyn Host, cmd: &Value) -> Result<(), String> {
        let c = self.ap.as_mut().ok_or("no room")?;
        let me = cmd["slot"].as_u64().ok_or("no slot")? as u32;
        let team = cmd["team"].as_u64().unwrap_or(0);
        let sd = &cmd["slot_data"];
        if sd["format"].as_str() != Some(SLOT_FORMAT) {
            return Err(format!("the slot's data is not {SLOT_FORMAT} (another game, or an older apworld)"));
        }
        if self.game.as_ref().is_some_and(|g| g.state.ap.as_ref().is_some_and(|r| !r.seed.is_empty() && r.player != me)) {
            // never another slot's world over this save's progress
            return Err("it gave another slot than this save's".into());
        }
        let mut data: PlayerOut = serde_json::from_value(sd.clone()).map_err(|e| format!("slot data: {e}"))?;
        // the slot's number in this room (slot_data's `slot` is the same)
        data.slot = me;
        let theirs = sd["data_hash"].as_str().unwrap_or("");
        let ours = format!("{:016x}", arkh_gen::data::data_hash());
        if theirs != ours {
            host.log(&format!("arkhipelagos: the room's data hash {theirs} is not the mod's {ours}"));
        }
        let players: BTreeMap<u32, String> = cmd["players"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|p| p["team"].as_u64().unwrap_or(0) == team)
                    .filter_map(|p| {
                        let name = p["alias"].as_str().or(p["name"].as_str())?;
                        Some((p["slot"].as_u64()? as u32, name.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        c.games = cmd["slot_info"]
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| Some((k.parse().ok()?, v["game"].as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        c.room.player = me;
        c.phase = Phase::Connected;
        let news = c.told || self.game.is_none();
        c.told = false;
        c.tries = 0;
        let room = c.room.clone();
        let seed = room.seed.clone();
        let world = World {
            format: "arkhipelagos-world".into(),
            schema: arkh_gen::gen::SCHEMA,
            generator: sd["generator"].as_str().unwrap_or("").to_string(),
            data_hash: theirs.to_string(),
            seed: sd["config"]["seed"].as_u64().unwrap_or(0),
            config_hash: format!("ap-{seed}"),
            players: vec![data],
        };
        let file = world_file(&seed, me);
        if !host.file_write(&file, &serde_json::to_vec(&world).map_err(|e| e.to_string())?) {
            host.log("arkhipelagos: could not store the room's data");
        }
        let mine = self
            .game
            .as_ref()
            .is_some_and(|g| g.state.ap.as_ref().is_some_and(|r| r.seed == seed && r.player == me));
        let same = mine && self.game.as_ref().is_some_and(|g| g.world == world);
        let code = host.game_code();
        if same {
            // linked again: keep the save and what is applied
        } else if mine {
            // the same slot, its data changed: keep the save's progress
            let mut state = self.game.take().ok_or("mine")?.state;
            state.world = file;
            let names = self.ap_names_of(host, &seed, me);
            let mut g = Game::new(world, me, code, state)?;
            g.labels = names.labels;
            self.game = Some(g);
            self.apply(host);
        } else {
            let state = SaveState { world: file, slot: me, ..Default::default() };
            let names = self.ap_names_of(host, &seed, me);
            let mut g = Game::new(world, me, code, state)?;
            g.labels = names.labels;
            self.game = Some(g);
            self.apply(host);
        }
        let g = self.game.as_mut().ok_or("no game")?;
        g.state.ap = Some(room);
        g.names = players;
        g.ap_live = true;
        host.log(&format!("arkhipelagos: connected to the room as slot {me}, {} locations", g.placed.len()));
        // every check of the save (the room ignores the ones it has)
        let all: Vec<u32> = g.state.checked.iter().copied().collect();
        g.ap_checks(host, &all);
        g.ap_goal(host);
        // the names for the found-for lines: what the others' items at
        // this player's locations are, then their games' names
        let foreign: Vec<u32> =
            g.placed.iter().filter(|(l, (_, to))| *to != me && !g.labels.contains_key(l)).map(|(l, _)| *l).collect();
        let c = self.ap.as_mut().ok_or("no room")?;
        c.scouted.clear();
        c.asking.clear();
        c.asked = None;
        if !foreign.is_empty() {
            send(host, json!([{"cmd": "LocationScouts", "locations": foreign, "create_as_hint": 0}]));
        }
        self.ap_store_names(host);
        host.setting_show(STATUS_KEY, "Connected");
        if news {
            let slot = self.ap.as_ref().map(|c| label_text(&c.room.slot, 24)).unwrap_or_default();
            self.say(TITLE, format!("Connected as {slot}."));
        }
        Ok(())
    }

    /// A PrintJSON's text, its numbers as names: players, and the items and
    /// locations of this game (another game's stay "an item", "a location").
    fn ap_text(&self, cmd: &Value) -> String {
        let ours = |slot: Option<u64>| {
            let g = slot.and_then(|s| self.ap.as_ref()?.games.get(&(s as u32)));
            g.is_some_and(|g| g == GAME_BLACK || g == GAME_WHITE)
        };
        let model = self.tracker.as_ref().map(|t| t.model());
        let part = |p: &Value| -> String {
            let text = p["text"].as_str().unwrap_or("");
            let id = text.parse::<u32>().ok();
            match p["type"].as_str() {
                Some("player_id") => {
                    let n = id.and_then(|i| self.game.as_ref()?.names.get(&i));
                    n.cloned().unwrap_or_else(|| if text == "0" { TITLE.into() } else { text.into() })
                }
                Some("item_id") => {
                    let n = id.filter(|_| ours(p["player"].as_u64())).and_then(|i| {
                        let m = model?;
                        m.items.get(*m.item_by_id.get(&i)? as usize).map(|x| x.name.clone())
                    });
                    n.unwrap_or_else(|| "an item".into())
                }
                Some("location_id") => {
                    let n = id.filter(|_| ours(p["player"].as_u64()))
                        .and_then(|i| model?.locs.iter().find(|l| l.id == i).map(|l| l.name.clone()));
                    n.unwrap_or_else(|| "a location".into())
                }
                _ => text.to_string(),
            }
        };
        cmd["data"].as_array().map(|d| d.iter().map(part).collect()).unwrap_or_default()
    }

    /// The room's lines a player wants to see while playing: chat, goals,
    /// and hints about this slot that are not found yet.
    fn ap_show_print(&mut self, cmd: &Value, text: &str) {
        let me = self.game.as_ref().map(|g| g.slot as u64);
        let show = match cmd["type"].as_str() {
            Some("Chat" | "ServerChat" | "Goal") => true,
            Some("Hint") => {
                cmd["found"] != true && me.is_some() && (cmd["receiving"].as_u64() == me || cmd["item"]["player"].as_u64() == me)
            }
            _ => false,
        };
        if show && !text.is_empty() {
            let t = text.strip_prefix("[Hint]: ").unwrap_or(text).to_string();
            self.say(if cmd["type"] == "Hint" { "Hint" } else { TITLE }, t);
        }
    }

    fn ap_names_of(&self, host: &mut dyn Host, seed: &str, player: u32) -> Names {
        host.file_read(&names_file(seed, player))
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn ap_store_names(&self, host: &mut dyn Host) {
        let Some(g) = self.game.as_ref() else { return };
        let Some(r) = g.state.ap.as_ref() else { return };
        let n = Names { players: g.names.clone(), labels: g.labels.clone() };
        if let Ok(b) = serde_json::to_vec(&n) {
            host.file_write(&names_file(&r.seed, r.player), &b);
        }
    }

    fn ap_received(&mut self, host: &mut dyn Host, cmd: &Value) {
        let Some(g) = self.game.as_mut() else {
            host.log("arkhipelagos: items before the slot's data; ignored");
            return;
        };
        let index = cmd["index"].as_u64().unwrap_or(0) as u32;
        let have = g.state.received;
        if index > have {
            // items between were missed: ask for the whole list
            host.log(&format!("arkhipelagos: items from index {index}, {have} given: Sync"));
            send(host, json!([{"cmd": "Sync"}]));
            return;
        }
        let me = g.slot;
        let items = cmd["items"].as_array().cloned().unwrap_or_default();
        for (k, it) in items.iter().enumerate() {
            let at = index + k as u32;
            if at < have {
                continue;
            }
            let item = it["item"].as_i64().unwrap_or(-1);
            let from = it["player"].as_u64().unwrap_or(0) as u32;
            match u32::try_from(item) {
                Ok(item) if from == me => g.receive(host, item),
                Ok(item) => g.receive_from(host, item, from),
                Err(_) => host.log(&format!("arkhipelagos: item {item} is not one of this game's")),
            }
            g.state.received = at + 1;
        }
    }

    fn ap_location_info(&mut self, host: &mut dyn Host, cmd: &Value) {
        let Some(c) = self.ap.as_mut() else { return };
        for it in cmd["locations"].as_array().map(Vec::as_slice).unwrap_or_default() {
            let (Some(loc), Some(item), Some(to)) = (it["location"].as_u64(), it["item"].as_i64(), it["player"].as_u64()) else {
                continue;
            };
            c.scouted.insert(loc as u32, (item, to as u32));
        }
        // the games of those items, one at a time (each answer stays small)
        let games: BTreeSet<String> = c
            .scouted
            .values()
            .filter_map(|(_, to)| c.games.get(to).cloned())
            .filter(|g| !c.skip.contains(g))
            .collect();
        c.asking = games.into_iter().collect();
        self.ap_ask_next(host);
    }

    fn ap_ask_next(&mut self, host: &mut dyn Host) {
        let Some(c) = self.ap.as_mut() else { return };
        c.asked = c.asking.pop_front();
        if let Some(game) = &c.asked {
            send(host, json!([{"cmd": "GetDataPackage", "games": [game]}]));
        }
    }

    fn ap_data_package(&mut self, host: &mut dyn Host, cmd: &Value) {
        let Some(c) = self.ap.as_mut() else { return };
        let Some(games) = cmd["data"]["games"].as_object() else { return };
        let mut labels = BTreeMap::new();
        for (game, pkg) in games {
            let Some(names) = pkg["item_name_to_id"].as_object() else { continue };
            // only the ids found at this player's locations
            let want: BTreeSet<i64> = c
                .scouted
                .values()
                .filter(|(_, to)| c.games.get(to) == Some(game))
                .map(|(item, _)| *item)
                .collect();
            let by_id: BTreeMap<i64, &str> = names
                .iter()
                .filter_map(|(n, id)| id.as_i64().filter(|i| want.contains(i)).map(|i| (i, n.as_str())))
                .collect();
            for (loc, (item, to)) in &c.scouted {
                if c.games.get(to) == Some(game) {
                    if let Some(n) = by_id.get(item) {
                        labels.insert(*loc, label_text(n, LABEL_MAX));
                    }
                }
            }
        }
        if let Some(g) = self.game.as_mut() {
            g.labels.extend(labels);
        }
        self.ap_store_names(host);
        self.ap_ask_next(host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_room_line() {
        let r = parse_code("ap 127.0.0.1:38281 Ash -").unwrap();
        assert_eq!((r.room.as_str(), r.slot.as_str(), r.password.as_str()), ("127.0.0.1:38281", "Ash", ""));
        let r = parse_code("ap archipelago.gg:38281 Red Blue hunter2").unwrap();
        assert_eq!((r.slot.as_str(), r.password.as_str()), ("Red Blue", "hunter2"));
        assert!(parse_code("ap host:1 -").is_none());
        assert!(parse_code("ABCD").is_none());
        assert!(parse_code("").is_none());
    }

    #[test]
    fn labels_fit_the_box() {
        assert_eq!(label_text("Sword", 20), "Sword");
        assert_eq!(label_text("A very long item name indeed", 20), "A very long item ...");
        assert_eq!(label_text("Pok\u{e9}mon \u{2605}", 20), "Pok\u{e9}mon ?");
    }
}
