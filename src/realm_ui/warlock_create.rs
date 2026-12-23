//! Disconnected preview of a local native identity. No submit action or save destination.
use std::collections::HashMap;

use d2_gs::d2r::{CAP_WARLOCK, Profile};
use d2_save::d2r::game_version;
use d2r_ui::frontend::{
    CLASS_DESCRIPTIONS, CLASS_KEYS, CharacterRow,
    character_select::{CharacterSelect, RosterTab},
};

const WARLOCK: u8 = 7;

/// Maximum selectable class ID for a native v105 edition:
/// Classic (1): 0..=4, Expansion (2): 0..=6, Reign of the Warlock (3): 0..=7.
/// None for an edition `profile` cannot create now.
pub(super) fn max_class_for_edition(profile: Profile, edition: u8) -> Option<u8> {
    if !crate::ruleset::edition_creatable(profile, edition) {
        return None;
    }
    match edition {
        game_version::CLASSIC => Some(4),
        game_version::EXPANSION => Some(6),
        game_version::WARLOCK => Some(WARLOCK),
        _ => None,
    }
}

/// A new draft starts in the newest available edition.
pub(super) fn default_edition() -> u8 {
    if crate::ruleset::rotw_available() {
        game_version::WARLOCK
    } else {
        game_version::EXPANSION
    }
}

pub(super) struct Context<'a> {
    /// Some only after explicit native startup and successful installed profile binding.
    pub native: Option<Profile>,
    pub select: &'a CharacterSelect,
    pub busy: bool,
    pub rows: &'a [CharacterRow],
    /// The active UI Assets::strings. Never present an untranslated fallback key.
    pub strings: &'a HashMap<String, String>,
}

pub(super) enum Action<'a> {
    Open,
    Select(u8),
    Edition(u8),
    /// Whole field, so a failed edit can never silently confirm a shortened name.
    Edit(&'a str),
    Refresh,
    /// Both the panel's Back button and Escape discard the draft.
    Back,
}

#[derive(Default)]
pub(super) struct Dialog {
    draft: Option<Draft>,
}

struct Draft {
    profile: Profile,
    selected: Option<u8>,
    edition: u8,
    name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Identity<'a> {
    pub profile: Profile,
    pub name: &'a str,
    pub class: u8,
    pub edition: u8,
}

pub(super) struct Labels<'a> {
    pub title: &'a str,
    pub class_label: &'a str,
    pub description: &'a str,
    #[allow(dead_code)]
    pub edition_label: &'a str,
    pub edition_labels: [&'a str; 3],
    pub name_label: &'a str,
    pub create_label: &'a str,
    pub back_label: &'a str,
}

impl<'a> Context<'a> {
    fn panel(&self, selected: Option<u8>, edition: u8) -> Option<(Profile, Labels<'a>)> {
        let profile = self.native?;
        if self.busy
            || self.select.tcpip.is_none()
            || self.select.roster() != RosterTab::Offline
            || self.select.modal_open()
            || profile.validate().is_err()
            || !profile.supports(CAP_WARLOCK)
        {
            return None;
        }
        // Installed charactercreatepanelhd keys for all three v105 editions.
        let strings = self.strings;
        let text = |key: &str| strings.get(key).map(String::as_str).filter(|s| !s.trim().is_empty());
        let edition_labels = [text("Classic")?, text("Expansion")?, text("RotWLong")?];
        let edition_idx = usize::from(edition.saturating_sub(1)).min(2);
        let index = usize::from(selected.filter(|&c| c <= WARLOCK).unwrap_or(WARLOCK));
        let labels = Labels {
            title: text("strSelectHeroClass")?,
            class_label: text(CLASS_KEYS[index])?,
            description: text(CLASS_DESCRIPTIONS[index])?,
            edition_label: edition_labels[edition_idx],
            edition_labels,
            name_label: text("strCharacterName")?,
            create_label: text("UICreate")?,
            back_label: text("UIBack")?,
        };
        Some((profile, labels))
    }
}

pub(super) struct View<'a> {
    pub labels: Labels<'a>,
    pub profile: Profile,
    /// Show the class description and selected pose only after explicit selection.
    pub selected_class: Option<u8>,
    pub edition: u8,
    pub name: &'a str,
    /// A preview only. Listed rows cannot prove that a new file can be created safely.
    pub identity: Option<Identity<'a>>,
    pub create_enabled: bool,
}

impl Draft {
    fn identity(&self, rows: &[CharacterRow]) -> Option<Identity<'_>> {
        // Match native logon byte limits and the offline roster's lowercase lookup.
        // Keep the original UTF-8 bytes for the identity. Never interpret them as a path.
        let max_class = max_class_for_edition(self.profile, self.edition)?;
        let class = self.selected.filter(|&c| c <= max_class)?;
        if !(1..=15).contains(&self.name.len())
            || crate::warlock_writer::reserved_device_stem(&self.name)
        {
            return None;
        }
        let key = self.name.to_lowercase();
        if rows.iter().any(|row| row.name.to_lowercase() == key) {
            return None;
        }
        Some(Identity {
            profile: self.profile,
            name: &self.name,
            class,
            edition: self.edition,
        })
    }
}

impl Dialog {
    /// Recheck the roster and bound profile on each event, including a passive refresh.
    /// A closed dialog only accepts an explicit Open. Losing the context discards any draft.
    pub(super) fn update<'a>(&'a mut self, ctx: &Context<'a>, action: Action<'_>) -> Option<View<'a>> {
        let Some(native) = ctx.native else {
            self.draft = None;
            return None;
        };
        // An edition that became unavailable while the draft was open falls back
        // to the default and drops a class that the fallback does not offer.
        if let Some(draft) = self.draft.as_mut()
            && max_class_for_edition(native, draft.edition).is_none()
        {
            draft.edition = default_edition();
            let max = max_class_for_edition(native, draft.edition);
            draft.selected = draft.selected.filter(|&c| max.is_some_and(|max| c <= max));
        }
        let preview_edition = match action {
            Action::Edition(ed) if max_class_for_edition(native, ed).is_some() => ed,
            _ => self.draft.as_ref().map_or_else(default_edition, |d| d.edition),
        };
        let preview_class = match action {
            Action::Select(class) => max_class_for_edition(native, preview_edition)
                .filter(|&max| class <= max)
                .map(|_| class),
            Action::Edition(_) => self
                .draft
                .as_ref()
                .and_then(|d| d.selected)
                .filter(|&c| max_class_for_edition(native, preview_edition).is_some_and(|max| c <= max)),
            _ => self.draft.as_ref().and_then(|d| d.selected),
        };
        let Some((profile, labels)) = ctx.panel(preview_class, preview_edition) else {
            self.draft = None;
            return None;
        };
        if self.draft.as_ref().is_some_and(|d| d.profile != profile) {
            self.draft = None;
        }
        match action {
            Action::Back => {
                self.draft = None;
                return None;
            }
            Action::Open => {
                self.draft.get_or_insert_with(|| Draft {
                    profile,
                    selected: None,
                    edition: default_edition(),
                    name: String::new(),
                });
            }
            Action::Edition(ed) => {
                if let Some(max) = max_class_for_edition(native, ed) {
                    let draft = self.draft.as_mut()?;
                    draft.edition = ed;
                    if draft.selected.is_some_and(|c| c > max) {
                        draft.selected = None;
                    }
                }
            }
            Action::Select(class) => {
                let draft = self.draft.as_mut()?;
                draft.selected = max_class_for_edition(native, draft.edition)
                    .filter(|&max| class <= max)
                    .map(|_| class);
            }
            Action::Edit(name) => {
                // The installed field holds at most 15 characters. Keep multibyte
                // edits visible for correction even when they exceed 15 bytes.
                let field = &mut self.draft.as_mut()?.name;
                field.clear();
                if name.chars().nth(15).is_none() && !name.chars().any(char::is_control) {
                    field.push_str(name);
                }
            }
            Action::Refresh => {}
        }
        let draft = self.draft.as_ref()?;
        Some(View {
            labels,
            profile: draft.profile,
            selected_class: draft.selected,
            edition: draft.edition,
            name: &draft.name,
            identity: draft.identity(ctx.rows),
            create_enabled: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2r::ALL_CAPABILITIES;

    const PROFILE: Profile = Profile::new(93847, ALL_CAPABILITIES);
    const KEYS: [&str; 9] = [
        "strSelectHeroClass",
        "Warlock",
        "strWarlockDesc",
        "Classic",
        "Expansion",
        "RotWLong",
        "strCharacterName",
        "UICreate",
        "UIBack",
    ];

    fn offline() -> CharacterSelect {
        let mut select = CharacterSelect::default();
        select.set_roster(RosterTab::Offline);
        select.tcpip = Some(Default::default());
        select
    }

    fn strings() -> HashMap<String, String> {
        // Distinct lookup sentinels made from the installed keys, no bundled translations.
        KEYS.map(|k| (k.to_owned(), format!("@{k}"))).into()
    }

    fn context<'a>(select: &'a CharacterSelect, strings: &'a HashMap<String, String>) -> Context<'a> {
        Context {
            native: Some(PROFILE),
            select,
            busy: false,
            rows: &[],
            strings,
        }
    }

    #[test]
    fn only_idle_native_offline_can_preview() {
        let strings = strings();
        let mut select = CharacterSelect::default();
        let mut dialog = Dialog::default();
        assert!(dialog.update(&context(&select, &strings), Action::Open).is_none());
        select.set_roster(RosterTab::Offline);
        assert!(dialog.update(&context(&select, &strings), Action::Open).is_none());
        select.tcpip = Some(Default::default());
        select.set_roster(RosterTab::Online);
        assert!(dialog.update(&context(&select, &strings), Action::Open).is_none());
        select.set_roster(RosterTab::Offline);
        let mut ctx = context(&select, &strings);
        for native in [
            None,
            Some(Profile::new(0, ALL_CAPABILITIES)),
            Some(Profile {
                save_version: 104,
                ..PROFILE
            }),
            Some(Profile::new(93847, ALL_CAPABILITIES & !CAP_WARLOCK)),
        ] {
            ctx.native = native;
            assert!(dialog.update(&ctx, Action::Open).is_none());
        }
        ctx.native = Some(PROFILE);
        ctx.busy = true;
        assert!(dialog.update(&ctx, Action::Open).is_none());
        ctx.busy = false;
        assert!(dialog.update(&ctx, Action::Open).is_some());
        ctx.native = Some(Profile::new(95032, ALL_CAPABILITIES));
        assert!(dialog.update(&ctx, Action::Refresh).is_none());
        assert!(dialog.update(&ctx, Action::Open).is_some());
        select.show_message(strings["UIBack"].clone());
        let mut blocked = context(&select, &strings);
        blocked.native = Some(Profile::new(95032, ALL_CAPABILITIES));
        assert!(dialog.update(&blocked, Action::Refresh).is_none());
    }

    #[test]
    fn selection_is_warlock_only_and_back_discards_the_draft() {
        let (select, strings) = (offline(), strings());
        let ctx = context(&select, &strings);
        let mut dialog = Dialog::default();
        assert!(dialog.update(&ctx, Action::Select(7)).is_none());
        let initial = dialog.update(&ctx, Action::Open).unwrap();
        assert_eq!((initial.name, initial.selected_class), ("", None));
        assert_eq!(
            (
                initial.labels.title,
                initial.labels.class_label,
                initial.labels.edition_label
            ),
            ("@strSelectHeroClass", "@Warlock", "@RotWLong")
        );
        assert_eq!(
            (
                initial.labels.name_label,
                initial.labels.create_label,
                initial.labels.back_label
            ),
            ("@strCharacterName", "@UICreate", "@UIBack")
        );
        assert!(!initial.create_enabled);
        assert!(
            dialog
                .update(&ctx, Action::Edit("Ash-Veil"))
                .unwrap()
                .identity
                .is_none()
        );
        let selected = dialog.update(&ctx, Action::Select(7)).unwrap();
        assert_eq!(
            (selected.selected_class, selected.labels.description),
            (Some(7), "@strWarlockDesc")
        );
        assert_eq!(
            selected.identity,
            Some(Identity {
                profile: PROFILE,
                name: "Ash-Veil",
                class: 7,
                edition: 3
            })
        );
        assert!(!selected.create_enabled);
        for other in [8, u8::MAX] {
            let view = dialog.update(&ctx, Action::Select(other)).unwrap();
            assert!(view.identity.is_none() && view.selected_class.is_none());
        }
        assert!(dialog.update(&ctx, Action::Select(7)).unwrap().identity.is_some());
        assert!(dialog.update(&ctx, Action::Back).is_none());
        assert!(dialog.update(&ctx, Action::Refresh).is_none());
        let reopened = dialog.update(&ctx, Action::Open).unwrap();
        assert_eq!((reopened.name, reopened.selected_class, reopened.edition), ("", None, 3));
    }

    #[test]
    fn edition_switching_gates_classes_and_clears_incompatible_selection() {
        let (select, mut strings) = (offline(), strings());
        for (&key, &desc) in CLASS_KEYS.iter().zip(CLASS_DESCRIPTIONS.iter()) {
            strings.insert(key.into(), format!("@{key}"));
            strings.insert(desc.into(), format!("@{desc}"));
        }
        let ctx = context(&select, &strings);
        let mut dialog = Dialog::default();
        dialog.update(&ctx, Action::Open).unwrap();
        dialog.update(&ctx, Action::Edit("Hero")).unwrap();
        let v = dialog.update(&ctx, Action::Select(7)).unwrap();
        assert_eq!(v.identity.unwrap().edition, 3);
        // Switching to Edition 2 (Expansion) clears Warlock (7) and accepts Assassin (6).
        let v = dialog.update(&ctx, Action::Edition(2)).unwrap();
        assert_eq!((v.edition, v.selected_class, v.labels.edition_label), (2, None, "@Expansion"));
        assert!(dialog.update(&ctx, Action::Select(7)).unwrap().selected_class.is_none());
        let v = dialog.update(&ctx, Action::Select(6)).unwrap();
        assert_eq!(v.identity.unwrap(), Identity { profile: PROFILE, name: "Hero", class: 6, edition: 2 });
        // Switching to Edition 1 (Classic) clears Assassin (6) and accepts Barbarian (4).
        let v = dialog.update(&ctx, Action::Edition(1)).unwrap();
        assert_eq!((v.edition, v.selected_class, v.labels.edition_label), (1, None, "@Classic"));
        assert!(dialog.update(&ctx, Action::Select(5)).unwrap().selected_class.is_none());
        let v = dialog.update(&ctx, Action::Select(4)).unwrap();
        assert_eq!(v.identity.unwrap(), Identity { profile: PROFILE, name: "Hero", class: 4, edition: 1 });
    }

    #[test]
    fn without_rotw_the_creator_offers_only_classic_and_expansion() {
        let (select, mut strings) = (offline(), strings());
        for (&key, &desc) in CLASS_KEYS.iter().zip(CLASS_DESCRIPTIONS.iter()) {
            strings.insert(key.into(), format!("@{key}"));
            strings.insert(desc.into(), format!("@{desc}"));
        }
        let ctx = context(&select, &strings);
        let mut dialog = Dialog::default();
        dialog.update(&ctx, Action::Open).unwrap();
        dialog.update(&ctx, Action::Edit("Hero")).unwrap();
        assert_eq!(dialog.update(&ctx, Action::Select(7)).unwrap().identity.unwrap().edition, 3);

        crate::ruleset::override_rotw_for_thread(Some(false));
        assert_eq!(max_class_for_edition(PROFILE, game_version::WARLOCK), None);
        assert_eq!(default_edition(), game_version::EXPANSION);
        // The open RotW draft falls back to Expansion and drops the Warlock.
        let v = dialog.update(&ctx, Action::Refresh).unwrap();
        assert_eq!((v.edition, v.selected_class, v.identity), (2, None, None));
        // Neither the RotW edition nor the Warlock class can be chosen again.
        let v = dialog.update(&ctx, Action::Edition(3)).unwrap();
        assert_eq!(v.edition, 2);
        assert!(dialog.update(&ctx, Action::Select(7)).unwrap().selected_class.is_none());
        let v = dialog.update(&ctx, Action::Select(6)).unwrap();
        assert_eq!(v.identity.unwrap(), Identity { profile: PROFILE, name: "Hero", class: 6, edition: 2 });
        // A new draft starts in Expansion.
        dialog.update(&ctx, Action::Back);
        let v = dialog.update(&ctx, Action::Open).unwrap();
        assert_eq!((v.edition, v.labels.edition_label), (2, "@Expansion"));
        crate::ruleset::override_rotw_for_thread(None);
    }

    #[test]
    fn reserved_stems_stay_visible_for_correction_without_an_identity() {
        let (select, strings) = (offline(), strings());
        let ctx = context(&select, &strings);
        let mut dialog = Dialog::default();
        dialog.update(&ctx, Action::Open).unwrap();
        dialog.update(&ctx, Action::Select(7)).unwrap();
        for name in [
            "CON",
            "aUx.Hero",
            "Nul.A",
            "PrN",
            "lPt\u{b2}.A",
            "COM3",
            "ConOut$",
            "CoN .\u{e9}",
        ] {
            let view = dialog.update(&ctx, Action::Edit(name)).unwrap();
            assert_eq!(view.name, name);
            assert!(view.identity.is_none());
            assert!(dialog.update(&ctx, Action::Refresh).unwrap().identity.is_none());
        }
        for name in [
            "CoN-A",
            "Aux_Child",
            "Hero.Nul",
            "C\u{f3}N",
            "A\u{e9}.CON",
            "1234567890123\u{e9}",
        ] {
            let view = dialog.update(&ctx, Action::Edit(name)).unwrap();
            assert_eq!(view.identity.unwrap().name.as_bytes(), name.as_bytes());
        }
    }

    #[test]
    fn exact_utf8_identity_rechecks_current_roster() {
        let (select, strings) = (offline(), strings());
        let mut ctx = context(&select, &strings);
        let mut dialog = Dialog::default();
        dialog.update(&ctx, Action::Open).unwrap();
        dialog.update(&ctx, Action::Select(7)).unwrap();
        let full = "1234567890123\u{e9}";
        for valid in ["A", full] {
            assert_eq!(
                dialog.update(&ctx, Action::Edit(valid)).unwrap().identity.unwrap().name,
                valid
            );
        }
        for invalid in ["", "A\0B", "A\n", "A\u{85}", "1234567890123456"] {
            let view = dialog.update(&ctx, Action::Edit(invalid)).unwrap();
            assert_eq!(view.name, "");
            assert!(view.identity.is_none() && !view.create_enabled);
        }
        let oversized = "12345678901234\u{e9}";
        let view = dialog.update(&ctx, Action::Edit(oversized)).unwrap();
        assert_eq!(view.name, oversized);
        assert!(view.identity.is_none());
        let rows = [CharacterRow {
            name: full.to_uppercase(),
            class: 1,
            ..Default::default()
        }];
        assert!(dialog.update(&ctx, Action::Edit(full)).unwrap().identity.is_some());
        ctx.rows = &rows;
        assert!(dialog.update(&ctx, Action::Refresh).unwrap().identity.is_none());
        ctx.rows = &[];
        assert_eq!(
            dialog.update(&ctx, Action::Refresh).unwrap().identity.unwrap().name,
            full
        );
    }

    #[test]
    fn missing_or_blank_translation_hides_the_view() {
        let select = offline();
        for key in KEYS {
            let mut labels = strings();
            labels.remove(key);
            let mut dialog = Dialog::default();
            assert!(dialog.update(&context(&select, &labels), Action::Open).is_none());
            labels.insert(key.into(), format!("@{key}"));
            assert!(dialog.update(&context(&select, &labels), Action::Refresh).is_none());
            assert!(dialog.update(&context(&select, &labels), Action::Open).is_some());
            labels.insert(key.into(), " ".into());
            assert!(dialog.update(&context(&select, &labels), Action::Refresh).is_none());
        }
    }
}
