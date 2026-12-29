//! Emoji picker data from the `emojis` crate (Unicode CLDR groups): one category per group, skin
//! tone variants left out (the default tone stands for them).

use emojis::{Group, SkinTone};

use super::icons::category as ic;

pub struct Category {
    /// Emoji shown on the category's tab.
    pub icon: &'static str,
    pub emojis: Vec<&'static str>,
}

#[allow(unreachable_patterns)]
fn icon(group: Group) -> &'static str {
    match group {
        Group::SmileysAndEmotion => ic::SMILEYS,
        Group::PeopleAndBody => ic::PEOPLE,
        Group::AnimalsAndNature => ic::NATURE,
        Group::FoodAndDrink => ic::FOOD,
        Group::TravelAndPlaces => ic::TRAVEL,
        Group::Activities => ic::ACTIVITIES,
        Group::Objects => ic::OBJECTS,
        Group::Symbols => ic::SYMBOLS,
        Group::Flags => ic::FLAGS,
        _ => ic::OTHER,
    }
}

/// All categories in display order; empty ones are dropped.
pub fn categories() -> Vec<Category> {
    Group::iter()
        .map(|group| {
            let emojis = group
                .emojis()
                .filter(|e| e.skin_tone().map_or(true, |t| t == SkinTone::Default))
                .map(|e| e.as_str())
                .collect::<Vec<_>>();
            Category { icon: icon(group), emojis }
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
        let mut icons: Vec<_> = cats.iter().map(|c| c.icon).collect();
        icons.sort_unstable();
        icons.dedup();
        assert_eq!(icons.len(), cats.len(), "tab icons are unique");
        for c in &cats {
            assert!(!c.emojis.is_empty(), "{} is empty", c.icon);
            for e in &c.emojis {
                let tone = emojis::get(e).and_then(|x| x.skin_tone());
                assert!(matches!(tone, None | Some(SkinTone::Default)), "{e} is a tone variant");
            }
        }
    }
}
