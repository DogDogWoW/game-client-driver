use crate::native::{image, pointer, read};
use dnf_native::{ActionOutcome, ActionPhase, DriverError, DriverResult, UiNode};
use serde_json::json;
use std::cmp::Ordering;

const MANAGER: usize = 0xC5B_7D70;
const FIND_POPUP: usize = 0x5B1_0C00;
const MENU_TABLE: usize = 0x82C_7EF0;
const SINK_TABLE: usize = 0x82C_8238;
const HANDLE_EVENT: usize = 0xFB_2560;
const SINK: usize = 0x4e8;
const CLICK_EVENT: u32 = 13;
const POPUP: usize = 2284;
const CONTROL_TABLE: usize = 0x9B4_BEB8;
pub(crate) const HUD_PREFIX: &str = "s9a5:main_menu:";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct HudButton {
    hud: usize,
    control: usize,
    owner: usize,
}

impl HudButton {
    // UI/HUD/2019StyleHUD/2019StyleMainHUD_Right.xui. The HUD polls this
    // CNButton and calls the menu controller, not a CLICK_BUTTON2 listener.
    pub(crate) fn active() -> Option<Self> {
        let base = binding()?;
        let (_, hud) = crate::skill_bar::hud(base)?;
        let (first, end) = popup_range(base, POPUP)?;
        if first != end
            || read(base + 0x4B4_2D02)? != *b"\x48\x8b\x8e\x88\0\0\0\xe8\x92\x3a\x8a\0"
            || read(base + 0x4B4_2D22)? != *b"\xe8\x59\xda\x06\0\x48\x8b\xc8\xe8\x81\xf7\x06\0"
            || read(base + 0x4BB_2B18)? != *b"\xba\xec\x08\0\0\x48\x8b\x0d\x4c\x52\xa0\x07"
            || read(base + 0x27_D490)? != *b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\xbf"
        {
            return None;
        }
        let panel = pointer(hud + 0x88)?;
        pointer(panel + 0x40)?;
        let find: unsafe extern "system" fn(usize, &mut [usize; 2], *const u16) -> usize =
            unsafe { std::mem::transmute(base + 0x53E_67A0) };
        let mut handle = [0; 2];
        let name = b"main_menu\0".map(u16::from);
        unsafe { find(panel, &mut handle, name.as_ptr()) };
        let [control, owner] = handle;
        if owner == 0 {
            return None;
        }
        // The native lookup returns a temporary shared_ptr. Only retain its
        // identity; re-resolve the button on the game thread before dispatch.
        let release: unsafe extern "system" fn(usize) =
            unsafe { std::mem::transmute(base + 0x27_D490) };
        let usable = pointer(control) == Some(base + CONTROL_TABLE)
            && read(control + 0xc0) == Some([1, 1])
            && read(owner + 8).is_some_and(|bytes| u32::from_le_bytes(bytes) > 1);
        unsafe { release(owner) };
        usable.then_some(Self {
            hud,
            control,
            owner,
        })
    }

    pub(crate) fn dispatch(self) -> DriverResult<ActionOutcome> {
        let base = binding()
            .filter(|_| Self::active() == Some(self))
            .ok_or_else(stale)?;
        let controller: unsafe extern "system" fn() -> usize =
            unsafe { std::mem::transmute(base + 0x4BB_0780) };
        let toggle: unsafe extern "system" fn(usize) =
            unsafe { std::mem::transmute(base + 0x4BB_24B0) };
        unsafe { toggle(controller()) };
        Ok(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: json!({"nativeId":"main_menu","popupType":POPUP,"transport":"xui"}),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Destination {
    CharacterSelect,
    Town,
}

impl Destination {
    pub(crate) fn for_scene(scene: Option<&str>, dungeon: bool) -> Option<Self> {
        match (scene, dungeon) {
            (Some("town"), false) => Some(Self::CharacterSelect),
            (Some("dungeon_loading"), true) => Some(Self::Town),
            _ => None,
        }
    }

    // UI/HUD/MainMenuWindowVer3.xui uses MainMenuStaticIconVer3 for both entries.
    fn control(self) -> u32 {
        match self {
            Self::CharacterSelect => 10022,
            Self::Town => 10024,
        }
    }

    pub(crate) fn button_id(self, epoch: u64) -> String {
        let action = match self {
            Self::CharacterSelect => "return_to_character_selection",
            Self::Town => "return_to_town",
        };
        format!("{}:{action}", menu_id(epoch))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct MenuButton {
    pub(crate) destination: Destination,
    menu: usize,
    control: usize,
    owner: usize,
}

fn binding() -> Option<usize> {
    let base = popup_binding()?;
    (pointer(base + SINK_TABLE)? == base + HANDLE_EVENT
        && read(base + HANDLE_EVENT)? == *b"\x48\x8b\xc4\x55\x41\x54\x41\x55\x41\x56\x41\x57")
        .then_some(base)
}

pub(crate) fn popup_binding() -> Option<usize> {
    let base = image()?;
    (read(base + FIND_POPUP)? == *b"\x48\x83\xec\x28\x48\x63\xc2\x48\x83\xc0\x10\x48\xc1\xe0\x05")
        .then_some(base)
}

pub(crate) fn active_popup(base: usize, kind: usize, table: usize) -> Option<usize> {
    let (first, end) = popup_range(base, kind)?;
    if end.checked_sub(first)? != size_of::<usize>() {
        return None;
    }
    let popup = pointer(first)?;
    (pointer(popup)? == base + table).then_some(popup)
}

pub(crate) fn popup_range(base: usize, kind: usize) -> Option<(usize, usize)> {
    let manager = pointer(base + MANAGER)?;
    let bucket = manager + ((kind + 0x10) << 5);
    Some((
        usize::from_le_bytes(read(bucket + 8)?),
        usize::from_le_bytes(read(bucket + 0x10)?),
    ))
}

pub(crate) fn supported() -> bool {
    binding().is_some()
}

impl MenuButton {
    pub(crate) fn active(destination: Destination) -> Option<Self> {
        let base = binding()?;
        let menu = active_popup(base, POPUP, MENU_TABLE)?;
        let sink = menu + SINK;
        if pointer(sink)? != base + SINK_TABLE || read::<1>(sink + 0x50)? != [0] {
            return None;
        }
        let node = menu_entry(pointer(sink + 0x2f0)?, destination.control())?;
        let control = pointer(node + 0x38)?;
        let owner = pointer(node + 0x40)?;
        (pointer(control)? == base + CONTROL_TABLE && u32::from_le_bytes(read(owner + 8)?) != 0)
            .then_some(Self {
                destination,
                menu,
                control,
                owner,
            })
    }

    pub(crate) fn dispatch(self) -> DriverResult<ActionOutcome> {
        let base = binding()
            .filter(|_| Self::active(self.destination) == Some(self))
            .ok_or_else(stale)?;
        let callback: unsafe extern "system" fn(usize, u32, u32) -> u32 =
            unsafe { std::mem::transmute(base + HANDLE_EVENT) };
        // Route through the same listener and scene gates as this menu item's click.
        let control = self.destination.control();
        unsafe { callback(self.menu + SINK, control, CLICK_EVENT) };
        Ok(ActionOutcome {
            status: ActionPhase::Dispatched,
            detail: json!({"popupType": POPUP, "controlId": control, "transport": "native_ui"}),
        })
    }
}

fn menu_entry(head: usize, control: u32) -> Option<usize> {
    let mut node = pointer(head + 8)?;
    for _ in 0..24 {
        if node == head || read::<1>(node + 0x19)? != [0] {
            return None;
        }
        let id = u32::from_le_bytes(read(node + 0x20)?);
        match control.cmp(&id) {
            Ordering::Less => node = pointer(node)?,
            Ordering::Greater => node = pointer(node + 0x10)?,
            Ordering::Equal => return Some(node),
        }
    }
    None
}

pub(crate) fn menu_id(epoch: u64) -> String {
    format!("s9a5:game_menu:{epoch}")
}

pub(crate) fn tree(
    epoch: u64,
    parent: Option<&str>,
    destination: Destination,
) -> DriverResult<Vec<UiNode>> {
    let (control, label) = match destination {
        Destination::CharacterSelect => ("Character_button", "选择角色"),
        Destination::Town => ("Town_button", "返回城镇"),
    };
    match parent {
        None => Ok(vec![UiNode {
            id: menu_id(epoch),
            role: "menu".into(),
            control_name: Some("game_menu".into()),
            visible: Some(true),
            has_children: true,
            ..UiNode::default()
        }]),
        Some(id) if id == menu_id(epoch) => Ok(vec![UiNode {
            id: destination.button_id(epoch),
            role: "button".into(),
            control_name: Some(control.into()),
            text: Some(label.into()),
            visible: Some(true),
            actions: vec![match destination {
                Destination::CharacterSelect => "dnf.character.return_to_roster",
                Destination::Town => "dnf.ui.return_to_town",
            }
            .into()],
            ..UiNode::default()
        }]),
        Some(id) if id == destination.button_id(epoch) => Ok(Vec::new()),
        Some(_) => Err(stale()),
    }
}

pub(crate) fn stale() -> DriverError {
    DriverError::new("stale_node", "Refresh the active S9A5 game menu")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_current_scene_and_menu_can_supply_a_return_button() {
        assert!(Destination::for_scene(Some("town"), true).is_none());
        assert!(Destination::for_scene(Some("dungeon_loading"), false).is_none());
        assert!(Destination::for_scene(Some("character_select"), false).is_none());
        let town = Destination::for_scene(Some("town"), false).unwrap();
        let dungeon = Destination::for_scene(Some("dungeon_loading"), true).unwrap();
        let entries = tree(2, Some(&menu_id(2)), town).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].control_name.as_deref(), Some("Character_button"));
        assert_eq!(entries[0].id, town.button_id(2));
        assert!(tree(2, Some(&entries[0].id), dungeon).is_err());
        assert!(tree(3, Some(&entries[0].id), town).is_err());
        assert_eq!(dungeon.button_id(2), "s9a5:game_menu:2:return_to_town");
    }
}
