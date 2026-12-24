//! Public selector rows contain no native row index, credentials or entry conditions.
use super::{unique, MatchError};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    pub dungeon_id: u32,
    pub difficulty_index: u8,
}

impl Choice {
    pub fn value(self) -> Value {
        row(self.dungeon_id.into(), self.difficulty_index.into())
    }
}

pub fn row(dungeon: u64, difficulty: u64) -> Value {
    json!({"dungeonId":dungeon,"difficultyIndex":difficulty})
}

pub fn catalogue(region: u64, selected: Option<Value>, candidates: Vec<Value>) -> Value {
    json!({"regionId":region,"selected":selected,"candidates":candidates})
}

pub fn unique_index(rows: &[(usize, Choice)], id: u32) -> Result<usize, MatchError> {
    unique(
        rows.iter()
            .filter_map(|&(index, row)| (row.dungeon_id == id).then_some(index)),
    )
}

#[test]
fn the_catalogue_preserves_duplicates_but_selection_requires_one_native_row() {
    let a = Choice {
        dungeon_id: 7,
        difficulty_index: 2,
    };
    let b = Choice {
        difficulty_index: 3,
        ..a
    };
    assert_eq!(unique_index(&[(5, a)], 7), Ok(5));
    assert_eq!(unique_index(&[(5, a)], 8), Err(MatchError::Missing));
    assert_eq!(
        unique_index(&[(5, a), (9, b)], 7),
        Err(MatchError::Ambiguous)
    );
    let view = catalogue(4, Some(b.value()), vec![a.value(), b.value()]);
    assert_eq!(view["selected"], view["candidates"][1]);
    assert_eq!(
        view["candidates"][0],
        json!({"dungeonId":7,"difficultyIndex":2})
    );
    assert_eq!(
        catalogue(0, None, vec![]),
        json!({"regionId":0,"selected":null,"candidates":[]})
    );
}
