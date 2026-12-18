//! Emoji picker data from the `emojis` crate (Unicode CLDR groups): one category per group, skin
//! tone variants left out (the default tone stands for them).

use emojis::{Group, SkinTone};

use super::icons::category as ic;

pub struct Category {
    pub label: &'static str,
    /// Emoji shown on the category's tab.
    pub icon: &'static str,
    pub emojis: Vec<&'static str>,
}

#[allow(unreachable_patterns)]
fn label_and_icon(group: Group) -> (&'static str, &'static str) {
    match group {
        Group::SmileysAndEmotion => ("Smileys", ic::SMILEYS),
        Group::PeopleAndBody => ("People", ic::PEOPLE),
        Group::AnimalsAndNature => ("Nature", ic::NATURE),
        Group::FoodAndDrink => ("Food", ic::FOOD),
        Group::TravelAndPlaces => ("Travel", ic::TRAVEL),
        Group::Activities => ("Activities", ic::ACTIVITIES),
        Group::Objects => ("Objects", ic::OBJECTS),
        Group::Symbols => ("Symbols", ic::SYMBOLS),
        Group::Flags => ("Flags", ic::FLAGS),
        _ => ("Other", ic::OTHER),
    }
}

/// All categories in display order; empty ones are dropped.
pub fn categories() -> Vec<Category> {
    Group::iter()
        .map(|group| {
            let (label, icon) = label_and_icon(group);
            let emojis = group
                .emojis()
                .filter(|e| e.skin_tone().map_or(true, |t| t == SkinTone::Default))
                .map(|e| e.as_str())
                .collect::<Vec<_>>();
            Category { label, icon, emojis }
        })
        .filter(|c| !c.emojis.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_are_filled_unique_and_without_skin_tone_variants() {
        let cats = categories();
        assert!(!cats.is_empty());
        let mut labels: Vec<_> = cats.iter().map(|c| c.label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), cats.len(), "labels are unique");
        for c in &cats {
            assert!(!c.emojis.is_empty(), "{} is empty", c.label);
            for e in &c.emojis {
                let tone = emojis::get(e).and_then(|x| x.skin_tone());
                assert!(matches!(tone, None | Some(SkinTone::Default)), "{e} is a tone variant");
            }
        }
    }
}
