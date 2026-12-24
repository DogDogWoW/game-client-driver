//! Explicit, idle-only training read. The host validates the actor and page.
use serde_json::{json, Value};
use std::collections::BTreeMap;

// The skills affected by damage TP. 7:4 is the Vigilante shockwave source.
const COLUMNS: &[(u32, &[i32])] = &[
    (3, &[0, 1, 2, 3, 5, 6, 7, 8, 9]),
    (6, &[0, 1]),
    (7, &[0, 1, 2, 3, 4]),
    (108, &[0]),
    (109, &[0]),
    (110, &[0]),
    (112, &[0, 1, 2]),
    (113, &[0, 1]),
    (114, &[0]),
    (117, &[0, 1, 2, 3, 4]),
    (118, &[0, 3]),
    (119, &[0]),
    (120, &[0, 1]),
    (121, &[0]),
    (122, &[0, 1, 4, 6]),
    (124, &[0, 1, 2, 3]),
    (125, &[0, 1, 4, 7]),
    (128, &[0, 1, 2]),
    (129, &[0, 1, 2, 3, 4]),
];

// A native attack bonus is relative to 100. These are unit-factor attack
// coefficients before a move chooses its columns, not training damage amounts.
pub fn sample<S: Copy + Eq>(
    page: usize,
    skill: impl Fn(u32) -> Option<S>,
    level: impl Fn(S) -> i32,
    bonus: impl Fn(S, i32) -> i32,
    parameter: impl Fn(S, i32) -> i32,
) -> Option<Value> {
    let read_rank = |data: Option<S>| data.and_then(|s| u8::try_from(level(s)).ok());
    let attack_row = |id, columns: &[i32]| {
        let data = skill(id);
        let rank = read_rank(data);
        let learned = data.filter(|_| rank.is_some_and(|n| n != 0));
        let values = columns
            .iter()
            .map(|&column| {
                let value = learned.and_then(|s| bonus(s, column).checked_add(100));
                (column, value)
            })
            .collect::<BTreeMap<_, _>>();
        if skill(id) != data {
            return None;
        }
        Some(json!({"level":rank,"values":values}))
    };
    let mut rows = BTreeMap::new();
    for &(id, columns) in COLUMNS {
        rows.insert(id, attack_row(id, columns)?);
    }
    // Awakening choice is separate from the 19 skills affected by TP.
    let choice = skill(271);
    let rank = read_rank(choice);
    let first = attack_row(127, &[0, 1])?;
    let second = attack_row(133, &[0, 1])?;
    if skill(271) != choice {
        return None;
    }
    let awakening = json!({"level":rank,"columns":{"127":first,"133":second}});
    // TP 245 acts on the guard's static parameters, without augmenting damage.
    let guard = skill(111)
        .filter(|&s| (1..=255).contains(&level(s)))
        .map(|s| json!({"enabled":parameter(s, 3),"durationMs":parameter(s, 4)}));
    Some(json!({"page":page,"tpColumns":rows,"guard111":guard,"awakening271":awakening}))
}

// Unlike the generic skill bonus getter, the actor's basic attack getter
// includes +100 and supplies its own actor as the attack context.
pub fn basic_174(level: i32, coefficient: impl Fn(i32) -> i32) -> Option<Value> {
    if !(1..=255).contains(&level) {
        return None;
    }
    let [normal, jump, dash] = [8, 7, 15].map(coefficient);
    Some(json!({"level":level,"values":{"0":normal,"1":jump,"2":dash}}))
}

#[test]
fn training_tp_basic_174_preserves_action_to_column_mapping() {
    assert!(basic_174(0, |_| unreachable!()).is_none());
    assert_eq!(
        basic_174(110, |action| action + 1000),
        Some(json!({"level":110,"values":{"0":1008,"1":1007,"2":1015}}))
    );
}

#[test]
fn training_tp_reports_choice_separately_from_tp_damage() {
    let result = sample(
        0,
        Some,
        |id| match id {
            271 => 1,
            127 => 3,
            _ => 0,
        },
        |id, column| {
            assert_eq!(id, 127);
            300 + column
        },
        |_, _| unreachable!(),
    )
    .unwrap();
    assert_eq!(
        result["awakening271"],
        json!({"level":1,"columns":{
            "127":{"level":3,"values":{"0":400,"1":401}},
            "133":{"level":0,"values":{"0":null,"1":null}}
        }})
    );
    assert!(result["tpColumns"].get("127").is_none());
    assert!(result["tpColumns"].get("133").is_none());
}

#[test]
fn training_tp_separates_guard_and_omits_bonuses_for_unlearned_skills() {
    let result = sample(
        1,
        |id| (id != 108).then_some(id),
        |id| i32::from(id != 109),
        |id, column| {
            assert!(!matches!(id, 108 | 109 | 111));
            column + 50
        },
        |id, column| {
            assert_eq!(id, 111);
            if column == 3 {
                1
            } else {
                300
            }
        },
    )
    .unwrap();
    let rows = &result["tpColumns"];
    assert_eq!(rows.as_object().unwrap().len(), 19);
    assert!(rows["108"]["level"].is_null());
    assert_eq!(rows["109"]["level"], 0);
    assert!(rows["109"]["values"]["0"].is_null());
    assert_eq!(rows["7"]["values"]["4"], 154);
    assert_eq!(rows["114"]["values"]["0"], 150);
    assert_eq!(result["guard111"], json!({"enabled":1,"durationMs":300}));
}
