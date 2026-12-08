//! Manual content-set selection for the loaded map context.
//!
//! A conditional placement map stores one content-set name, and several maps
//! can carry the same name. The sets an area presents are therefore exactly
//! the names its decoded maps carry; a selection is a set of those names.
//! Nothing here invents an alternative, an order or an exclusivity that the
//! data does not store, and the base preview is a preview, not a native
//! default.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use lforge_world_runtime::ContentSelection;

/// How many member maps one set names before the rest are counted instead.
pub(crate) const SHOWN_MEMBERS: usize = 6;

/// One decoded map as the selection control presents it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MapFact {
    /// Resolved map name, when a name table holds it.
    pub name: Option<String>,
    /// The stored map-name hash, which identifies the map without a table.
    pub name_hash32: Option<u32>,
    /// The canonical entry name, used when the map has neither.
    pub entry_name: String,
    /// A short archive and row identity that separates maps sharing a label.
    pub identity: String,
    pub tier: &'static str,
    pub entities: usize,
}

/// One content set of the loaded area and the maps that carry it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SetChoice {
    pub name: u32,
    pub maps: usize,
    pub entities: usize,
    /// Labels of the member maps, at most [`SHOWN_MEMBERS`].
    pub members: Vec<String>,
    /// Member maps the label list leaves out.
    pub hidden: usize,
}

/// The manual selection: the base preview, the diagnostic union, or named sets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ManualContent {
    /// Streamed maps only. A preview, not a verified native default.
    #[default]
    Base,
    /// Every decoded map, conditional content included.
    All,
    /// Streamed maps plus the conditional maps of the listed sets.
    Sets(BTreeSet<u32>),
}

impl ManualContent {
    /// Reads the selection a command line already resolved.
    pub(crate) fn from_selection(selection: &ContentSelection) -> Self {
        match selection {
            ContentSelection::Streamed => Self::Base,
            ContentSelection::All => Self::All,
            ContentSelection::Sets(sets) => match sets.as_slice() {
                [] => Self::Base,
                sets => Self::Sets(sets.iter().copied().collect()),
            },
        }
    }

    /// The selection the probes receive.
    pub(crate) fn selection(&self) -> ContentSelection {
        match self {
            Self::Base => ContentSelection::Streamed,
            Self::All => ContentSelection::All,
            Self::Sets(sets) => match sets.iter().copied().collect::<Vec<_>>() {
                names if names.is_empty() => ContentSelection::Streamed,
                names => ContentSelection::Sets(names),
            },
        }
    }

    /// How the state reads back to the user.
    pub(crate) fn is_selected(&self, name: u32) -> bool {
        match self {
            Self::Base => false,
            Self::All => true,
            Self::Sets(sets) => sets.contains(&name),
        }
    }

    /// Adds or removes one set. A selection with no set left is the base
    /// preview again, and leaving the union is an explicit switch to named
    /// sets.
    pub(crate) fn toggle(&mut self, name: u32) {
        let mut sets = match self {
            Self::Sets(sets) => std::mem::take(sets),
            Self::Base | Self::All => BTreeSet::new(),
        };
        if !sets.remove(&name) {
            sets.insert(name);
        }
        *self = if sets.is_empty() {
            Self::Base
        } else {
            Self::Sets(sets)
        };
    }
}

/// Groups the decoded maps by the set they carry, in stored-hash order.
pub(crate) fn choices(maps: &[(u32, MapFact)]) -> Vec<SetChoice> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (_, map) in maps {
        *counts.entry(label(map, false)).or_default() += 1;
    }
    let mut grouped: BTreeMap<u32, Vec<&MapFact>> = BTreeMap::new();
    for (name, map) in maps {
        grouped.entry(*name).or_default().push(map);
    }
    grouped
        .into_iter()
        .map(|(name, members)| {
            let labels: Vec<String> = members
                .iter()
                .map(|map| {
                    let duplicated = counts
                        .get(&label(map, false))
                        .is_some_and(|count| *count > 1);
                    label(map, duplicated)
                })
                .collect();
            SetChoice {
                name,
                maps: labels.len(),
                entities: members.iter().map(|map| map.entities).sum(),
                hidden: labels.len().saturating_sub(SHOWN_MEMBERS),
                members: labels.into_iter().take(SHOWN_MEMBERS).collect(),
            }
        })
        .collect()
}

/// A map's label: its name, else its stored hash, else its entry name. A label
/// two maps of the area share gains the map's archive and row identity.
fn label(map: &MapFact, duplicated: bool) -> String {
    let base = map
        .name
        .clone()
        .or_else(|| map.name_hash32.map(|hash| format!("0x{hash:08x}")))
        .unwrap_or_else(|| map.entry_name.clone());
    if duplicated {
        format!("{base} ({})", map.identity)
    } else {
        base
    }
}

/// How many of the area's maps the selection includes.
pub(crate) fn included_maps(manual: &ManualContent, choices: &[SetChoice]) -> usize {
    choices
        .iter()
        .filter(|choice| manual.is_selected(choice.name))
        .map(|choice| choice.maps)
        .sum()
}

/// The selected sets the loaded area does not present. An area that has not
/// been loaded yet presents no set, so nothing is reported missing.
pub(crate) fn missing_sets(manual: &ManualContent, choices: &[SetChoice]) -> Vec<u32> {
    let ManualContent::Sets(sets) = manual else {
        return Vec::new();
    };
    if choices.is_empty() {
        return Vec::new();
    }
    let present: BTreeSet<u32> = choices.iter().map(|choice| choice.name).collect();
    sets.iter()
        .copied()
        .filter(|name| !present.contains(name))
        .collect()
}

/// One line describing what the selection will load.
pub(crate) fn summary(manual: &ManualContent, choices: &[SetChoice]) -> String {
    match manual {
        ManualContent::Base => match choices.is_empty() {
            true => "Base preview · no conditional maps in this area".to_string(),
            false => "Base preview · every conditional map excluded".to_string(),
        },
        ManualContent::All => "All content · every decoded map (diagnostic union)".to_string(),
        ManualContent::Sets(sets) => {
            if choices.is_empty() {
                return format!(
                    "{} {} selected · load an area to list its maps",
                    sets.len(),
                    if sets.len() == 1 { "set" } else { "sets" }
                );
            }
            let included = included_maps(manual, choices);
            let mut text = format!(
                "{} {} · {} of {} maps included",
                sets.len(),
                if sets.len() == 1 { "set" } else { "sets" },
                included,
                choices.iter().map(|choice| choice.maps).sum::<usize>()
            );
            let missing = missing_sets(manual, choices);
            if !missing.is_empty() {
                let _ = write!(
                    text,
                    " · not in this area: {}",
                    missing
                        .iter()
                        .map(|name| format!("0x{name:08x}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(name: Option<&str>, hash: Option<u32>, identity: &str) -> MapFact {
        MapFact {
            name: name.map(str::to_string),
            name_hash32: hash,
            entry_name: format!("entry/{identity}"),
            identity: identity.to_string(),
            tier: "HD",
            entities: 3,
        }
    }

    fn area() -> Vec<(u32, MapFact)> {
        vec![
            (0xA137_09B7, map(Some("sb_15_ayoka_damaged"), None, "row1")),
            (0x1F4A_8613, map(Some("sb_15_ayoka_clean"), None, "row2")),
            (
                0x1F4A_8613,
                map(Some("sb_15_ayoka_clean_lod"), None, "row3"),
            ),
            (0x24E6_7D39, map(None, Some(0x24E6_7D39), "row4")),
            (0x1111_1111, map(None, None, "row5")),
        ]
    }

    #[test]
    fn the_base_preview_requests_no_set() {
        let manual = ManualContent::from_selection(&ContentSelection::Streamed);
        assert_eq!(manual, ManualContent::Base);
        assert_eq!(manual.selection(), ContentSelection::Streamed);
        assert!(!manual.is_selected(0x1F4A_8613));
        assert!(missing_sets(&manual, &choices(&area())).is_empty());
    }

    #[test]
    fn a_selection_round_trips_through_the_probe_selection() {
        let manual =
            ManualContent::from_selection(&ContentSelection::Sets(vec![0xA137_09B7, 0x1F4A_8613]));
        assert_eq!(
            manual,
            ManualContent::Sets(BTreeSet::from([0x1F4A_8613, 0xA137_09B7]))
        );
        assert_eq!(
            manual.selection(),
            ContentSelection::Sets(vec![0x1F4A_8613, 0xA137_09B7])
        );
    }

    #[test]
    fn toggling_from_the_base_preview_adds_one_set() {
        let mut manual = ManualContent::Base;
        manual.toggle(0x1F4A_8613);
        assert_eq!(
            manual.selection(),
            ContentSelection::Sets(vec![0x1F4A_8613])
        );
        assert!(manual.is_selected(0x1F4A_8613));
    }

    #[test]
    fn clearing_the_last_set_returns_to_the_base_preview() {
        let mut manual = ManualContent::Sets(BTreeSet::from([0x1F4A_8613]));
        manual.toggle(0x1F4A_8613);
        assert_eq!(manual, ManualContent::Base);
        assert_eq!(manual.selection(), ContentSelection::Streamed);

        let mut manual = ManualContent::Sets(BTreeSet::from([0x1F4A_8613, 0xA137_09B7]));
        manual.toggle(0x1F4A_8613);
        assert_eq!(
            manual.selection(),
            ContentSelection::Sets(vec![0xA137_09B7])
        );
        manual = ManualContent::Base;
        assert_eq!(manual, ManualContent::Base);
    }

    #[test]
    fn sets_are_independent_and_not_exclusive() {
        let mut manual = ManualContent::Base;
        manual.toggle(0x1F4A_8613);
        manual.toggle(0xA137_09B7);
        assert_eq!(
            manual.selection(),
            ContentSelection::Sets(vec![0x1F4A_8613, 0xA137_09B7])
        );
        assert!(manual.is_selected(0x1F4A_8613) && manual.is_selected(0xA137_09B7));
    }

    #[test]
    fn leaving_the_union_is_an_explicit_switch_to_named_sets() {
        let mut manual = ManualContent::from_selection(&ContentSelection::All);
        assert!(manual.is_selected(0x1F4A_8613));
        manual.toggle(0x1F4A_8613);
        assert_eq!(
            manual.selection(),
            ContentSelection::Sets(vec![0x1F4A_8613])
        );
        manual = ManualContent::from_selection(&ContentSelection::All);
        assert_eq!(manual.selection(), ContentSelection::All);
    }

    #[test]
    fn choices_are_ordered_by_the_stored_set_hash() {
        let choices = choices(&area());
        let names: Vec<u32> = choices.iter().map(|choice| choice.name).collect();
        assert_eq!(
            names,
            vec![0x1111_1111, 0x1F4A_8613, 0x24E6_7D39, 0xA137_09B7]
        );
        let clean = &choices[1];
        assert_eq!(clean.maps, 2);
        assert_eq!(clean.entities, 6);
        assert_eq!(
            clean.members,
            vec!["sb_15_ayoka_clean", "sb_15_ayoka_clean_lod"]
        );
        assert_eq!(clean.hidden, 0);
    }

    #[test]
    fn an_unnamed_map_is_labelled_by_its_stored_hash() {
        let choices = choices(&area());
        let unnamed = choices
            .iter()
            .find(|choice| choice.name == 0x24E6_7D39)
            .unwrap();
        assert_eq!(unnamed.members, vec!["0x24e67d39"]);
    }

    #[test]
    fn a_map_without_a_name_or_hash_uses_its_entry_name() {
        let choices = choices(&area());
        let bare = choices
            .iter()
            .find(|choice| choice.name == 0x1111_1111)
            .unwrap();
        assert_eq!(bare.members, vec!["entry/row5"]);
    }

    #[test]
    fn two_maps_that_share_a_label_are_separated_by_their_identity() {
        let maps = vec![
            (0x1F4A_8613, map(None, Some(0x2222_2222), "row7")),
            (0xA137_09B7, map(None, Some(0x2222_2222), "row8")),
        ];
        let choices = choices(&maps);
        assert_eq!(choices[0].members, vec!["0x22222222 (row7)"]);
        assert_eq!(choices[1].members, vec!["0x22222222 (row8)"]);
    }

    #[test]
    fn a_set_names_the_first_members_and_counts_the_rest() {
        let maps: Vec<(u32, MapFact)> = (0..9)
            .map(|index| {
                (
                    0x1F4A_8613,
                    map(None, Some(0x1000 + index), &format!("row{index}")),
                )
            })
            .collect();
        let choices = choices(&maps);
        assert_eq!(choices[0].maps, 9);
        assert_eq!(choices[0].members.len(), SHOWN_MEMBERS);
        assert_eq!(choices[0].hidden, 3);
    }

    #[test]
    fn the_summary_states_the_included_maps_and_the_absent_sets() {
        let choices = choices(&area());
        assert_eq!(
            summary(&ManualContent::Base, &choices),
            "Base preview · every conditional map excluded"
        );
        assert_eq!(
            summary(&ManualContent::All, &choices),
            "All content · every decoded map (diagnostic union)"
        );
        let manual = ManualContent::Sets(BTreeSet::from([0x1F4A_8613, 0xDEAD_BEEF]));
        assert_eq!(included_maps(&manual, &choices), 2);
        assert_eq!(missing_sets(&manual, &choices), vec![0xDEAD_BEEF]);
        assert_eq!(
            summary(&manual, &choices),
            "2 sets · 2 of 5 maps included · not in this area: 0xdeadbeef"
        );
        assert_eq!(
            summary(&ManualContent::Base, &[]),
            "Base preview · no conditional maps in this area"
        );
        let pending = ManualContent::Sets(BTreeSet::from([0x1F4A_8613]));
        assert!(missing_sets(&pending, &[]).is_empty());
        assert_eq!(
            summary(&pending, &[]),
            "1 set selected · load an area to list its maps"
        );
    }
}
