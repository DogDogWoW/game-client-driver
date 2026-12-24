pub(crate) mod critical;
pub(crate) mod hp;
pub(crate) mod monster;

use crate::{
    client_log::ClientLog,
    game_menu, inventory,
    native::{pointer, read},
    roster::Binding,
    window_thread, world,
};
use dnf_native::{training::changed, UiContent};
use driver_api::{ActionOutcome, ActionPhase, DriverError, DriverResult, UiNode, UiReadCapability};
use serde_json::{json, Value};

mod cooldown;
mod cutting_shadow;
mod hunter;
pub(crate) use hunter::movement::held as held_movement;
pub(crate) use vigilante::air_before;
mod vigilante;
pub(crate) use vigilante::{held_guard, held_hp};

pub(crate) const DUNGEON: u32 = 5000;
pub(crate) const MAP: u32 = 36250;
pub(crate) const PREFIX: &str = "s9a5:training:";
pub(crate) const CAPABILITIES: &[UiReadCapability] = &[
    UiReadCapability {
        role: "window",
        fields: &[
            "node.visible",
            "value.panel",
            "value.dungeonId",
            "value.monsterName",
        ],
    },
    UiReadCapability {
        role: "button",
        fields: &[
            "node.visible",
            "node.enabled",
            "node.actions",
            "value.panel",
            "value.dungeonId",
            "value.choice",
            "value.nativeId",
            "value.nativeClass",
            "value.nativeEvent",
            "value.monsterName",
        ],
    },
];

// S9A5, UI/TimeTrainingRoom/TrainingDungeonMain.xui.
const POPUP: usize = 361;
const PANEL_TABLE: usize = 0x921_68E8;
const BUTTON_TABLE: usize = 0x9B4_BEB8;
const LISTENER_TABLE: usize = 0x921_9768;
const INVOKE: usize = 0x27_63D0;
const CLICK_BUTTON2: u32 = 13;
const RESET: usize = 2;
const RETURN: usize = 3;
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Control {
    Summon,
    Clear,
    Reset,
    Return,
}

impl Control {
    pub(crate) const ALL: [Self; 4] = [Self::Summon, Self::Clear, Self::Reset, Self::Return];

    pub(crate) fn action(self) -> &'static str {
        match self {
            Self::Summon => "dnf.training.summon",
            Self::Clear => "dnf.training.clear",
            Self::Reset => "dnf.training.reset_skill_cooldown",
            Self::Return => "dnf.training.return_to_town",
        }
    }
}

const CHOICES: [(&str, &str, usize); 4] = [
    ("summon", "btnSummon", 0x4A5_DFA0),
    ("clear", "btnUnSummon", 0x4A5_E7B0),
    ("reset_skill_cooldown", "btnResetSkillCoolTime", 0x4A5_CF30),
    ("return_to_town", "btnReturnToVillage", 0x4A5_CFF0),
];

fn binding() -> Option<usize> {
    let base = game_menu::popup_binding()?;
    (pointer(base + LISTENER_TABLE + 0x10)? == base + INVOKE
        && read(base + INVOKE)? == *b"\x4d\x8b\x09\x48\x8b\xc1\x48\x63\x49\x10"
        && read(base + 0x4A6_4591)? == *b"\x48\x8d\x05\x08\x9a\xff\xff"
        && read(base + 0x4A6_45C8)? == *b"\x48\x8d\x05\xe1\xa1\xff\xff")
        .then_some(base)
}

pub(crate) fn supported() -> bool {
    binding().is_some()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Button {
    control: usize,
    owner: usize,
    listener: usize,
    reset_cycle: Option<i32>,
    visible: bool,
    enabled: bool,
}

fn button(base: usize, panel: usize, index: usize) -> Result<Button, &'static str> {
    // TrainingDungeonMain stores these CNButton references in consecutive slots.
    let slot = panel + 0x550 + index * 0x10;
    let control = pointer(slot).ok_or("control")?;
    let owner = pointer(slot + 8).ok_or("owner")?;
    if pointer(control) != Some(base + BUTTON_TABLE) {
        return Err("control_type");
    }
    if u32::from_le_bytes(read(owner + 8).ok_or("owner")?) == 0 {
        return Err("expired");
    }
    let [visible, enabled] = read::<2>(control + 0xc0).ok_or("flags")?;
    let events = pointer(control + 0x508).ok_or("events")?;
    let listener =
        pointer(events + 0x20 + CLICK_BUTTON2 as usize * 0x40 + 0x38).ok_or("listener")?;
    if pointer(listener) != Some(base + LISTENER_TABLE) {
        return Err("listener_type");
    }
    let (reset_cycle, ready) = if index == RESET {
        if read(base + 0x4A6_4601) != Some(*b"\x48\x8d\x05\x28\x89\xff\xff")
            || read(base + 0x4A6_4624) != Some(*b"\xba\x0d\x00\x00\x00")
            || read(base + 0x63F_7720)
                != Some(*b"\x48\x63\xc1\x48\x8d\x0d\x36\xbb\x63\x07\x8b\x04\x81\xc3")
        {
            return Err("reset_binding");
        }
        let (cycle, ready) = cooldown::reset_cycle(base, panel).ok_or("reset_timer")?;
        (Some(cycle), ready)
    } else if index == RETURN {
        // The native listener checks the button and enters 4A65560. A return
        // already dispatched by this panel sets +708 until the panel closes.
        if read(base + 0x4A6_463A) != Some(*b"\x48\x8d\x05\xaf\x89\xff\xff")
            || read(base + 0x4A6_465D) != Some(*b"\xba\x0d\x00\x00\x00")
            || read(base + 0x4A6_5577) != Some(*b"\x80\xb9\x08\x07\x00\x00\x00")
        {
            return Err("return_binding");
        }
        (None, read(panel + 0x708) == Some([0]))
    } else {
        (None, true)
    };
    (pointer(listener + 8) == Some(base + CHOICES[index].2)
        && read::<4>(listener + 0x10) == Some([0; 4])
        && pointer(listener + 0x20) == Some(panel))
    .then_some(Button {
        control,
        owner,
        listener,
        reset_cycle,
        visible: visible == 1,
        enabled: enabled == 1 && ready,
    })
    .ok_or("listener_binding")
}

// The panel assigns monsterName from the active entry of the training selection model.
fn selected_monster(model: usize) -> Option<(u32, String)> {
    let start = pointer(model + 0xe0)?;
    let size = pointer(model + 0xe8)?.checked_sub(start)?;
    let index = u32::from_le_bytes(read(model + 0x180)?);
    if size % 0x98 != 0 || index as usize >= size / 0x98 {
        return None;
    }
    let name = start + index as usize * 0x98 + 0x60;
    Some((index, native_name(name)?))
}

pub(crate) fn hud_text(name: usize) -> Option<String> {
    if read::<8>(name.checked_add(16)?)? == [0; 8] {
        return Some(String::new());
    }
    native_name(name)
}

fn native_name(name: usize) -> Option<String> {
    let len = usize::from_le_bytes(read(name.checked_add(0x10)?)?);
    let capacity = usize::from_le_bytes(read(name + 0x18)?);
    if !(1..=64).contains(&len) || len > capacity {
        return None;
    }
    let text = if capacity >= 8 { pointer(name)? } else { name };
    let units: Vec<_> = (0..len)
        .map(|i| read(text + 2 * i).map(u16::from_le_bytes))
        .collect::<Option<_>>()?;
    String::from_utf16(&units).ok()
}

#[derive(PartialEq, Eq)]
struct Panel {
    visit: u64,
    actor: (usize, usize),
    popup: usize,
    selected: Option<(u32, String)>,
    buttons: [Result<Button, &'static str>; CHOICES.len()],
}

impl Panel {
    fn active(roster: Binding, visit: u64) -> Result<Self, &'static str> {
        let base = binding().ok_or("binding")?;
        if roster.scene() != Some("dungeon_loading") {
            return Err("native_scene");
        }
        if world::room_index(base, roster) != Some(MAP) {
            return Err("native_map");
        }
        let popup = game_menu::active_popup(base, POPUP, PANEL_TABLE).ok_or("popup_361")?;
        Ok(Self {
            visit,
            actor: world::player_actor(base).ok_or("player")?,
            popup,
            selected: pointer(base + 0xC59_CE18).and_then(selected_monster),
            buttons: std::array::from_fn(|i| button(base, popup, i)),
        })
    }

    fn content(&self, epoch: u64) -> Vec<UiContent> {
        let root = format!("{PREFIX}{epoch}");
        let monster = self.selected.as_ref().map(|(_, name)| name);
        let mut nodes = vec![UiContent {
            node: UiNode {
                id: root.clone(),
                role: "window".into(),
                control_name: Some("training_room".into()),
                visible: Some(true),
                has_children: true,
                ..Default::default()
            },
            value: Some(json!({"panel":"training","dungeonId":DUNGEON,"monsterName":monster})),
            ..Default::default()
        }];
        for (i, &(choice, native, _)) in CHOICES.iter().enumerate() {
            let Ok(button) = self.buttons[i] else {
                continue;
            };
            let mut node = UiNode {
                id: format!("{root}:{choice}"),
                role: "button".into(),
                control_name: Some(format!("training_{choice}")),
                visible: Some(button.visible),
                enabled: Some(button.enabled),
                ..Default::default()
            };
            if button.visible && button.enabled {
                node.actions.push(Control::ALL[i].action().into());
                node.native_operations = Some(node.actions.clone());
            }
            nodes.push(UiContent { node, value:Some(json!({"panel":"training","dungeonId":DUNGEON,
                "choice":choice,"nativeClass":"CNButton","nativeId":native,"nativeEvent":"CLICK_BUTTON2",
                "monsterName":monster})), ..Default::default() });
        }
        nodes
    }
}

fn stale() -> DriverError {
    DriverError::new(
        "stale_node",
        "Refresh the S9A5 training panel and selected target",
    )
}

fn context(log: &mut ClientLog, roster: Option<Binding>) -> Result<(Binding, u64), &'static str> {
    log.refresh();
    current_context(log, roster)
}

fn current_context(
    log: &ClientLog,
    roster: Option<Binding>,
) -> Result<(Binding, u64), &'static str> {
    match log.room_progress() {
        None => Err("dungeon_entry"),
        Some((_, _, true)) => Err("room_loading"),
        Some((DUNGEON, _, _)) if log.room_input_blocked() => Err("input_blocked"),
        Some((DUNGEON, visit, false)) => Ok((roster.ok_or("roster")?, visit)),
        _ => Err("dungeon_id"),
    }
}

pub(crate) struct Target {
    pub(crate) character: String,
    pub(crate) visit: u64,
}

// A read never opens the picker. A write additionally checks the live room
// cursor on the window thread and the same owner after the native listener.
pub(crate) fn control(
    log: &mut ClientLog,
    roster: Option<Binding>,
    target: Option<Target>,
    apply: impl FnOnce(usize, &dyn Fn() -> Option<usize>) -> DriverResult<Value> + Send + 'static,
) -> DriverResult<Value> {
    let (roster, visit) = context(log, roster).map_err(|_| stale())?;
    let mut observer = if let Some(expected) = &target {
        if expected.visit != visit || visit == 0 {
            return Err(stale());
        }
        Some(log.room_observer().ok_or_else(stale)?)
    } else {
        None
    };
    let mut result = window_thread::call(move || {
        let base = binding().ok_or_else(stale)?;
        let panel = Panel::active(roster, visit).map_err(|_| stale())?;
        let character = inventory::character_name(panel.actor.0);
        if let Some(expected) = target {
            if character.as_deref() != Some(&expected.character)
                || observer
                    .as_mut()
                    .and_then(|tail| context(tail, Some(roster)).ok())
                    .map(|(_, current)| current)
                    != Some(visit)
            {
                return Err(stale());
            }
        }
        let current = || {
            let now = Panel::active(roster, visit).ok()?;
            (now.actor == panel.actor && now.popup == panel.popup).then_some(now.popup)
        };
        let mut detail = apply(base, &current)?;
        if current().is_none() || inventory::character_name(panel.actor.0) != character {
            return Err(after_control(&detail));
        }
        detail["character"] = json!(character);
        detail["visitId"] = json!(visit);
        Ok(detail)
    })?;
    if context(log, Some(roster)).map(|(_, v)| v) != Ok(visit) {
        return Err(after_control(&result));
    }
    result["dispatched"] = json!(changed(&result));
    Ok(result)
}

fn after_control(detail: &Value) -> DriverError {
    if changed(detail) {
        DriverError::new(
            "OUTCOME_UNKNOWN",
            "The training owner changed after activating a control",
        )
    } else {
        stale()
    }
}

// The training summary at 0x4737080 adds the damage column from every DPS row.
// Read the same rows without opening the DPS window or changing its cached sum.
// 4735E14 looks up the local actor's virtual A88 name at node +28.
// 4735AD4 matches the signed skill key, 47362C8 initializes the separate
// per-skill counter to one. Only attribute rows of a single matching actor.
fn damage_owner(base: usize, actor: usize) -> Option<String> {
    if pointer(pointer(actor)?.checked_add(0xa88)?)? != base + 0x520ff80
        || read(base + 0x520ff80)? != *b"\x48\x8b\x81\x10\x0b\x00\x00\xc3"
        || read(base + 0x4735e20)? != *b"\xff\x92\x88\x0a\x00\x00"
        || read(base + 0x4735ecc)? != *b"\x4c\x8d\x52\x28\x48\x83\x7a\x40\x08"
        || read(base + 0x4735ad4)? != *b"\x39\x1f"
        || read(base + 0x47362c8)? != *b"\x44\x89\x75\xe0\xbb\x01\x00\x00\x00"
    {
        return None;
    }
    inventory::character_name(actor)
}

fn totals(base: usize, actor: usize) -> Option<(u64, u64, Option<serde_json::Value>)> {
    if read(base + 0x473_709C)? != *b"\x4c\x8b\x25\x3d\xed\xe5\x07"
        || read(base + 0x473_713D)? != *b"\x4c\x03\x7f\x08"
        || read(base + 0x473_715F)? != *b"\x48\x81\xc7\x88\x00\x00\x00"
        || read(base + 0x473_37C1)? != *b"\x48\x01\x7b\x08"
        || read(base + 0x473_3906)? != *b"\xff\x43\x58"
    {
        return None;
    }
    // 47359E0 matches all three values. 47363C2 stores the event code
    // separately from the skill key. Preserve all rows and the aggregate.
    let metadata = read(base + 0x4735b0c) == Some(*b"\x4c\x8d\x47\x38\x48\x83\x7f\x50\x08\x72\x03")
        && read(base + 0x4735b1a) == Some(*b"\x48\x8b\x57\x48\x49\x3b\x55\x18")
        && read(base + 0x4735b30) == Some(*b"\x0f\xb7\x01\x66\x42\x39\x04\x01")
        && read(base + 0x4735b69) == Some(*b"\x39\x47\x2c\x0f\x84")
        && read(base + 0x47363c2) == Some(*b"\x8b\x44\x24\x2c\x89\x45\x0c");
    sum_rows(
        pointer(base + 0xC59_5DE0)?,
        usize::from_le_bytes(read(base + 0xC59_5DE8)?),
        damage_owner(base, actor).as_deref(),
        metadata,
    )
}

fn sum_rows(
    head: usize,
    count: usize,
    owner: Option<&str>,
    metadata: bool,
) -> Option<(u64, u64, Option<serde_json::Value>)> {
    if count > 256 || read::<1>(head + 0x19)? != [1] {
        return None;
    }
    let mut pending = vec![pointer(head + 8)?];
    let mut seen = std::collections::BTreeSet::new();
    let (mut damage, mut hits) = (0u64, 0u64);
    let mut rows = owner.filter(|_| count <= 1).map(|_| Vec::new());
    let mut budget = 2048;
    while let Some(node) = pending.pop() {
        if node == head {
            continue;
        }
        if seen.len() >= count || !seen.insert(node) || read::<1>(node + 0x19)? != [0] {
            return None;
        }
        pending.extend([pointer(node)?, pointer(node + 0x10)?]);
        let begin = usize::from_le_bytes(read(node + 0x50)?);
        let end = usize::from_le_bytes(read(node + 0x58)?);
        let size = end.checked_sub(begin)?;
        if size % 0x88 != 0 || size / 0x88 > budget || (begin == 0 && size != 0) {
            return None;
        }
        budget -= size / 0x88;
        if rows.is_some()
            && (native_name(node.checked_add(0x28)?).as_deref() != owner
                || pointer(node + 0x60).unwrap_or(0) < end
                || pointer(node + 8) != Some(head))
        {
            rows = None;
        }
        for row in (begin..end).step_by(0x88) {
            let amount = u64::from_le_bytes(read(row + 8)?);
            let hit_count = u32::from_le_bytes(read(row + 0x58)?);
            damage = damage.checked_add(amount)?;
            hits = hits.checked_add(u64::from(hit_count))?;
            if let Some(local) = &mut rows {
                if let Some(key) = read::<8>(row) {
                    let skill = i32::from_le_bytes(key[..4].try_into().ok()?);
                    let count = u32::from_le_bytes(key[4..].try_into().ok()?);
                    let mut value =
                        json!({"skillKey":skill,"count":count,"damage":amount,"hits":hit_count});
                    if metadata {
                        if let Some(kind) = read(row + 0x2c).map(i32::from_le_bytes) {
                            value["rowKind"] = json!(kind);
                        }
                        if let Some(text) = native_name(row + 0x38) {
                            value["rowText"] = json!(text);
                        } else if read::<8>(row + 0x48) == Some([0; 8]) {
                            value["rowText"] = json!("");
                        }
                    }
                    local.push(value);
                } else {
                    rows = None;
                }
            }
        }
    }
    let local = rows.map(|rows| json!({"total":damage,"rows":rows}));
    (seen.len() == count).then_some((damage, hits, local))
}

// Career-specific diagnostics are only collected on demand. One window
// job owns the entire sample and validates both ends of the observation.
pub(crate) fn observe(
    log: &mut ClientLog,
    roster: Option<Binding>,
    idle: bool,
    read_sample: impl FnOnce(usize, Binding, (usize, usize)) -> Option<Value> + Send + 'static,
) -> DriverResult<(Value, Value)> {
    let (roster, visit) = context(log, roster)
        .map_err(|_| DriverError::new("wrong_scene", "Expected the Vigilante in training"))?;
    let (value, character) = window_thread::call(move || {
        let base = binding().ok_or_else(stale)?;
        let panel = Panel::active(roster, visit).map_err(|_| stale())?;
        let ready = || {
            hunter::career(base, panel.actor) == Some((16, 4))
                && (!idle || read::<4>(panel.actor.0 + 0x4964) == Some([0; 4]))
        };
        if !ready() {
            return Err(stale());
        }
        let character = inventory::character_name(panel.actor.0);
        let sample = read_sample(base, roster, panel.actor).ok_or_else(stale)?;
        let now = Panel::active(roster, visit).map_err(|_| stale())?;
        if now.actor != panel.actor || now.popup != panel.popup || !ready() {
            return Err(stale());
        }
        Ok((sample, character))
    })?;
    if context(log, Some(roster)).map(|(_, current)| current) != Ok(visit) {
        return Err(stale());
    }
    Ok((
        value,
        json!({"character":character,"visitId":visit,"dungeonId":DUNGEON,"mapIndex":MAP}),
    ))
}

pub(crate) fn skill_objects(
    base: usize,
    roster: Binding,
    actor: (usize, usize),
    templates: &'static [u32],
) -> Option<Value> {
    let objects = crate::room_enemies::skill_objects(
        templates,
        base,
        roster,
        actor,
        hunter::movement::projectile_position,
    );
    Some(json!({"objects":objects}))
}

pub(crate) fn cutting_shadow(base: usize, roster: Binding, actor: (usize, usize)) -> Option<Value> {
    cutting_shadow::sample(base, roster, actor)
}

pub(crate) fn shortcut_icons(base: usize, _: Binding, actor: (usize, usize)) -> Option<Value> {
    vigilante::shortcut_icons(base, actor)
}

pub(crate) fn buff(base: usize, _: Binding, actor: (usize, usize)) -> Option<Value> {
    Some(hunter::buff115(base, actor))
}

// The log identifies the visit. The native maze identifies the actual cell.
// A training visit must never be accepted as an ordinary comparison.
fn ordinary_context(progress: Option<(u32, u64, bool)>, blocked: bool) -> Option<(u32, u64)> {
    let (dungeon, visit, loading) = progress?;
    (dungeon != 0 && dungeon != DUNGEON && visit != 0 && !loading && !blocked)
        .then_some((dungeon, visit))
}

pub(crate) fn ordinary_visit(log: &mut ClientLog) -> Option<u64> {
    log.refresh();
    ordinary_context(log.room_progress(), log.room_input_blocked()).map(|(_, visit)| visit)
}

fn ordinary_sample(base: usize, roster: Binding) -> Option<(world::DungeonCell, (usize, usize))> {
    if roster.scene() != Some("dungeon_loading") {
        return None;
    }
    let cell = world::dungeon_cell(base, roster)?;
    if cell.map_index == MAP {
        return None;
    }
    let actor = world::dungeon_actor(base)?;
    (hunter::career(base, actor)? == (16, 4)).then_some((cell, actor))
}

pub(crate) fn ordinary_actor(base: usize, roster: Binding) -> Option<(usize, usize)> {
    ordinary_sample(base, roster).map(|(_, actor)| actor)
}

pub(crate) fn ordinary_vigilante(
    log: &mut ClientLog,
    roster: Option<Binding>,
) -> DriverResult<Value> {
    let unavailable = || {
        DriverError::new(
            "wrong_scene",
            "Expected the Vigilante in a loaded ordinary room",
        )
    };
    let roster = roster.ok_or_else(unavailable)?;
    log.refresh();
    let (dungeon, visit) =
        ordinary_context(log.room_progress(), log.room_input_blocked()).ok_or_else(unavailable)?;
    let epoch = log.control_epoch();
    let result = window_thread::call(move || {
        let base = crate::native::image().ok_or_else(unavailable)?;
        let (cell, actor) = ordinary_sample(base, roster).ok_or_else(unavailable)?;
        let state = world::held_action_state(base, actor);
        let weapon = inventory::binding().and_then(|base| inventory::weapon_status(base, actor.0));
        let view = vigilante::sample(base, actor).ok_or_else(unavailable)?;
        let cooldown = cooldown::sample(base, actor).and_then(|data| {
            data["slots"]
                .as_array()?
                .iter()
                .find(|s| s["skillId"] == 111)?["cooldownMs"]
                .as_u64()
        });
        if ordinary_sample(base, roster) != Some((cell, actor)) {
            return Err(stale());
        }
        Ok(
            json!({"dungeonId":dungeon,"mapIndex":cell.map_index,"visit":visit,
            "actorCareer":{"job":16,"grow":4},"weapon":weapon,"vigilante":view,
            "combatActionState":state,"cooldown111Ms":cooldown}),
        )
    })?;
    log.refresh();
    if log.control_epoch() != epoch
        || ordinary_context(log.room_progress(), log.room_input_blocked()) != Some((dungeon, visit))
    {
        return Err(stale());
    }
    Ok(result)
}

pub(crate) fn diagnostic(
    log: &mut ClientLog,
    roster: Option<Binding>,
) -> DriverResult<serde_json::Value> {
    let sample = match context(log, roster) {
        Ok((roster, visit)) => window_thread::call(move || {
            Ok(Panel::active(roster, visit).and_then(|panel| {
                let weapon = inventory::binding()
                    .and_then(|base| inventory::weapon_status(base, panel.actor.0));
                let base = binding();
                let career = base.and_then(|base| hunter::career(base, panel.actor));
                let hunter = base
                    .filter(|_| career == Some((16, 3)))
                    .and_then(|base| hunter::sample(base, panel.actor, roster));
                let vigilante = base
                    .filter(|_| career == Some((16, 4)))
                    .and_then(|base| vigilante::sample(base, panel.actor));
                let cooldowns = base.and_then(|base| cooldown::sample(base, panel.actor));
                let totals = base.and_then(|base| totals(base, panel.actor.0));
                let character = inventory::character_name(panel.actor.0);
                let now = Panel::active(roster, visit)?;
                if now.actor != panel.actor || now.popup != panel.popup {
                    return Err("panel_changed");
                }
                Ok((
                    panel, totals, weapon, career, hunter, vigilante, cooldowns, character,
                ))
            }))
        })?,
        Err(reason) => Err(reason),
    };
    Ok(match sample {
        Err(reason) => json!({"active":false,"reason":reason,"dungeonEntry":log.dungeon_entry()}),
        Ok((panel, totals, weapon, career, hunter, vigilante, cooldowns, character)) => {
            if context(log, roster).map(|(_, visit)| visit) != Ok(panel.visit) {
                return Err(stale());
            }
            let (damage, hits, rows) =
                totals.map_or((None, None, None), |(d, h, r)| (Some(d), Some(h), r));
            let [summon, clear, reset, town] = panel.buttons.map(|button| match button {
                Ok(b) => json!({"visible":b.visible,"enabled":b.enabled}),
                Err(reason) => json!({"reason":reason}),
            });
            json!({"active":true,"character":character,"visit":panel.visit,"summon":summon,"clear":clear,
                "resetSkillCooldown":reset,"returnToTown":town,"skillCooldowns":cooldowns,
                "totalDamage":damage,"hitCount":hits,"weapon":weapon,"hunter":hunter,
                "actorCareer":career.map(|(job,grow)| json!({"job":job,"grow":grow})),
                "vigilante":vigilante,"trainingDamage":rows,
                "monsterName":panel.selected.map(|(_, name)| name)})
        }
    })
}

#[derive(Default)]
pub(crate) struct View {
    epoch: u64,
    control_epoch: u64,
    listed: bool,
    panel: Option<Panel>,
}

impl View {
    pub(crate) fn refresh(
        &mut self,
        log: &ClientLog,
        roster: Option<Binding>,
    ) -> DriverResult<bool> {
        let current = match current_context(log, roster) {
            Ok((roster, visit)) => {
                window_thread::call(move || Ok(Panel::active(roster, visit).ok()))?
            }
            Err(_) => None,
        };
        self.update(current, log.control_epoch());
        Ok(self.panel.is_some())
    }

    fn update(&mut self, current: Option<Panel>, control_epoch: u64) {
        if self.panel != current || self.control_epoch != control_epoch {
            self.epoch = self.epoch.wrapping_add(1);
            self.panel = current;
            self.control_epoch = control_epoch;
            self.listed = false;
        }
    }

    pub(crate) fn tree(&mut self, parent: Option<&str>) -> DriverResult<Vec<UiNode>> {
        let mut nodes = self
            .panel
            .as_ref()
            .ok_or_else(stale)?
            .content(self.epoch)
            .into_iter()
            .map(|c| c.node);
        let root = nodes.next().ok_or_else(stale)?;
        match parent {
            None => Ok(vec![root]),
            Some(id) if id == root.id => {
                self.listed = true;
                Ok(nodes.collect())
            }
            Some(id) if nodes.any(|n| n.id == id) => Ok(Vec::new()),
            _ => Err(stale()),
        }
    }

    pub(crate) fn read(&self, id: &str) -> DriverResult<driver_api::UiContent> {
        self.panel
            .as_ref()
            .ok_or_else(stale)?
            .content(self.epoch)
            .into_iter()
            .find(|c| c.node.id == id)
            .map(Into::into)
            .ok_or_else(stale)
    }

    fn take(&mut self, control: Control, id: &str, epoch: u64) -> DriverResult<Panel> {
        let i = control as usize;
        if !self.listed
            || self.control_epoch != epoch
            || id != format!("{PREFIX}{}:{}", self.epoch, CHOICES[i].0)
            || !self
                .panel
                .as_ref()
                .and_then(|panel| panel.buttons[i].ok())
                .is_some_and(|button| button.visible && button.enabled)
        {
            return Err(stale());
        }
        self.listed = false;
        self.panel.take().ok_or_else(stale)
    }

    pub(crate) fn activate(
        &mut self,
        log: &mut ClientLog,
        roster: Option<Binding>,
        control: Control,
        id: &str,
    ) -> DriverResult<ActionOutcome> {
        let i = control as usize;
        let (roster, visit) = context(log, roster).map_err(|_| stale())?;
        let epoch = log.control_epoch();
        let panel = self.take(control, id, epoch)?;
        let mut observer = log.room_observer().ok_or_else(stale)?;
        window_thread::call(move || {
            let button = panel.buttons[i]
                .ok()
                .filter(|b| b.visible && b.enabled)
                .ok_or_else(stale)?;
            if context(&mut observer, Some(roster)).map(|(_, v)| v) != Ok(visit)
                || observer.control_epoch() != epoch
                || Panel::active(roster, visit).as_ref() != Ok(&panel)
            {
                return Err(stale());
            }
            let base = binding().ok_or_else(stale)?;
            // Invoke the live CNButton's registered CLICK_BUTTON2 function object.
            // Its vtable thunk takes references to the event and both payloads.
            let invoke: unsafe extern "system" fn(usize, &u32, &usize, &usize) =
                unsafe { std::mem::transmute(base + INVOKE) };
            unsafe { invoke(button.listener, &CLICK_BUTTON2, &0, &0) };
            let (choice, native, _) = CHOICES[i];
            Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!({"dispatched":true,"dispatchPath":"xui","visitId":visit,"panel":"training","dungeonId":DUNGEON,"choice":choice,"nativeId":native,
                    "nativeEvent":"CLICK_BUTTON2","transport":"xui","monsterName":panel.selected.map(|(_, name)|name)}),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn training_damage_accumulates_rows_and_rejects_inconsistent_trees() {
        let mut head = [0usize; 4];
        let sentinel = head.as_ptr() as usize;
        head[1] = sentinel;
        head[3] = 0x101;
        assert_eq!(
            sum_rows(sentinel, 0, Some("QA"), false),
            Some((0, 0, Some(json!({"total":0,"rows":[]}))))
        );
        let mut rows = [0usize; 2 * 0x88 / 8];
        rows[0] = 122 + (1usize << 32);
        rows[1] = 5_000_000_000;
        rows[0x58 / 8] = 4;
        rows[(0x88 + 8) / 8] = 123;
        rows[(0x88 + 0x58) / 8] = 2;
        let mut node = [0usize; 0x68 / 8];
        node[0] = sentinel;
        node[1] = sentinel;
        node[2] = sentinel;
        node[0x28 / 8] = 0x0041_0051;
        node[0x38 / 8] = 2;
        node[0x40 / 8] = 7;
        node[0x50 / 8] = rows.as_ptr() as usize;
        node[0x58 / 8] = rows.as_ptr() as usize + size_of_val(&rows);
        head[1] = node.as_ptr() as usize;
        node[0x60 / 8] = node[0x58 / 8];
        std::hint::black_box(&node);
        let total = sum_rows(sentinel, 1, Some("QA"), false).unwrap();
        assert_eq!((total.0, total.1), (5_000_000_123, 6));
        assert_eq!(
            total.2.unwrap()["rows"][0],
            json!({"skillKey":122,"count":1,"damage":5_000_000_000u64,"hits":4})
        );
        rows[0x28 / 8] = 3usize << 32;
        rows[0x38 / 8] = 0x5996;
        rows[0x48 / 8] = 1;
        rows[0x50 / 8] = 7;
        rows[0x88 / 8] = 122;
        rows[(0x88 + 0x28) / 8] = 2usize << 32;
        std::hint::black_box(&rows);
        let annotated = sum_rows(sentinel, 1, Some("QA"), true).unwrap().2.unwrap();
        assert_eq!(annotated["rows"][0]["rowText"], "妖");
        assert_eq!(annotated["rows"][0]["rowKind"], 3);
        assert_eq!(annotated["rows"][1]["rowText"], "");
        assert_eq!(annotated["rows"][1]["rowKind"], 2);
        assert_eq!(annotated["total"], 5_000_000_123u64);
        assert_eq!(
            sum_rows(sentinel, 1, Some("other"), true),
            Some((5_000_000_123, 6, None))
        );
        assert_eq!(sum_rows(sentinel, 2, None, false), None);
        node[0] = head[1];
        assert_eq!(sum_rows(sentinel, 2, None, false), None);
        node[0] = sentinel;
        node[0x58 / 8] -= 1;
        std::hint::black_box(&node);
        assert_eq!(sum_rows(sentinel, 1, None, false), None);
    }

    #[test]
    fn ordinary_context_requires_a_distinct_ready_visit_not_a_sample_dungeon() {
        for id in [21, 3141, 8207] {
            let first = ordinary_context(Some((id, 3, false)), false);
            assert_eq!(first, Some((id, 3)));
            assert_ne!(first, ordinary_context(Some((id, 4, false)), false));
            assert_eq!(ordinary_context(Some((id, 3, true)), false), None);
            assert_eq!(ordinary_context(Some((id, 3, false)), true), None);
        }
        assert_eq!(ordinary_context(Some((DUNGEON, 3, false)), false), None);
        assert_eq!(ordinary_context(Some((1, 0, false)), false), None);
        assert_eq!(ordinary_context(None, false), None);
    }

    #[test]
    fn training_control_loss_after_submission_stays_unknown() {
        assert_eq!(
            after_control(&json!({"changed":true})).code,
            "OUTCOME_UNKNOWN"
        );
        assert_eq!(
            after_control(&json!({"status":"submitted"})).code,
            "OUTCOME_UNKNOWN"
        );
        assert_eq!(after_control(&json!({"changed":false})).code, "stale_node");
    }

    #[test]
    fn training_targets_and_stale_nodes() {
        let mut rows = [0u8; 0x98 * 2];
        let offset = 0x98 + 0x60;
        rows[offset..offset + 4].copy_from_slice(&[0x99, 0x6c, 0x8b, 0x88]);
        rows[offset + 0x10] = 2;
        rows[offset + 0x18] = 7;
        let mut model = [0usize; 0x188 / 8];
        model[0xe0 / 8] = rows.as_ptr() as usize;
        model[0xe8 / 8] = rows.as_ptr() as usize + rows.len();
        model[0x180 / 8] = 1;
        let target = selected_monster(model.as_ptr() as usize);
        assert_eq!(target.as_ref().unwrap().1, "沙袋");
        model[0x180 / 8] = 2;
        assert_eq!(selected_monster(model.as_ptr() as usize), None);
        let summon = Button {
            control: 11,
            owner: 12,
            listener: 13,
            reset_cycle: None,
            visible: true,
            enabled: true,
        };
        let mut view = View {
            epoch: 7,
            listed: false,
            control_epoch: 12,
            panel: Some(Panel {
                visit: 1,
                actor: (1, 2),
                popup: 3,
                selected: target,
                buttons: [
                    Ok(summon),
                    Ok(Button {
                        enabled: false,
                        ..summon
                    }),
                    Ok(Button {
                        control: 21,
                        owner: 22,
                        listener: 23,
                        reset_cycle: Some(-1000),
                        ..summon
                    }),
                    Ok(Button {
                        control: 31,
                        owner: 32,
                        listener: 33,
                        ..summon
                    }),
                ],
            }),
        };
        let root = view.tree(None).unwrap().pop().unwrap();
        assert!(view
            .take(Control::Summon, "s9a5:training:7:summon", 12)
            .is_err());
        let buttons = view.tree(Some(&root.id)).unwrap();
        assert!(view.take(Control::Return, &buttons[0].id, 12).is_err());
        assert!(view.take(Control::Clear, &buttons[1].id, 12).is_err());
        assert!(view.take(Control::Summon, &buttons[0].id, 13).is_err());
        assert_eq!(buttons[0].control_name.as_deref(), Some("training_summon"));
        assert_eq!(buttons[0].actions, ["dnf.training.summon"]);
        assert!(buttons[1].actions.is_empty());
        assert_eq!(
            buttons[RESET].control_name.as_deref(),
            Some("training_reset_skill_cooldown")
        );
        assert_eq!(
            buttons[RESET].actions,
            ["dnf.training.reset_skill_cooldown"]
        );
        let reset = view
            .read(&buttons[RESET].id)
            .unwrap()
            .fields
            .remove("value")
            .unwrap();
        assert_eq!(reset["nativeId"], "btnResetSkillCoolTime");
        assert_eq!(reset["choice"], "reset_skill_cooldown");
        assert_eq!(reset["nativeEvent"], "CLICK_BUTTON2");
        let town = view.read(&buttons[RETURN].id).unwrap();
        assert_eq!(town.node.actions, ["dnf.training.return_to_town"]);
        let value = &town.fields["value"];
        assert_eq!(value["choice"], "return_to_town");
        assert_eq!(value["nativeId"], "btnReturnToVillage");
        assert_eq!(value["nativeEvent"], "CLICK_BUTTON2");
        let value = view
            .read(&buttons[0].id)
            .unwrap()
            .fields
            .remove("value")
            .unwrap();
        assert_eq!(value["monsterName"], "沙袋");
        assert_eq!(value["dungeonId"], 5000);
        assert_eq!(value["choice"], "summon");
        let panel = view.take(Control::Summon, &buttons[0].id, 12).unwrap();
        assert!(view.take(Control::Summon, &buttons[0].id, 12).is_err());
        view.update(Some(panel), 13);
        assert!(view.read(&buttons[0].id).is_err());
        assert!(view.read(&buttons[RESET].id).is_err());
        assert!(view.read(&buttons[RETURN].id).is_err());
        assert!(view.tree(Some(&root.id)).is_err());
    }
}
