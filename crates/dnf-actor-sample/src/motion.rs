use super::axes;
use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub enum MotionLayout {
    Inline,
    External,
}

impl MotionLayout {
    pub fn position(self, raw: &[u8]) -> Option<[f32; 3]> {
        axes(
            raw,
            match self {
                Self::Inline => 8,
                Self::External => 0x45,
            },
        )
    }

    pub fn axes(self, raw: &[u8]) -> Option<([f32; 3], [f32; 3])> {
        let speed = match self {
            Self::Inline => 0x20,
            Self::External => 0x51,
        };
        Some((self.position(raw)?, axes(raw, speed)?))
    }

    pub fn decode(self, raw: &[u8]) -> Option<Value> {
        let (position, velocity) = self.axes(raw)?;
        let z = i32::from_le_bytes(raw.get(0x34..0x38)?.try_into().ok()?);
        Some(json!({"position":position, "velocity":velocity, "accelerationZ":z}))
    }
}

#[test]
fn position_only_does_not_require_a_complete_velocity() {
    let layout = MotionLayout::External;
    let raw = [0; 0x51];
    assert_eq!(layout.position(&raw), Some([0.0; 3]));
    assert!(layout.decode(&raw).is_none());
    assert!(MotionLayout::Inline.decode(&raw).is_some());
}
