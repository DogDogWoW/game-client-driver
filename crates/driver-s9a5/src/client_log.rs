use crate::training;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    fs::File,
    io::{BufRead, BufReader, Seek, SeekFrom},
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::Threading::{GetCurrentProcess, GetProcessTimes},
};

#[cfg_attr(test, derive(Default))]
pub(crate) struct ClientLog {
    reader: Option<BufReader<File>>,
    line: Vec<u8>,
    state: LogState,
}

#[derive(Default, PartialEq)]
enum TrainingReturn {
    #[default]
    None,
    Town,
    SelectingCharacter,
    ChangedCharacter,
    Loading,
    Panel,
    CheckMap,
}

#[derive(Default)]
struct LogState {
    character_select_entered: bool,
    loading: bool,
    main_game: bool,
    next_dungeon: Option<u32>,
    next_map: Option<u32>,
    training_selected: bool,
    training_return: TrainingReturn,
    load_acknowledged: bool,
    dungeon_entry: Option<(u32, Option<u32>)>,
    room_visit: u64,
    dungeon_run: u64,
    control_epoch: u64,
    room_loading: bool,
    room_move_failures: u64,
    popup_1817_open: Option<bool>,
    popup_2555_open: Option<bool>,
    game_menu_open: bool,
    game_menu_epoch: u64,
    awakening_notice_open: bool,
    awakening_notice_epoch: u64,
    cinematic: Option<Cinematic>,
    skill_sequence: u64,
    last_skill: Option<Value>,
    pending_death: Option<(u16, u32, bool)>,
    seen_deaths: HashSet<(u32, u32, u16)>,
    death_reports: DeathReports,
    death_sequence: u64,
    last_monster_death: Option<MonsterDeath>,
    pending_settlements: VecDeque<Option<u64>>,
    settlement_receipts: u64,
}

struct MonsterDeath {
    monster_uid: u16,
    monster_index: u32,
    dungeon_index: u32,
    map_index: u32,
}

#[derive(Clone, Default)]
struct DeathReports {
    awaiting_send: VecDeque<u16>,
    awaiting_ack: VecDeque<Option<u16>>,
    results: HashMap<u16, bool>,
    starts_without_reply: usize,
    batch: Option<DeathBatch>,
}

#[derive(Clone, Default)]
struct DeathBatch {
    started: BTreeSet<u32>,
    sent: usize,
    acknowledged: usize,
}

#[derive(Clone)]
struct Cinematic {
    id: u32,
    active: bool,
    dialogue_open: bool,
    dialogue_step: u32,
}

impl ClientLog {
    pub(crate) fn open() -> Self {
        let reader = current_log().map(BufReader::new);
        Self {
            reader,
            line: Vec::new(),
            state: LogState::default(),
        }
    }

    pub(crate) fn available(&self) -> bool {
        self.reader.is_some()
    }

    pub(crate) fn refresh(&mut self) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        // Drain a bounded number of records and keep an incomplete final record across reads.
        for _ in 0..256 {
            if reader.read_until(b'\n', &mut self.line).unwrap_or(0) == 0
                || self.line.last() != Some(&b'\n')
            {
                break;
            }
            if let Ok(record) = std::str::from_utf8(&self.line) {
                self.state.record(record);
            }
            self.line.clear();
        }
    }

    pub(crate) fn character_select_entered(&self) -> Option<bool> {
        self.state.character_select_entered.then_some(true)
    }

    pub(crate) fn dungeon_entry(&self) -> Option<Value> {
        let (dungeon, map) = self.state.dungeon_entry?;
        Some(json!({"dungeonId": dungeon,"firstMapIndex": map}))
    }

    pub(crate) fn needs_training_map(&self) -> bool {
        self.state.training_return == TrainingReturn::CheckMap
    }

    pub(crate) fn confirm_training_map(&mut self, map: u32) {
        if self.needs_training_map() {
            self.state.training_return = TrainingReturn::None;
            if map == training::MAP {
                self.state.enter(training::DUNGEON, Some(map));
            }
        }
    }

    // A visit advances for each room. The run identity stays stable until re-entry.
    pub(crate) fn dungeon_run(&self) -> Option<u64> {
        self.state.dungeon_entry?;
        (self.state.dungeon_run != 0).then_some(self.state.dungeon_run)
    }

    pub(crate) fn control_epoch(&self) -> u64 {
        self.state.control_epoch
    }

    pub(crate) fn room_visit(&self) -> Option<u64> {
        self.state.dungeon_entry?;
        (!self.state.room_loading).then_some(self.state.room_visit)
    }

    pub(crate) fn room_progress(&self) -> Option<(u32, u64, bool)> {
        let (dungeon, _) = self.state.dungeon_entry?;
        Some((dungeon, self.state.room_visit, self.state.room_loading))
    }

    pub(crate) fn room_move_failures(&self) -> u64 {
        self.state.room_move_failures
    }

    pub(crate) fn room_death(&self, dungeon: u32, map: u32, uid: u32) -> bool {
        u16::try_from(uid).is_ok_and(|uid| self.state.seen_deaths.contains(&(dungeon, map, uid)))
    }

    pub(crate) fn room_death_confirmation(
        &self,
        dungeon: u32,
        map: u32,
        visit: u64,
        uid: u32,
    ) -> Option<bool> {
        if self.room_progress() != Some((dungeon, visit, false)) {
            return None;
        }
        if self.room_death(dungeon, map, uid) {
            return Some(true);
        }
        self.state
            .death_reports
            .results
            .get(&u16::try_from(uid).ok()?)
            .copied()
    }

    pub(crate) fn begin_room_death_batch(&mut self) {
        let ready = self.room_visit().is_some();
        let reports = &mut self.state.death_reports;
        // Native starts without a visible send can still have a reply in flight.
        reports.batch = (ready
            && reports.starts_without_reply == 0
            && reports.awaiting_send.is_empty()
            && reports.awaiting_ack.is_empty())
        .then(DeathBatch::default);
    }

    pub(crate) fn room_death_batch_confirmed(
        &self,
        dungeon: u32,
        visit: u64,
        killed: &BTreeSet<u32>,
    ) -> bool {
        self.room_progress() == Some((dungeon, visit, false))
            && self
                .state
                .death_reports
                .batch
                .as_ref()
                .is_some_and(|batch| {
                    batch.started == *killed
                        && batch.acknowledged == killed.len()
                        && batch.sent < batch.acknowledged
                })
    }

    pub(crate) fn room_settlement_marker(&self) -> Option<u64> {
        self.room_visit()?;
        self.state
            .pending_settlements
            .is_empty()
            .then_some(self.state.settlement_receipts)
    }

    pub(crate) fn room_settled_after(&self, dungeon: u32, visit: u64, marker: u64) -> bool {
        self.room_progress() == Some((dungeon, visit, false))
            && self.state.settlement_receipts > marker
    }

    pub(crate) fn modal(&self) -> &'static str {
        if self.state.awakening_notice_open {
            "awakening_notice"
        } else if self.state.game_menu_open {
            "game_menu"
        } else if self.state.popup_1817_open == Some(true) {
            "popup_1817"
        } else if self.state.popup_2555_open == Some(true) {
            "popup_2555"
        } else if self
            .state
            .cinematic
            .as_ref()
            .is_some_and(|movie| movie.active || movie.dialogue_open)
        {
            "cinematic"
        } else {
            "unknown"
        }
    }

    pub(crate) fn room_input_blocked(&self) -> bool {
        self.modal() != "unknown"
    }

    pub(crate) fn room_observer(&mut self) -> Option<Self> {
        self.observer_from(current_log()?)
    }

    fn observer_from(&mut self, mut file: File) -> Option<Self> {
        let room_visit = self.room_visit()?;
        let offset = self
            .reader
            .as_mut()?
            .stream_position()
            .ok()?
            .checked_sub(self.line.len() as u64)?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        Some(Self {
            reader: Some(BufReader::new(file)),
            line: Vec::new(),
            state: LogState {
                main_game: true,
                dungeon_entry: self.state.dungeon_entry,
                room_visit,
                dungeon_run: self.state.dungeon_run,
                control_epoch: self.state.control_epoch,
                room_move_failures: self.state.room_move_failures,
                game_menu_open: self.state.game_menu_open,
                awakening_notice_open: self.state.awakening_notice_open,
                popup_1817_open: self.state.popup_1817_open,
                popup_2555_open: self.state.popup_2555_open,
                seen_deaths: self.state.seen_deaths.clone(),
                pending_death: self.state.pending_death,
                death_reports: self.state.death_reports.clone(),
                pending_settlements: self.state.pending_settlements.clone(),
                settlement_receipts: self.state.settlement_receipts,
                cinematic: self.state.cinematic.clone(),
                ..LogState::default()
            },
        })
    }

    pub(crate) fn logged_popups(&self) -> Value {
        json!({"1817": self.state.popup_1817_open, "2555": self.state.popup_2555_open})
    }

    pub(crate) fn cinematic(&self) -> Option<Value> {
        let movie = self.state.cinematic.as_ref()?;
        Some(
            json!({"id":movie.id, "active":movie.active, "dialogueOpen":movie.dialogue_open,
            "dialogueStep":movie.dialogue_step}),
        )
    }

    pub(crate) fn last_skill(&self) -> Option<&Value> {
        self.state.last_skill.as_ref()
    }

    pub(crate) fn game_menu_epoch(&self) -> Option<u64> {
        self.state
            .game_menu_open
            .then_some(self.state.game_menu_epoch)
    }

    pub(crate) fn awakening_notice_epoch(&self) -> Option<u64> {
        self.state
            .awakening_notice_open
            .then_some(self.state.awakening_notice_epoch)
    }

    pub(crate) fn last_monster_death(&mut self, map_index: Option<u32>) -> Option<Value> {
        self.state.last_monster_death(map_index)
    }
}

impl LogState {
    fn enter(&mut self, dungeon: u32, map: Option<u32>) {
        self.dungeon_entry = Some((dungeon, map));
        self.loading = false;
        self.training_return = TrainingReturn::None;
        self.room_visit += 1;
        self.dungeon_run = self.room_visit;
    }

    fn record(&mut self, record: &str) {
        if self.main_game && self.record_monster_death(record) {
            return;
        }
        let Some(message) = record.splitn(4, ']').nth(3).map(str::trim) else {
            return;
        };
        // Open/close pairs can both occur between two runtime samples.
        if message.starts_with("[ETC] Open IRDPopupWindow Type : ")
            || message.starts_with("[ETC] Close IRDPopupWindow Type : ")
        {
            self.control_epoch += 1;
        }
        match message {
            "[ETC] Open IRDPopupWindow Type : 2284"
                if self.main_game || self.character_select_entered =>
            {
                self.game_menu_epoch += 1;
                self.game_menu_open = true;
                return;
            }
            "[ETC] Close IRDPopupWindow Type : 2284" => {
                self.game_menu_open = false;
                return;
            }
            "[ETC] Open IRDPopupWindow Type : 2518" => {
                self.awakening_notice_epoch += 1;
                self.awakening_notice_open = true;
                return;
            }
            "[ETC] Close IRDPopupWindow Type : 2518" => {
                self.awakening_notice_open = false;
                return;
            }
            _ => {}
        }
        if self.main_game && self.record_cinematic(message) {
            return;
        }
        if self.main_game && self.record_skill(message) {
            return;
        }
        if self.main_game
            && self.dungeon_entry.is_some()
            && self.death_reports.record(message, !self.room_loading)
        {
            return;
        }
        const SELECT_DUNGEON: &str = "[MODULE_TYPE_SELECT_DUNGEON(2)]";
        const SELECT_CHARACTER: &str = "[MODULE_TYPE_SELECT_CHARACTER(0)]";
        const TOWN: &str = "[MODULE_TYPE_TOWN(1)]";
        let transition = message
            .strip_prefix("[ETC] change module : ")
            .and_then(|change| change.rsplit_once(" -> "));
        let next_module = transition.map(|(_, next)| next).or_else(|| {
            // The independent module-completion log survives some missing transition lines.
            (!self.main_game
                && !self.loading
                && message.starts_with("[ETC] VMem:[")
                && message.ends_with(" Module:[1]->[MODULE_TYPE_SELECT_DUNGEON(2)]"))
            .then_some(SELECT_DUNGEON)
        });
        if message == "[ETC] CHANNEL INFORM>>>> CNSelectCharacterModule::onEnterModule() success" {
            self.control_epoch += 1;
            self.character_select_entered = true;
        } else if let Some(next) = next_module {
            if next == SELECT_DUNGEON && self.loading && !self.main_game {
                return;
            }
            self.control_epoch += 1;
            self.main_game = next == "[MODULE_TYPE_MAIN_GAME(3)]";
            self.popup_1817_open = None;
            self.popup_2555_open = None;
            self.game_menu_open = false;
            self.awakening_notice_open = false;
            self.cinematic = None;
            self.last_skill = None;
            self.pending_death = None;
            self.seen_deaths.clear();
            self.death_reports = DeathReports::default();
            self.last_monster_death = None;
            self.pending_settlements.clear();
            self.settlement_receipts = 0;
            if !self.main_game {
                self.training_return = match next {
                    "[MODULE_TYPE_TOWN(1)]"
                        if self.dungeon_entry == Some((training::DUNGEON, Some(training::MAP))) =>
                    {
                        TrainingReturn::Town
                    }
                    // Carry only eligibility to recheck the live map. All old room identity,
                    // ACK, progress and popup state below still expire on each transition.
                    SELECT_CHARACTER
                        if self.training_return == TrainingReturn::Town
                            && transition == Some((TOWN, SELECT_CHARACTER)) =>
                    {
                        TrainingReturn::SelectingCharacter
                    }
                    TOWN if self.training_return == TrainingReturn::SelectingCharacter
                        && transition == Some((SELECT_CHARACTER, TOWN)) =>
                    {
                        TrainingReturn::ChangedCharacter
                    }
                    SELECT_DUNGEON
                        if self.training_return == TrainingReturn::ChangedCharacter
                            && transition == Some((TOWN, SELECT_DUNGEON)) =>
                    {
                        TrainingReturn::Loading
                    }
                    SELECT_DUNGEON if self.training_return == TrainingReturn::Town => {
                        TrainingReturn::Loading
                    }
                    _ => TrainingReturn::None,
                };
                self.loading = next == SELECT_DUNGEON;
                self.next_dungeon = None;
                self.next_map = None;
                self.training_selected = false;
                self.load_acknowledged = false;
                self.dungeon_entry = None;
                self.room_loading = false;
            }
        } else if self.loading {
            if let Some(dungeon) = message.strip_prefix("[PLAY]  - recv dungeon index: ") {
                self.next_dungeon = dungeon.parse::<u32>().ok().filter(|&id| id != 0);
            } else if let Some(display) = message.strip_prefix("[PLAY]  - name          : ") {
                if self.next_dungeon.is_none() {
                    self.next_dungeon = display
                        .strip_suffix(')')
                        .and_then(|line| line.rsplit_once('('))
                        .and_then(|(_, id)| id.parse::<u32>().ok())
                        .filter(|&id| id != 0);
                }
            } else if let Some(map) = message.strip_prefix("[ETC] mapIndex : ") {
                self.next_map = map.parse::<u32>().ok().filter(|&id| id != 0);
                self.load_acknowledged = false;
            } else if let Some(progress) = message.strip_prefix("[ETC] [SelectDungeon] ") {
                // The queue may drop both PLAY identity lines and Enter Dungeon.
                if let Some((_, id)) = progress.rsplit_once(", fiendwar dungeon index = ") {
                    self.training_selected = id.parse() == Ok(training::DUNGEON);
                }
            } else if message == "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok" {
                self.load_acknowledged = true;
            } else if self.main_game && self.load_acknowledged {
                // The second trip can drop both PLAY identity lines and mapIndex.
                // Require a fresh training panel after the loading ACK and a live map read.
                if self.training_return == TrainingReturn::Loading
                    && message == "[ETC] Open IRDPopupWindow Type : 361"
                {
                    self.training_return = TrainingReturn::Panel;
                }
                let logged_entry = message
                    .strip_prefix("[ETC] Enter Dungeon : ")
                    .and_then(|line| line.strip_suffix(']'))
                    .and_then(|line| line.rsplit_once(" ["))
                    .and_then(|(_, id)| id.parse::<u32>().ok())
                    .filter(|&id| id != 0);
                let completed_module = if message == "[ETC] GAME CHANGE MODULE END" {
                    self.next_dungeon.or_else(|| {
                        (self.training_selected && self.next_map == Some(training::MAP))
                            .then_some(training::DUNGEON)
                    })
                } else {
                    None
                };
                if let Some(id) = logged_entry.or(completed_module) {
                    self.enter(id, self.next_map);
                } else if message == "[ETC] GAME CHANGE MODULE END"
                    && self.training_return == TrainingReturn::Panel
                    && self.training_selected
                    && self.next_map.is_none()
                {
                    self.training_return = TrainingReturn::CheckMap;
                }
            }
        } else if self.main_game && self.dungeon_entry.is_some() {
            if message.starts_with("[ETC] Send Move Map Packet : ")
                || message.starts_with("[ETC] mapIndex : ")
            {
                self.room_loading = true;
                self.death_reports.batch = None;
            } else if message.starts_with("[NET][TCP][RECV] [CMD RECV] 45 ")
                && !message.ends_with("Result : Ok")
            {
                self.room_loading = false;
                self.room_move_failures += 1;
            } else if self.room_loading
                && message == "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok"
            {
                self.room_loading = false;
                self.room_visit += 1;
                self.pending_death = None;
                self.seen_deaths.clear();
                self.death_reports.change_room();
                self.last_monster_death = None;
                self.settlement_receipts = 0;
            } else if message.starts_with("[ETC] [CMD SEND] Packet : [46]  (Size : ") {
                self.pending_settlements
                    .push_back((!self.room_loading).then_some(self.room_visit));
            } else if message.starts_with("[NET][TCP][RECV] [CMD RECV] 46 (Size : ") {
                let sent_in = self.pending_settlements.pop_front().flatten();
                if !self.room_loading
                    && sent_in == Some(self.room_visit)
                    && message == "[NET][TCP][RECV] [CMD RECV] 46 (Size : 1) Result : Ok"
                {
                    self.settlement_receipts += 1;
                }
            }
        }
    }

    fn record_monster_death(&mut self, record: &str) -> bool {
        if let Some((uid, item_count, saw_items)) = self.pending_death.take() {
            let continuation = record.trim();
            if !saw_items
                && item_count > 0
                && (continuation.starts_with("recv item - [")
                    || continuation.starts_with("recv my item - ["))
            {
                self.pending_death = Some((uid, item_count, false));
                return true;
            }
            if !saw_items
                && continuation
                    .strip_prefix("item routine(")
                    .and_then(|line| line.split_once(')'))
                    .is_some_and(|(count, status)| {
                        count.parse::<u32>() == Ok(item_count)
                            && status.trim_start().starts_with('-')
                    })
            {
                self.pending_death = Some((uid, item_count, true));
                return true;
            }
            if saw_items {
                if let Some(death) = MonsterDeath::read(uid, continuation) {
                    if self
                        .seen_deaths
                        .insert((death.dungeon_index, death.map_index, uid))
                    {
                        self.death_sequence += 1;
                        self.last_monster_death = Some(death);
                    }
                    return true;
                }
            }
        }
        let parsed = (|| {
            let message = record.splitn(4, ']').nth(3)?.trim();
            let (uid, items) = message
                .strip_prefix("[PLAY] die monster start - mobUid(")?
                .strip_suffix(')')?
                .split_once("), itemCnt(")?;
            Some((uid.parse().ok()?, items.parse().ok()?, false))
        })();
        self.pending_death = parsed;
        self.pending_death.is_some()
    }

    fn last_monster_death(&mut self, map_index: Option<u32>) -> Option<Value> {
        let map_index = map_index?;
        let (dungeon_index, _) = self.dungeon_entry?;
        let death = self.last_monster_death.as_ref()?;
        if death.map_index != map_index || death.dungeon_index != dungeon_index {
            self.last_monster_death = None;
            return None;
        }
        Some(json!({
            "monster_uid": death.monster_uid,
            "monster_index": death.monster_index,
            "dungeon_index": death.dungeon_index,
            "map_index": death.map_index,
            "sequence": self.death_sequence,
        }))
    }

    fn record_skill(&mut self, message: &str) -> bool {
        let Some((context, name, skill_index)) = (|| {
            let (context, skill) = message
                .strip_prefix("[PLAY] [USE SKILL]")?
                .rsplit_once("] ")?;
            let (name, id) = skill.strip_suffix(')')?.rsplit_once("(idx:")?;
            let id = id.parse::<u32>().ok()?;
            (!name.trim().is_empty() && context.starts_with('[')).then_some((
                context,
                name.trim(),
                id,
            ))
        })() else {
            return false;
        };
        self.skill_sequence += 1;
        self.last_skill = Some(json!({"name": name, "skill_index":skill_index,
            "context":format!("{context}]"),"sequence":self.skill_sequence}));
        true
    }

    fn record_cinematic(&mut self, message: &str) -> bool {
        match message {
            "[ETC] Open IRDPopupWindow Type : 1817" => self.popup_1817_open = Some(true),
            "[ETC] Close IRDPopupWindow Type : 1817" => self.popup_1817_open = Some(false),
            "[ETC] Open IRDPopupWindow Type : 2555" => self.popup_2555_open = Some(true),
            "[ETC] Close IRDPopupWindow Type : 2555" => self.popup_2555_open = Some(false),
            "[ETC] cinematic end" => {
                if let Some(movie) = self
                    .cinematic
                    .as_mut()
                    .filter(|movie| movie.active || movie.dialogue_open)
                {
                    self.control_epoch += 1;
                    movie.active = false;
                    movie.dialogue_open = false;
                }
            }
            "[ETC] Open IRDPopupWindow Type : 1003" => {
                if let Some(movie) = self
                    .cinematic
                    .as_mut()
                    .filter(|movie| movie.active && !movie.dialogue_open)
                {
                    movie.dialogue_open = true;
                    movie.dialogue_step += 1;
                }
            }
            "[ETC] Close IRDPopupWindow Type : 1003" => {
                if let Some(movie) = self.cinematic.as_mut() {
                    movie.dialogue_open = false;
                }
            }
            _ => {
                let start = message
                    .strip_prefix("[ETC] cinematic start ")
                    .and_then(|id| id.parse().ok());
                let playing = || {
                    let (queued, rest) = message
                        .strip_prefix("[ETC] allSceneVector_ ")?
                        .split_once(", currentSceneVector_ ")?;
                    let (current, id) = rest.split_once(", lastCinematicIndex_ ")?;
                    let queued = queued.parse::<u32>().ok()?;
                    let current = current.parse::<u32>().ok()?;
                    let id = id.parse::<u32>().ok().filter(|&id| id != 0)?;
                    (queued != 0 || current != 0).then_some(id)
                };
                let Some(id) = start.or_else(playing) else {
                    return false;
                };
                if start.is_none()
                    && self
                        .cinematic
                        .as_ref()
                        .is_some_and(|movie| movie.id == id && movie.active)
                {
                    return true;
                }
                // The playback loop can still identify a movie if its start record was dropped.
                self.control_epoch += 1;
                self.cinematic = Some(Cinematic {
                    id,
                    active: true,
                    dialogue_open: false,
                    dialogue_step: 0,
                });
            }
        }
        true
    }
}

impl DeathReports {
    fn record(&mut self, message: &str, room_ready: bool) -> bool {
        if let Some((uid, _)) = message
            .strip_prefix("[ETC] sendDieMonsterPacket start monster uniqueId :")
            .and_then(|fields| fields.split_once(", idx :"))
        {
            if let Ok(uid @ 1..) = uid.parse::<u16>() {
                self.starts_without_reply += 1;
                if room_ready {
                    self.awaiting_send.push_back(uid);
                }
                if let Some(batch) = &mut self.batch {
                    if !batch.started.insert(uid.into()) {
                        self.batch = None;
                    }
                }
            } else {
                self.batch = None;
            }
        } else if message.starts_with("[ETC] [CMD SEND] Packet : [39]  (Size : ") {
            // A send without a readable UID still owns its place in the TCP reply order.
            let uid = self.awaiting_send.pop_front().filter(|_| room_ready);
            self.awaiting_ack.push_back(uid);
            if let Some(batch) = &mut self.batch {
                batch.sent += 1;
                if uid.is_none() || batch.sent > batch.started.len() {
                    self.batch = None;
                }
            }
        } else if let Some((_, result)) = message
            .strip_prefix("[NET][TCP][RECV] [CMD RECV] 39 (Size : ")
            .and_then(|fields| fields.split_once(") Result : "))
        {
            if result == "Ok" || result.starts_with("Error ErrCode : ") {
                self.starts_without_reply = self.starts_without_reply.saturating_sub(1);
            }
            if let Some(batch) = &mut self.batch {
                batch.acknowledged += 1;
                if result != "Ok" || batch.acknowledged > batch.started.len() {
                    self.batch = None;
                }
            }
            if let Some(uid) = self.awaiting_ack.pop_front().flatten() {
                if result == "Ok" {
                    self.results.insert(uid, true);
                } else if result.starts_with("Error ErrCode : ") {
                    self.results.entry(uid).or_insert(false);
                }
            }
        } else {
            return false;
        }
        true
    }

    fn change_room(&mut self) {
        self.batch = None;
        self.awaiting_send.clear();
        self.results.clear();
        // A late reply still consumes its own slot and cannot confirm the next room's UID.
        self.awaiting_ack.iter_mut().for_each(|uid| *uid = None);
    }
}

impl MonsterDeath {
    fn read(monster_uid: u16, continuation: &str) -> Option<Self> {
        let fields = continuation.strip_prefix("die monster - mapIdx ")?;
        let (map, fields) = fields.split_once(", dgnIdx ")?;
        let (dungeon, fields) = fields.split_once(", mobIdx ")?;
        let (monster, module) = fields.split_once(", module ")?;
        if module.trim() != "3" {
            return None;
        }
        Some(Self {
            monster_uid,
            map_index: map.parse().ok().filter(|&id| id != 0)?,
            dungeon_index: dungeon.parse().ok().filter(|&id| id != 0)?,
            monster_index: monster.parse().ok().filter(|&id| id != 0)?,
        })
    }
}

fn log_name(pid: u32, high: u32, low: u32) -> String {
    format!("client-{pid}-{high:08X}{low:08X}.log")
}

fn current_log() -> Option<File> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return None;
    }
    let name = log_name(
        std::process::id(),
        created.dwHighDateTime,
        created.dwLowDateTime,
    );
    let exe = std::env::current_exe().ok()?;
    File::open(exe.parent()?.join("logs").join(name)).ok()
}

#[cfg(test)]
mod tests {
    use super::{ClientLog, LogState};

    #[test]
    fn s9a5_log_budget_partial_record_and_observer_keep_independent_cursors() {
        use std::{
            fs::{File, OpenOptions},
            io::{BufReader, Write},
        };
        assert_ne!(super::log_name(1, 2, 3), super::log_name(2, 2, 3));
        assert_ne!(super::log_name(1, 2, 3), super::log_name(1, 2, 4));
        let path = std::env::temp_dir().join(format!("s9a5-reader-{}.log", std::process::id()));
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        for _ in 0..257 {
            writeln!(output, "[x][x][x] [ETC] Open IRDPopupWindow Type : 1817").unwrap();
        }
        write!(output, "[x][x][x] [ETC] Close IRDPopupWindow Type : ").unwrap();
        let mut source = room_log();
        source.state.dungeon_run = 9;
        source.reader = Some(BufReader::new(File::open(&path).unwrap()));
        source.refresh();
        assert_eq!(source.control_epoch(), 256);
        source.refresh();
        assert_eq!(source.control_epoch(), 257);
        assert!(!source.line.is_empty());
        let mut observer = source.observer_from(File::open(&path).unwrap()).unwrap();
        assert_eq!(observer.dungeon_run(), Some(9));
        assert_eq!(observer.room_visit(), source.room_visit());
        assert!(observer.room_input_blocked());
        writeln!(output, "1817").unwrap();
        observer.refresh();
        assert!(!observer.room_input_blocked());
        assert!(source.room_input_blocked());
        assert_eq!(source.control_epoch(), 257);
        source.refresh();
        assert!(!source.room_input_blocked());
        assert_eq!(source.control_epoch(), 258);
        assert_eq!(source.control_epoch(), observer.control_epoch());
        assert!(source.line.is_empty());
        drop((output, source, observer));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn s9a5_repeated_cinematic_samples_do_not_invalidate_queued_inputs() {
        let mut log = room_log();
        log_message(&mut log, "[ETC] cinematic start 12");
        let epoch = log.control_epoch();
        assert!(epoch > 0);
        for _ in 0..3 {
            log_message(
                &mut log,
                "[ETC] allSceneVector_ 1, currentSceneVector_ 1, lastCinematicIndex_ 12",
            );
        }
        assert_eq!(log.control_epoch(), epoch);
        log_message(&mut log, "[ETC] Open IRDPopupWindow Type : 1003");
        assert_eq!(log.control_epoch(), epoch + 1);
        log_message(&mut log, "[ETC] cinematic end");
        assert_eq!(log.control_epoch(), epoch + 2);
    }

    fn room_log() -> ClientLog {
        ClientLog {
            reader: None,
            line: Vec::new(),
            state: LogState {
                main_game: true,
                dungeon_entry: Some((7, Some(8))),
                room_visit: 1,
                ..LogState::default()
            },
        }
    }

    fn log_message(log: &mut ClientLog, message: &str) {
        log.state
            .record(&format!("[09:10:11.012][T123][L1] {message}"));
    }

    fn death_started(log: &mut ClientLog, uid: u16) {
        log_message(
            log,
            &format!("[ETC] sendDieMonsterPacket start monster uniqueId :{uid}, idx :9"),
        );
    }

    const DEATH_SENT: &str = "[ETC] [CMD SEND] Packet : [39]  (Size : 101, Seq : 86)";
    const DEATH_OK: &str = "[NET][TCP][RECV] [CMD RECV] 39 (Size : 1) Result : Ok";
    const DEATH_ERROR: &str =
        "[NET][TCP][RECV] [CMD RECV] 39 (Size : 5) Result : Error ErrCode : 18";
    const SETTLEMENT_SENT: &str = "[ETC] [CMD SEND] Packet : [46]  (Size : 66, Seq : 91)";
    const SETTLEMENT_OK: &str = "[NET][TCP][RECV] [CMD RECV] 46 (Size : 1) Result : Ok";
    const SETTLEMENT_ERROR: &str =
        "[NET][TCP][RECV] [CMD RECV] 46 (Size : 5) Result : Error ErrCode : 18";

    #[test]
    fn death_report_confirmation_pairs_sent_requests_in_order() {
        let mut log = room_log();
        death_started(&mut log, 42);
        // An ACK before the send cannot confirm this monster.
        log_message(&mut log, DEATH_OK);
        assert_eq!(log.room_death_confirmation(7, 8, 1, 42), None);
        log_message(&mut log, DEATH_SENT);
        death_started(&mut log, 43);
        log_message(&mut log, DEATH_SENT);
        log_message(&mut log, DEATH_OK);
        assert_eq!(log.room_death_confirmation(7, 8, 1, 42), Some(true));
        assert_eq!(log.room_death_confirmation(7, 8, 1, 43), None);
        log_message(&mut log, DEATH_ERROR);
        assert_eq!(log.room_death_confirmation(7, 8, 1, 43), Some(false));
        assert!(!log.room_death(7, 8, 42));
        assert!(log.last_monster_death(Some(8)).is_none());
    }

    #[test]
    fn death_report_confirmation_skips_unidentified_sends_and_allows_retry() {
        let mut log = room_log();
        log_message(&mut log, DEATH_SENT);
        death_started(&mut log, 42);
        log_message(&mut log, DEATH_SENT);
        log_message(&mut log, DEATH_OK);
        assert_eq!(log.room_death_confirmation(7, 8, 1, 42), None);
        log_message(&mut log, DEATH_ERROR);
        assert_eq!(log.room_death_confirmation(7, 8, 1, 42), Some(false));
        death_started(&mut log, 42);
        log_message(&mut log, DEATH_SENT);
        log_message(&mut log, DEATH_OK);
        assert_eq!(log.room_death_confirmation(7, 8, 1, 42), Some(true));
    }

    #[test]
    fn death_report_confirmation_expires_on_room_visit_change() {
        let mut log = room_log();
        for uid in [42, 43] {
            death_started(&mut log, uid);
            log_message(&mut log, DEATH_SENT);
        }
        log_message(&mut log, DEATH_OK);
        death_started(&mut log, 44);
        log_message(&mut log, "[ETC] mapIndex : 8");
        log_message(
            &mut log,
            "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok",
        );
        assert_eq!(log.room_death_confirmation(7, 8, 1, 42), None);
        assert_eq!(log.room_death_confirmation(7, 8, 2, 42), None);
        death_started(&mut log, 45);
        log_message(&mut log, DEATH_SENT);
        log_message(&mut log, DEATH_OK);
        assert_eq!(log.room_death_confirmation(7, 8, 2, 43), None);
        assert_eq!(log.room_death_confirmation(7, 8, 2, 45), None);
        log_message(&mut log, DEATH_OK);
        assert_eq!(log.room_death_confirmation(7, 8, 2, 44), None);
        assert_eq!(log.room_death_confirmation(7, 8, 2, 45), Some(true));
        log_message(
            &mut log,
            "[ETC] change module : [MODULE_TYPE_MAIN_GAME(3)] -> [MODULE_TYPE_TOWN(1)]",
        );
        assert_eq!(log.room_death_confirmation(7, 8, 2, 45), None);
    }

    #[test]
    fn death_batch_confirms_only_the_complete_targets_when_a_send_record_is_missing() {
        let mut log = room_log();
        log.begin_room_death_batch();
        let killed = [42, 43, 44, 45, 46].into_iter().collect();
        for uid in [42, 46] {
            death_started(&mut log, uid);
            log_message(&mut log, DEATH_SENT);
            log_message(&mut log, DEATH_OK);
        }
        death_started(&mut log, 44);
        death_started(&mut log, 45);
        log_message(&mut log, DEATH_SENT);
        death_started(&mut log, 43);
        log_message(&mut log, DEATH_OK);
        log_message(&mut log, DEATH_SENT);
        log_message(&mut log, DEATH_OK);
        assert!(!log.room_death_batch_confirmed(7, 1, &killed));

        log_message(&mut log, DEATH_OK);
        assert_eq!(log.room_death_confirmation(7, 8, 1, 43), None);
        assert!(log.room_death_batch_confirmed(7, 1, &killed));
        assert!(!log.room_death_batch_confirmed(7, 1, &[42, 43, 44, 45, 47].into_iter().collect()));
        assert!(!log.room_death_batch_confirmed(7, 2, &killed));

        log_message(&mut log, DEATH_OK);
        assert!(!log.room_death_batch_confirmed(7, 1, &killed));
    }

    #[test]
    fn death_batch_rejects_duplicate_starts_and_any_failed_reply() {
        let killed = [42, 43].into_iter().collect();
        for (duplicate, reply) in [(true, DEATH_OK), (false, DEATH_ERROR)] {
            let mut log = room_log();
            log.begin_room_death_batch();
            death_started(&mut log, 42);
            log_message(&mut log, DEATH_SENT);
            log_message(&mut log, DEATH_OK);
            if duplicate {
                death_started(&mut log, 42);
            }
            death_started(&mut log, 43);
            log_message(&mut log, reply);
            assert!(!log.room_death_batch_confirmed(7, 1, &killed));
        }
    }

    #[test]
    fn death_batch_rejects_older_pending_replies_and_room_changes() {
        let killed = [42].into_iter().collect();
        let mut log = room_log();
        death_started(&mut log, 41);
        log_message(&mut log, "[ETC] mapIndex : 8");
        log_message(
            &mut log,
            "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok",
        );
        log.begin_room_death_batch();
        death_started(&mut log, 42);
        log_message(&mut log, DEATH_OK);
        assert!(!log.room_death_batch_confirmed(7, 2, &killed));

        let mut log = room_log();
        log.begin_room_death_batch();
        death_started(&mut log, 42);
        log_message(&mut log, DEATH_OK);
        assert!(log.room_death_batch_confirmed(7, 1, &killed));
        log_message(&mut log, "[ETC] Send Move Map Packet : 8");
        log_message(
            &mut log,
            "[NET][TCP][RECV] [CMD RECV] 45 (Size : 5) Result : Error ErrCode : 18",
        );
        assert!(!log.room_death_batch_confirmed(7, 1, &killed));
    }

    #[test]
    fn room_settlement_recovers_a_missing_death_start_without_confirming_its_uid() {
        let mut log = room_log();
        let marker = log.room_settlement_marker().unwrap();
        log.begin_room_death_batch();
        death_started(&mut log, 42);
        log_message(&mut log, DEATH_SENT);
        log_message(&mut log, DEATH_SENT);
        log_message(&mut log, DEATH_OK);
        log_message(&mut log, DEATH_OK);
        assert!(!log.room_death_batch_confirmed(7, 1, &[42, 43].into_iter().collect()));

        log_message(&mut log, SETTLEMENT_OK);
        log_message(&mut log, SETTLEMENT_SENT);
        log_message(&mut log, SETTLEMENT_ERROR);
        assert!(!log.room_settled_after(7, 1, marker));
        log_message(&mut log, SETTLEMENT_SENT);
        log_message(&mut log, SETTLEMENT_OK);
        assert!(log.room_settled_after(7, 1, marker));
        assert_eq!(log.room_death_confirmation(7, 8, 1, 43), None);

        let marker = log.room_settlement_marker().unwrap();
        log_message(&mut log, SETTLEMENT_OK);
        assert!(!log.room_settled_after(7, 1, marker));
    }

    #[test]
    fn room_settlement_does_not_reuse_requests_or_replies_across_visits() {
        let mut log = room_log();
        log_message(&mut log, SETTLEMENT_SENT);
        assert!(log.room_settlement_marker().is_none());
        log_message(&mut log, "[ETC] mapIndex : 9");
        log_message(
            &mut log,
            "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok",
        );
        assert!(log.room_settlement_marker().is_none());

        log_message(&mut log, SETTLEMENT_SENT);
        log_message(&mut log, SETTLEMENT_OK);
        assert!(!log.room_settled_after(7, 2, 0));
        log_message(&mut log, SETTLEMENT_OK);
        assert!(log.room_settled_after(7, 2, 0));
        assert!(!log.room_settled_after(7, 1, 0));
        assert!(!log.room_settled_after(8, 2, 0));

        log_message(&mut log, "[ETC] mapIndex : 10");
        log_message(
            &mut log,
            "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok",
        );
        assert!(!log.room_settled_after(7, 3, 0));
    }

    #[test]
    fn s9a5_reentry_separates_visit_run_and_control_epochs() {
        let mut log = ClientLog {
            reader: None,
            line: Vec::new(),
            state: LogState::default(),
        };
        log.state.main_game = true;
        log.state.enter(71, Some(82));
        let run = log.dungeon_run().unwrap();
        let scope = log.control_epoch();
        for event in ["Open", "Close"] {
            log.state.record(&format!(
                "[x][x][x] [ETC] {event} IRDPopupWindow Type : 2284"
            ));
        }
        assert_ne!(scope, log.control_epoch());
        assert!(!log.state.game_menu_open);
        log.state.record("[x][x][x] [ETC] Send Move Map Packet : 1");
        assert_eq!(log.room_visit(), None);
        log.state
            .record("[x][x][x] [NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok");
        assert_eq!(log.dungeon_run(), Some(run));
        assert_eq!(log.room_visit(), Some(run + 1));
        log.state.record(
            "[x][x][x] [ETC] change module : [MODULE_TYPE_MAIN_GAME(3)] -> [MODULE_TYPE_TOWN(1)]",
        );
        assert_eq!(log.dungeon_run(), None);
        log.state.enter(71, Some(82));
        assert!(log.dungeon_run().unwrap() > run + 1);
    }

    #[test]
    fn game_menu_epoch_changes_on_reopen_and_invalidates_on_module_change() {
        let mut state = LogState::default();
        let open = "[09:10:11.012][T123][L1] [ETC] Open IRDPopupWindow Type : 2284\n";
        state.record(open);
        assert!(!state.game_menu_open);
        state.main_game = true;
        state.record(open);
        assert!(state.game_menu_open);
        assert_eq!(state.game_menu_epoch, 1);
        state.record("[09:10:11.012][T123][L1] [ETC] Close IRDPopupWindow Type : 2284\n");
        assert!(!state.game_menu_open);
        state.record(open);
        assert_eq!(state.game_menu_epoch, 2);
        state.record("[09:10:11.012][T123][L1] [ETC] change module : [MODULE_TYPE_MAIN_GAME(3)] -> [MODULE_TYPE_VILLAGE(4)]\n");
        assert!(!state.game_menu_open);
        state.character_select_entered = true;
        state.record(open);
        assert!(state.game_menu_open);
        assert_eq!(state.game_menu_epoch, 3);
        state.record("[09:10:11.012][T123][L1] [ETC] change module : [MODULE_TYPE_VILLAGE(1)] -> [MODULE_TYPE_SELECT_CHARACTER(0)]\n");
        assert!(!state.game_menu_open);
    }

    #[test]
    fn monster_death_requires_client_completion_and_current_room() {
        let mut state = LogState::default();
        let start = "[09:10:11.012][T123][L1] [PLAY] die monster start - mobUid(42), itemCnt(0)\n";
        let items = "\titem routine(0) -  drop ok \n";
        let finish = "\tdie monster - mapIdx 8, dgnIdx 7, mobIdx 9, module  3\n";
        for line in [start, items, finish] {
            state.record(line);
        }
        assert_eq!(state.death_sequence, 0);
        state.main_game = true;
        state.dungeon_entry = Some((7, Some(8)));
        state.record("[09:10:11.012][T123][L1] [ETC] sendDieMonsterPacket start monster uniqueId :42, idx :9\n");
        state.record(start);
        state.record(finish);
        assert!(state.last_monster_death(Some(8)).is_none());
        for line in [start, items, finish, start, items, finish] {
            state.record(line);
        }
        assert_eq!(
            state.last_monster_death(Some(8)),
            Some(serde_json::json!({
                "monster_uid": 42, "monster_index": 9,
                "dungeon_index": 7, "map_index": 8, "sequence": 1
            }))
        );
        assert!(state.last_monster_death(None).is_none());
        assert!(state.last_monster_death(Some(10)).is_none());
        assert!(state.last_monster_death(Some(8)).is_none());
        state.record(start);
        state.record(items);
        state.record("\tdie monster - mapIdx 10, dgnIdx 7, mobIdx 9, module  3\n");
        assert_eq!(state.last_monster_death(Some(10)).unwrap()["sequence"], 2);
        state.record("[09:10:11.012][T123][L1] [ETC] change module : [MODULE_TYPE_MAIN_GAME(3)] -> [MODULE_TYPE_SELECT_DUNGEON(2)]\n");
        assert!(state.last_monster_death(Some(10)).is_none());
    }

    #[test]
    fn monster_death_allows_native_drop_details_in_the_play_record() {
        let mut log = room_log();
        const START: &str = "[PLAY] die monster start - mobUid(42), itemCnt(2)";
        const ITEMS: [&str; 2] = [
            "\trecv item - [ 0 : 6 ][ 2 : 3 ]\n",
            "\trecv my item - [ 11 : 2 ][ 12 : 0 ]\n",
        ];
        const FINISH: [&str; 2] = [
            "\titem routine(2) -  drop ok \n",
            "\tdie monster - mapIdx 8, dgnIdx 7, mobIdx 9, module  3\n",
        ];

        log_message(&mut log, START);
        log.state.record(ITEMS[0]);
        log_message(&mut log, "[ETC] DIE MONSTER START");
        for line in FINISH {
            log.state.record(line);
        }
        assert_eq!(log.room_death_confirmation(7, 8, 1, 42), None);

        log_message(&mut log, START);
        for line in ITEMS.into_iter().chain(FINISH) {
            log.state.record(line);
        }
        assert_eq!(log.room_death_confirmation(7, 8, 1, 42), Some(true));
    }

    #[test]
    fn only_a_successful_module_entry_confirms_character_selection() {
        let mut state = LogState::default();
        state.record("[09:10:11.012][T123][L1705] [ETC] change module : [MODULE_TYPE_SELECT_CHANNEL(5)] -> [MODULE_TYPE_SELECT_CHARACTER(0)]\n");
        state.record("[09:10:11.012][T123][L3399] [ETC] CHANNEL INFORM>>>> CNSelectCharacterModule::onEnterModule() failed\r\n");
        assert!(!state.character_select_entered);
        state.record("[09:10:11.012][T123][L3399] [ETC] CHANNEL INFORM>>>> CNSelectCharacterModule::onEnterModule() success\r\n");
        assert!(state.character_select_entered);
    }

    #[test]
    fn dungeon_entry_training_repeat_rechecks_native_map_after_dropped_records() {
        const TOWN: &str =
            "[ETC] change module : [MODULE_TYPE_MAIN_GAME(3)] -> [MODULE_TYPE_TOWN(1)]";
        const SELECT: &str =
            "[ETC] change module : [MODULE_TYPE_TOWN(1)] -> [MODULE_TYPE_SELECT_DUNGEON(2)]";
        const MAIN: &str =
            "[ETC] change module : [MODULE_TYPE_SELECT_DUNGEON(2)] -> [MODULE_TYPE_MAIN_GAME(3)]";
        const PANEL: &str = "[ETC] Open IRDPopupWindow Type : 361";
        const ACK: &str = "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok";
        const END: &str = "[ETC] GAME CHANGE MODULE END";
        const PROGRESS: &str = "[ETC] [SelectDungeon] cutSceneState = 1, loadingstate = 2, fiendwar dungeon index = 5000";
        for (skip, map, ok) in [
            ("", 36250, true),
            ("", 36251, false),
            (TOWN, 36250, false),
            (PROGRESS, 36250, false),
            (ACK, 36250, false),
            (PANEL, 36250, false),
            (END, 36250, false),
        ] {
            let mut log = room_log();
            log.state.dungeon_entry = Some((5000, Some(36250)));
            for line in [TOWN, SELECT, PROGRESS, PANEL, ACK, MAIN, PANEL, END] {
                if line != skip {
                    log_message(&mut log, line);
                }
            }
            assert_eq!(log.room_visit(), None);
            log.confirm_training_map(map);
            log.confirm_training_map(36250);
            assert_eq!(log.room_visit(), ok.then_some(2));
            assert_eq!(log.state.dungeon_entry, ok.then_some((5000, Some(36250))));
        }
    }

    #[test]
    fn dungeon_entry_training_after_character_change_needs_a_fresh_complete_visit() {
        const ROUTE: [&str; 10] = [
            "[ETC] change module : [MODULE_TYPE_MAIN_GAME(3)] -> [MODULE_TYPE_TOWN(1)]",
            "[ETC] change module : [MODULE_TYPE_TOWN(1)] -> [MODULE_TYPE_SELECT_CHARACTER(0)]",
            "[ETC] change module : [MODULE_TYPE_SELECT_CHARACTER(0)] -> [MODULE_TYPE_TOWN(1)]",
            "[ETC] change module : [MODULE_TYPE_TOWN(1)] -> [MODULE_TYPE_SELECT_DUNGEON(2)]",
            "[ETC] [SelectDungeon] cutSceneState = 1, loadingstate = 2, fiendwar dungeon index = 5000",
            "[ETC] Open IRDPopupWindow Type : 361",
            "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok",
            "[ETC] change module : [MODULE_TYPE_SELECT_DUNGEON(2)] -> [MODULE_TYPE_MAIN_GAME(3)]",
            "[ETC] Open IRDPopupWindow Type : 361",
            "[ETC] GAME CHANGE MODULE END",
        ];
        let replay = |route: &[&str], prior_training: bool| {
            let mut log = room_log();
            if prior_training {
                log.state.dungeon_entry = Some((5000, Some(36250)));
            }
            for line in route {
                log_message(&mut log, line);
            }
            assert_eq!(log.dungeon_entry(), None);
            log
        };
        for skip in [0, 1, 2, 3, 4, 6, 7, 8, 9] {
            let mut route = ROUTE.to_vec();
            route.remove(skip);
            assert!(!replay(&route, true).needs_training_map(), "missing {skip}");
        }
        assert!(!replay(&ROUTE, false).needs_training_map());
        let mut wrong = ROUTE;
        wrong[2] = "[ETC] change module : [MODULE_TYPE_SELECT_CHANNEL(5)] -> [MODULE_TYPE_TOWN(1)]";
        assert!(!replay(&wrong, true).needs_training_map());
        for map in [36250, 36251] {
            let mut log = replay(&ROUTE, true);
            assert!(log.needs_training_map());
            log.confirm_training_map(map);
            log.confirm_training_map(36250);
            assert_eq!(
                log.room_progress(),
                (map == 36250).then_some((5000, 2, false))
            );
        }
    }

    #[test]
    fn dungeon_entry_training_with_dropped_identity_lines_requires_map_ack_and_completion() {
        for (map, index, ack, expected) in [
            (36250, 5000, true, Some((5000, Some(36250)))),
            (36251, 5000, true, None),
            (36250, 5001, true, None),
            (36250, 5000, false, None),
        ] {
            let mut state = LogState::default();
            let mut emit =
                |message: &str| state.record(&format!("[00:10:57.714][T39660][L1] {message}\n"));
            emit("[ETC]  - dungeonIndex : 5000");
            emit("[ETC] change module : [MODULE_TYPE_TOWN(1)] -> [MODULE_TYPE_SELECT_DUNGEON(2)]");
            emit("[ETC] GAME CHANGE MODULE END");
            emit("[PLAY] <Enter dungeon info>");
            emit("[diagnostics] dropped 1 log records (queue full or busy)");
            emit(&format!("[ETC] mapIndex : {map}"));
            emit(&format!("[ETC] [SelectDungeon] cutSceneState = 1, loadingstate = 2, fiendwar dungeon index = {index}"));
            emit("[ETC] Open IRDPopupWindow Type : 361");
            if ack {
                emit("[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok");
            }
            emit("[ETC] change module : [MODULE_TYPE_SELECT_DUNGEON(2)] -> [MODULE_TYPE_MAIN_GAME(3)]");
            emit("[ETC] Close IRDPopupWindow Type : 361");
            emit("[ETC] Open IRDPopupWindow Type : 361");
            assert!(state.dungeon_entry.is_none());
            state.record("[00:10:57.983][T39660][L2805] [ETC] GAME CHANGE MODULE END\n");
            assert_eq!(state.dungeon_entry, expected);
            assert_eq!(state.room_visit, u64::from(expected.is_some()));
        }
    }

    #[test]
    fn dungeon_entry_requires_loading_ack_and_clears_on_exit() {
        let mut state = LogState::default();
        for message in [
            "[ETC] change module : [MODULE_TYPE_TOWN(1)] -> [MODULE_TYPE_SELECT_DUNGEON(2)]",
            "[ETC] mapIndex : 34621",
            "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok",
            "[ETC] mapIndex : 34620",
            "[ETC] change module : [MODULE_TYPE_SELECT_DUNGEON(2)] -> [MODULE_TYPE_MAIN_GAME(3)]",
            "[ETC] Enter Dungeon : Fixture [129]",
        ] {
            state.record(&format!("[09:10:11.012][T123][L1] {message}"));
        }
        assert_eq!(state.dungeon_entry, None);
        state.record(
            "[09:10:11.012][T123][L1] [NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok",
        );
        state.record("[09:10:11.012][T123][L1] [ETC] Enter Dungeon : Fixture [129]");
        assert_eq!(state.dungeon_entry, Some((129, Some(34620))));
        state.record("[09:10:11.012][T123][L1] [ETC] change module : [MODULE_TYPE_MAIN_GAME(3)] -> [MODULE_TYPE_TOWN(1)]");
        assert_eq!(state.dungeon_entry, None);
    }

    #[test]
    fn room_visit_advances_only_after_successful_load_and_clears_prior_deaths() {
        let mut state = LogState {
            main_game: true,
            dungeon_entry: Some((7, Some(8))),
            room_visit: 1,
            ..LogState::default()
        };
        state.seen_deaths.insert((7, 8, 42));
        let send =
            "[09:10:11.012][T123][L1] [ETC] Send Move Map Packet : Map Pos (2, 0), Direction (1)";
        state.record(send);
        assert!(state.room_loading);
        state.record(
            "[09:10:11.012][T123][L1] [NET][TCP][RECV] [CMD RECV] 45 (Size : 2) Result : Fail",
        );
        assert_eq!(
            (
                state.room_visit,
                state.room_loading,
                state.room_move_failures
            ),
            (1, false, 1)
        );
        assert!(state.seen_deaths.contains(&(7, 8, 42)));
        state.record(send);
        state.record(
            "[09:10:11.012][T123][L1] [NET][TCP][RECV] [CMD RECV] 45 (Size : 1) Result : Ok",
        );
        state.record("[09:10:11.012][T123][L1] [ETC] mapIndex : 8");
        assert_eq!((state.room_visit, state.room_loading), (1, true));
        state.record(
            "[09:10:11.012][T123][L1] [NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok",
        );
        assert_eq!((state.room_visit, state.room_loading), (2, false));
        assert!(state.seen_deaths.is_empty());
    }

    #[test]
    fn dungeon_entry_can_confirm_loading_with_the_native_name_log() {
        let mut state = LogState::default();
        for message in [
            "[ETC] change module : [MODULE_TYPE_TOWN(1)] -> [MODULE_TYPE_SELECT_DUNGEON(2)]",
            "[PLAY]  - name          : Fixture (weekly)(129)",
            "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok",
            "[ETC] change module : [MODULE_TYPE_SELECT_DUNGEON(2)] -> [MODULE_TYPE_MAIN_GAME(3)]",
        ] {
            state.record(&format!("[09:10:11.012][T123][L1] {message}"));
        }
        assert_eq!(state.dungeon_entry, None);
        state.record("[09:10:11.012][T123][L1] [ETC] GAME CHANGE MODULE END");
        assert_eq!(state.dungeon_entry, Some((129, None)));
    }

    #[test]
    fn dungeon_entry_recovers_a_missing_select_transition_from_the_module_summary() {
        let mut log = room_log();
        log.state.main_game = false;
        log.state.dungeon_entry = None;
        const SELECT_SUMMARY: &str = "[ETC] VMem:[3577 MB]+[78 MB], Obj:[112] Ani:[2673], Timer:[53005], Apd:[5], Ctrl:[13034] Sdr:[194] Module:[1]->[MODULE_TYPE_SELECT_DUNGEON(2)]";
        const PRIMARY_SELECT: &str =
            "[ETC] change module : [MODULE_TYPE_TOWN(1)] -> [MODULE_TYPE_SELECT_DUNGEON(2)]";
        const MAIN: &str =
            "[ETC] change module : [MODULE_TYPE_SELECT_DUNGEON(2)] -> [MODULE_TYPE_MAIN_GAME(3)]";
        const ENTER: &str = "[ETC] Enter Dungeon : Fixture [11]";
        const LOAD_OK: &str = "[NET][TCP][RECV] [CMD RECV] 37 (Size : 1) Result : Ok";

        for message in [
            "[ETC] VMem:[3577 MB]+[78 MB] Module:[3]->[MODULE_TYPE_SELECT_DUNGEON(2)]",
            "[ETC] VMem:[3577 MB]+[78 MB] Module:[1]->[MODULE_TYPE_MAIN_GAME(3)]",
        ] {
            log_message(&mut log, message);
            assert!(!log.state.loading);
        }
        for message in [
            SELECT_SUMMARY,
            "[PLAY]  - name          : Fixture(11)",
            "[ETC] mapIndex : 58597",
            SELECT_SUMMARY,
            PRIMARY_SELECT,
            MAIN,
            ENTER,
        ] {
            log_message(&mut log, message);
        }
        assert_eq!(log.room_visit(), None);
        log_message(&mut log, LOAD_OK);
        log_message(&mut log, ENTER);
        assert_eq!(log.state.dungeon_entry, Some((11, Some(58597))));
        assert_eq!(log.room_progress(), Some((11, 2, false)));

        log_message(&mut log, "[ETC] mapIndex : 58598");
        log_message(&mut log, SELECT_SUMMARY);
        assert_eq!(log.room_progress(), Some((11, 2, true)));
        log_message(&mut log, LOAD_OK);
        assert_eq!(log.room_progress(), Some((11, 3, false)));
    }

    #[test]
    fn cinematic_tracks_each_dialogue_and_clears_on_scene_change() {
        let mut state = LogState::default();
        let record = |state: &mut LogState, msg: &str| {
            state.record(&format!("[09:10:11.012][T123][L1] {msg}"))
        };
        record(
            &mut state,
            "[ETC] change module : [MODULE_TYPE_SELECT_DUNGEON(2)] -> [MODULE_TYPE_MAIN_GAME(3)]",
        );
        assert!(state.popup_2555_open.is_none());
        record(&mut state, "[ETC] Open IRDPopupWindow Type : 2555");
        assert_eq!(state.popup_2555_open, Some(true));
        record(&mut state, "[ETC] Open IRDPopupWindow Type : 1817");
        assert_eq!(state.popup_1817_open, Some(true));
        for msg in [
            "[ETC] Close IRDPopupWindow Type : 1817",
            "[ETC] Close IRDPopupWindow Type : 2555",
            "[ETC] cinematic start 16500",
            "[ETC] Open IRDPopupWindow Type : 1003",
            "[ETC] Open IRDPopupWindow Type : 1003",
            "[ETC] Close IRDPopupWindow Type : 1003",
            "[ETC] Open IRDPopupWindow Type : 1003",
        ] {
            record(&mut state, msg);
        }
        let movie = state.cinematic.as_ref().unwrap();
        assert_eq!(
            (
                movie.id,
                movie.active,
                movie.dialogue_open,
                movie.dialogue_step
            ),
            (16500, true, true, 2)
        );
        assert_eq!(state.popup_2555_open, Some(false));
        assert_eq!(state.popup_1817_open, Some(false));
        record(&mut state, "[ETC] cinematic end");
        let movie = state.cinematic.as_ref().unwrap();
        assert_eq!((movie.active, movie.dialogue_open), (false, false));
        record(
            &mut state,
            "[ETC] change module : [MODULE_TYPE_MAIN_GAME(3)] -> [MODULE_TYPE_TOWN(1)]",
        );
        assert!(state.cinematic.is_none() && state.popup_2555_open.is_none());
        assert!(state.popup_1817_open.is_none());
    }

    #[test]
    fn cinematic_recovers_missing_start_from_active_scene_counts() {
        let mut log = room_log();
        for message in [
            "[ETC] cinematic start 14906",
            "[ETC] cinematic end",
            "[ETC] cinematic import Quest\\Cinematic\\Q14907.cmt",
            "[ETC] allSceneVector_ 0, currentSceneVector_ 0, lastCinematicIndex_ 14907",
        ] {
            log_message(&mut log, message);
        }
        assert_eq!(
            log.cinematic().unwrap(),
            serde_json::json!({"id":14906, "active":false, "dialogueOpen":false, "dialogueStep":0})
        );
        for message in [
            "[ETC] allSceneVector_ 24, currentSceneVector_ 0, lastCinematicIndex_ 14907",
            "[ETC] Open IRDPopupWindow Type : 1003",
            "[ETC] allSceneVector_ 18, currentSceneVector_ 0, lastCinematicIndex_ 14907",
            "[ETC] Close IRDPopupWindow Type : 1003",
            "[ETC] Open IRDPopupWindow Type : 1003",
        ] {
            log_message(&mut log, message);
        }
        assert_eq!(
            log.cinematic().unwrap(),
            serde_json::json!({"id":14907, "active":true, "dialogueOpen":true, "dialogueStep":2})
        );
        log_message(&mut log, "[ETC] cinematic end");
        assert_eq!(
            log.cinematic().unwrap(),
            serde_json::json!({"id":14907, "active":false, "dialogueOpen":false, "dialogueStep":2})
        );
    }

    #[test]
    fn skill_observation_requires_a_combat_record_and_expires_on_exit() {
        let mut state = LogState::default();
        let record = |state: &mut LogState, msg: &str| {
            state.record(&format!("[09:10:11.012][T123][L1] {msg}"));
        };
        let skill = "[PLAY] [USE SKILL][Hunter][Tester] Practice Shot(idx:75)";
        record(&mut state, skill);
        assert!(state.last_skill.is_none());
        record(
            &mut state,
            "[ETC] change module : [MODULE_TYPE_SELECT_DUNGEON(2)] -> [MODULE_TYPE_MAIN_GAME(3)]",
        );
        record(&mut state, skill);
        assert_eq!(state.last_skill.as_ref().unwrap()["skill_index"], 75);
        record(
            &mut state,
            "[PLAY] [USE SKILL][Hunter][Tester] Invalid(idx:-1)",
        );
        assert_eq!(state.skill_sequence, 1);
        record(&mut state, skill);
        assert_eq!(state.last_skill.as_ref().unwrap()["sequence"], 2);
        record(
            &mut state,
            "[ETC] change module : [MODULE_TYPE_MAIN_GAME(3)] -> [MODULE_TYPE_TOWN(1)]",
        );
        assert!(state.last_skill.is_none());
    }
}
