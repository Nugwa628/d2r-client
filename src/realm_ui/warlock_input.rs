//! Name and profile compatibility only. This passive check cannot open or submit
//! a dialog. An identity here says nothing about installed tables or writer readiness.
use super::warlock_create::{Action, Context, Dialog, Identity, max_class_for_edition};
use crate::warlock_writer::{check_new_name, supports_profile};

/// Supply the entire edit before any filtering by the realm character-name widget.
/// Imported names and existing roster selection never go through this check.
pub(super) fn compatible_identity<'a>(
    dialog: &'a mut Dialog,
    ctx: &Context<'a>,
    original: &str,
) -> Option<Identity<'a>> {
    // Refresh first so a context change cannot resurrect a previously valid draft.
    let view = dialog.update(ctx, Action::Refresh)?;
    let id = view.identity?;
    let max_class = max_class_for_edition(id.profile, id.edition)?;
    if ctx.native != Some(id.profile)
        || !supports_profile(id.profile)
        || id.class > max_class
        || view.selected_class != Some(id.class)
        || view.edition != id.edition
        || view.name != original
        || id.name != original
    {
        return None;
    }
    let occupied: Vec<_> = ctx.rows.iter().map(|row| row.name.as_str()).collect();
    let checked = check_new_name(original.as_bytes(), &occupied).ok()?;
    (checked == original).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2r::{ALL_CAPABILITIES, CAP_WARLOCK, Profile, REQUIRED_CAPABILITIES};
    use d2r_ui::frontend::{
        CharacterRow, Charset, TextInput,
        character_create::validate_character_name,
        character_select::{CharacterSelect, RosterTab},
    };
    use std::collections::HashMap;

    const STARTER: Profile = Profile::new(93847, ALL_CAPABILITIES);

    #[derive(Default)]
    struct Fixture {
        select: CharacterSelect,
        strings: HashMap<String, String>,
    }

    impl Fixture {
        fn offline() -> Self {
            let mut f = Self::default();
            f.select.set_roster(RosterTab::Offline);
            f.select.tcpip = Some(Default::default());
            for key in [
                "strSelectHeroClass",
                "Warlock",
                "strWarlockDesc",
                "Classic",
                "Expansion",
                "RotWLong",
                "strCharacterName",
                "UICreate",
                "UIBack",
            ] {
                f.strings.insert(key.into(), format!("@{key}"));
            }
            f
        }

        fn context(&self) -> Context<'_> {
            Context {
                native: Some(STARTER),
                select: &self.select,
                busy: false,
                rows: &[],
                strings: &self.strings,
            }
        }
    }

    fn selected(ctx: &Context<'_>) -> Dialog {
        let mut d = Dialog::default();
        assert!(!d.update(ctx, Action::Open).unwrap().create_enabled);
        assert!(d.update(ctx, Action::Select(7)).unwrap().identity.is_none());
        d
    }

    #[test]
    fn writer_and_form_agree_on_new_names_without_narrowing_imports() {
        let f = Fixture::offline();
        let ctx = f.context();
        let mut d = selected(&ctx);
        for name in ["Ab", "A-b", "Ash_Veil", "A.b", "Abcdefghijklmno"] {
            assert!(validate_character_name(name).is_ok());
            let view = d.update(&ctx, Action::Edit(name)).unwrap();
            assert!(!view.create_enabled);
            let id = compatible_identity(&mut d, &ctx, name).unwrap();
            assert_eq!(
                id,
                Identity {
                    name,
                    class: 7,
                    edition: 3,
                    profile: STARTER
                }
            );
        }
        // These fit native logon, but are outside the writer's creation policy.
        for name in [
            "A",
            "H\u{e9}ro",
            "abcdefghijklm\u{e9}",
            "A1",
            "A B",
            ".Ab",
            "Ab-",
            "A..b",
            "A_b.c",
            "A/B",
        ] {
            let preview = d.update(&ctx, Action::Edit(name)).unwrap();
            assert_eq!(preview.identity.unwrap().name, name);
            assert!(validate_character_name(name).is_err());
            assert!(check_new_name(name.as_bytes(), &[]).is_err());
            assert!(compatible_identity(&mut d, &ctx, name).is_none());
        }
        for name in ["", "A\0B", "A\nB", "Abcdefghijklmnop", "abcdefghijklmn\u{e9}"] {
            assert!(d.update(&ctx, Action::Edit(name)).unwrap().identity.is_none());
            assert!(compatible_identity(&mut d, &ctx, name).is_none());
        }
    }

    #[test]
    fn filtered_or_truncated_widget_values_cannot_alias_the_original_edit() {
        let f = Fixture::offline();
        let ctx = f.context();
        let mut d = selected(&ctx);
        let mut field = TextInput::new(15, false).with_charset(Charset::CharacterName);
        for raw in ["A1b", "A\0b", "A\u{e9}b", "Abcdefghijklmnop"] {
            field.set_text(raw);
            let filtered = field.text();
            assert_ne!(filtered, raw);
            assert!(check_new_name(filtered.as_bytes(), &[]).is_ok());
            assert!(d.update(&ctx, Action::Edit(filtered)).unwrap().identity.is_some());
            assert!(compatible_identity(&mut d, &ctx, raw).is_none());
        }
        d.update(&ctx, Action::Edit("Ash")).unwrap();
        assert!(compatible_identity(&mut d, &ctx, "ASH").is_none());
    }

    #[test]
    fn native_preview_profiles_do_not_imply_starter_support() {
        let f = Fixture::offline();
        let mut ctx = f.context();
        for profile in [
            Profile::new(95032, REQUIRED_CAPABILITIES | CAP_WARLOCK),
            Profile::new(93847, REQUIRED_CAPABILITIES | CAP_WARLOCK),
        ] {
            ctx.native = Some(profile);
            let mut d = selected(&ctx);
            assert!(d.update(&ctx, Action::Edit("Ab")).unwrap().identity.is_some());
            assert!(compatible_identity(&mut d, &ctx, "Ab").is_none());
        }
        ctx.native = Some(STARTER);
        let mut d = selected(&ctx);
        d.update(&ctx, Action::Edit("Ab")).unwrap();
        ctx.native = None;
        assert!(compatible_identity(&mut d, &ctx, "Ab").is_none());
        ctx.native = Some(STARTER);
        assert!(compatible_identity(&mut d, &ctx, "Ab").is_none());
    }

    #[test]
    fn fresh_roster_selection_and_back_are_rechecked() {
        let f = Fixture::offline();
        // U+212A lowercases to ASCII k, matching R64's Unicode roster lookup.
        let rows = [CharacterRow {
            name: "\u{212a}EL".into(),
            class: 1,
            ..Default::default()
        }];
        let mut ctx = f.context();
        let mut d = Dialog::default();
        assert!(compatible_identity(&mut d, &ctx, "Kel").is_none());
        d.update(&ctx, Action::Open).unwrap();
        d.update(&ctx, Action::Edit("Kel")).unwrap();
        assert!(compatible_identity(&mut d, &ctx, "Kel").is_none());
        d.update(&ctx, Action::Select(7)).unwrap();
        assert!(compatible_identity(&mut d, &ctx, "Kel").is_some());
        ctx.rows = &rows;
        assert!(check_new_name(b"Kel", &[rows[0].name.as_str()]).is_err());
        assert!(compatible_identity(&mut d, &ctx, "Kel").is_none());
        ctx.rows = &[];
        assert!(compatible_identity(&mut d, &ctx, "Kel").is_some());
        d.update(&ctx, Action::Select(8)).unwrap();
        assert!(compatible_identity(&mut d, &ctx, "Kel").is_none());
        d.update(&ctx, Action::Select(7)).unwrap();
        assert!(d.update(&ctx, Action::Back).is_none());
        assert!(compatible_identity(&mut d, &ctx, "Kel").is_none());
    }
}
