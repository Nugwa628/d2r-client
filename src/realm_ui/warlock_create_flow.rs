//! Native offline Warlock form. The host supplies a local queue, never a realm command.
//! No creator is installed by default. A queued identity is not a successful save.

#[cfg(all(test, windows, feature = "world"))]
#[path = "../open_game/created_hero_tests.rs"]
mod created_hero_tests;

use super::warlock_create::{Action, Context, Dialog, Identity, View, max_class_for_edition};
use super::warlock_input::compatible_identity;
use crate::warlock_writer::supports_profile;
use d2_gs::d2r::Profile;
use d2_save::d2r::game_version;
use d2r_ui::{
    frontend::{CLASS_KEYS, Layouts, TextInput, TextKey, dropdown_list, input_style, tree, walk, wrapped_label},
    ui::{Ui, id},
};

const CLASS: u8 = 7;
const LIMIT: usize = 15;
const SCOPE: &str = "native/warlock/create";

fn version_dropdown_id() -> d2r_ui::ui::Id {
    id(&[SCOPE, "GameVersionDropdown"])
}

fn clear_version_dropdown(ui: &mut Ui<'_>) {
    if ui.st.open_dropdown == Some(version_dropdown_id()) {
        ui.st.open_dropdown = None;
    }
}

/// Implement only for a connected local writer and a create-new-only save service.
/// Readiness queries must use cached state. On the worker, recheck the profile and
/// roster, reserve the folded name, generate and verify the image, then publish to
/// an independent fresh path without replacement. Any failure must preserve existing saves.
pub(super) trait CreateNew {
    fn verified_writer_profile(&self) -> Option<Profile>;
    fn supports_no_replace(&self) -> bool;
    /// Copy the exact identity into a single local request. False means nothing was queued.
    fn try_enqueue_new(&mut self, identity: Identity<'_>) -> bool;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Step {
    Editing(Option<u8>),
    Back,
    Queued,
    Refused,
}

#[derive(Clone, Copy, Default)]
enum Click {
    #[default]
    None,
    Select(u8),
    Edition(u8),
    Back,
    Create,
}

pub(super) struct Flow {
    dialog: Dialog,
    name: TextInput,
    rejected: bool,
}

impl Default for Flow {
    fn default() -> Self {
        Self {
            dialog: Dialog::default(),
            // Do not filter the original edit through the realm CharacterName charset.
            name: TextInput::new(LIMIT, false),
            rejected: false,
        }
    }
}

fn ready(ctx: &Context<'_>, creator: &dyn CreateNew) -> bool {
    ctx.native.is_some_and(supports_profile)
        && creator.verified_writer_profile() == ctx.native
        && creator.supports_no_replace()
}

fn has_form(layouts: &Layouts) -> bool {
    let get = |name| layouts.create.get(name);
    let key = CLASS_KEYS[usize::from(CLASS)];
    get(key).is_some_and(|n| n.kind == "HDCharacterSelectorWidget" && n.str("player/playerClass") == Some(key))
        && get("InputText").and_then(|n| n.num("maxStringLength")) == Some(LIMIT as f32)
        && get("ToGame").and_then(|n| n.str("textString")) == Some("@UICreate")
        && get("ToMainMenu").and_then(|n| n.str("textString")) == Some("@UIBack")
        && get("CharacterCreatePanel")
            .and_then(|n| n.fields.get("gameVersionNames"))
            .and_then(|names| names.get(usize::from(game_version::WARLOCK) - 1))
            .and_then(|name| name.as_str())
            == Some("@RotWLong")
        && [
            "Title",
            "ClassTitle",
            "ClassDescription",
            "GameVersionDropdown",
            "NameLabel",
        ]
        .iter()
        .all(|name| get(name).is_some())
}

impl Flow {
    /// Called after an idle offline select draw that emitted no other event.
    /// The stock offline Create button is disabled. Only repaint its installed
    /// hit area when the complete local route is available.
    pub(super) fn draw_entry(
        &mut self,
        ui: &mut Ui<'_>,
        layouts: &Layouts,
        ctx: &Context<'_>,
        creator: Option<&dyn CreateNew>,
    ) -> bool {
        let Some(creator) = creator else { return false };
        if !ready(ctx, creator)
            || !has_form(layouts)
            || ui.pointer_blocked()
            || Dialog::default().update(ctx, Action::Open).is_none()
        {
            return false;
        }
        let Some(button) = layouts.select.get("CreateCharacter") else {
            return false;
        };
        tree::button(ui, SCOPE, button, [0.; 2], true) && self.open(ctx, Some(creator))
    }

    fn open(&mut self, ctx: &Context<'_>, creator: Option<&dyn CreateNew>) -> bool {
        *self = Self::default();
        creator.is_some_and(|c| ready(ctx, c)) && self.dialog.update(ctx, Action::Open).is_some()
    }

    fn close(&mut self, ctx: &Context<'_>, step: Step) -> Step {
        let _ = self.dialog.update(ctx, Action::Back);
        self.name.clear();
        self.rejected = false;
        step
    }

    pub(super) fn draw_form(
        &mut self,
        ui: &mut Ui<'_>,
        layouts: &Layouts,
        ctx: &Context<'_>,
        creator: Option<&mut dyn CreateNew>,
        keys: &[TextKey],
    ) -> Step {
        if ui.pointer_blocked() || !has_form(layouts) {
            clear_version_dropdown(ui);
            return self.close(ctx, Step::Back);
        }
        let step = self.frame(ctx, creator, keys, |view, name, enabled| {
            draw_widgets(ui, layouts, view, name, enabled)
        });
        if !matches!(step, Step::Editing(_)) {
            clear_version_dropdown(ui);
        }
        step
    }

    fn edit(&mut self, keys: &[TextKey]) {
        for &key in keys {
            match key {
                TextKey::Char(c) => {
                    // A control, nonrepresentable character or overflow cannot alias
                    // the visible prefix. Require a deliberate correction before submit.
                    if !self.rejected && !self.name.insert(c) {
                        self.rejected = true;
                    }
                }
                TextKey::Backspace | TextKey::Delete => {
                    let before = self.name.len();
                    let _ = self.name.apply(key, &[]);
                    if self.name.is_empty() || self.name.len() < before {
                        self.rejected = false;
                    }
                }
                _ => {
                    let _ = self.name.apply(key, &[]);
                }
            }
        }
    }

    fn frame(
        &mut self,
        ctx: &Context<'_>,
        creator: Option<&mut dyn CreateNew>,
        keys: &[TextKey],
        paint: impl FnOnce(&View<'_>, &mut TextInput, bool) -> Click,
    ) -> Step {
        let Some(creator) = creator else {
            return self.close(ctx, Step::Back);
        };
        if keys.contains(&TextKey::Escape) || !ready(ctx, creator) {
            return self.close(ctx, Step::Back);
        }
        self.edit(keys);
        if self.dialog.update(ctx, Action::Edit(self.name.text())).is_none() {
            return self.close(ctx, Step::Back);
        }
        // The preview alone never grants submission. Recheck the complete edit
        // and current rows against the writer even when there were no keys.
        let enabled = !self.rejected && compatible_identity(&mut self.dialog, ctx, self.name.text()).is_some();
        let Some(view) = self.dialog.update(ctx, Action::Refresh) else {
            return self.close(ctx, Step::Back);
        };
        let selection = view.selected_class;
        match paint(&view, &mut self.name, enabled) {
            Click::Back => return self.close(ctx, Step::Back),
            Click::Select(class) => {
                return match self.dialog.update(ctx, Action::Select(class)) {
                    Some(v) => Step::Editing(v.selected_class),
                    None => self.close(ctx, Step::Back),
                };
            }
            Click::Edition(edition) => {
                return match self.dialog.update(ctx, Action::Edition(edition)) {
                    Some(v) => Step::Editing(v.selected_class),
                    None => self.close(ctx, Step::Back),
                };
            }
            Click::None if keys.last() != Some(&TextKey::Enter) => return Step::Editing(selection),
            Click::None | Click::Create => {}
        }
        if !enabled {
            return Step::Editing(selection);
        }
        let Some(identity) = compatible_identity(&mut self.dialog, ctx, self.name.text()) else {
            return self.close(ctx, Step::Refused);
        };
        let valid_class = max_class_for_edition(identity.profile, identity.edition).is_some_and(|max| identity.class <= max);
        let queued = ready(ctx, creator)
            && valid_class
            && creator.try_enqueue_new(identity);
        // Consume even a rejected request. Held Enter or a late release cannot replay it.
        self.close(ctx, if queued { Step::Queued } else { Step::Refused })
    }
}

/// The editions `profile` can create now, in list order.
fn offered_editions(profile: Profile) -> Vec<u8> {
    (game_version::CLASSIC..=game_version::WARLOCK)
        .filter(|&edition| max_class_for_edition(profile, edition).is_some())
        .collect()
}

fn draw_widgets(ui: &mut Ui<'_>, layouts: &Layouts, view: &View<'_>, name: &mut TextInput, enabled: bool) -> Click {
    let hidden = [
        "Camera",
        "LoadingScreen",
        "UpsellDescription",
        "UpsellButton",
        "ToggleLegacy",
        "GameVersionInfoButton",
        "HardcoreCheckbox",
        "LadderToggle",
    ];
    let at = [0.; 2];
    let mut click = Click::None;
    let labels = &view.labels;
    let max_class = max_class_for_edition(view.profile, view.edition).unwrap_or(CLASS);
    let editions = offered_editions(view.profile);
    let dropdown_enabled = editions.len() > 1;
    if !dropdown_enabled {
        clear_version_dropdown(ui);
    }
    let version_dropdown_open =
        !ui.pointer_blocked() && dropdown_enabled && ui.st.open_dropdown == Some(version_dropdown_id());
    let over_version = dropdown_enabled && layouts.create.get("GameVersionDropdown").is_some_and(|node| {
        let field = tree::rect(ui, node, at);
        let up = node.fields.get("expandUpwards").and_then(|v| v.as_bool()) == Some(true);
        field.contains(ui.input.cursor)
            || (ui.st.open_dropdown == Some(id(&[SCOPE, &node.name]))
                && dropdown_list::list_rect(field, editions.len(), up).contains(ui.input.cursor))
    });
    let mut widget = |ui: &mut Ui<'_>, node: &tree::Node| {
        if node.kind == "HDCharacterSelectorWidget" {
            if let Some(class) = CLASS_KEYS.iter().position(|&key| key == node.name) {
                let area = tree::rect(ui, node, at);
                let selectable = (class as u8) <= max_class && !over_version;
                if ui.interact(id(&[SCOPE, &node.name]), area, selectable).clicked {
                    click = Click::Select(class as u8);
                    if view.selected_class != Some(class as u8) {
                        if let Some(prev) = view.selected_class {
                            ui.sounds.push(format!(
                                "cursor_{}_deselect_hd",
                                CLASS_KEYS[usize::from(prev)].to_ascii_lowercase()
                            ));
                        }
                        ui.sounds.push(format!(
                            "cursor_{}_select_hd",
                            CLASS_KEYS[class].to_ascii_lowercase()
                        ));
                    }
                }
            }
            return true;
        }
        match node.name.as_str() {
            "Title" => tree::label(ui, node, at, labels.title),
            "NameLabel" => tree::label(ui, node, at, labels.name_label),
            "ClassTitle" => {
                if view.selected_class.is_some() {
                    tree::label(ui, node, at, labels.class_label);
                }
            }
            "ClassDescription" => {
                if view.selected_class.is_some() {
                    wrapped_label(ui, node, at, labels.description);
                }
            }
            "InputText" => {
                let area = tree::rect(ui, node, at);
                let style = input_style(node);
                name.draw(ui, area, &style, true, style.color, &[]);
            }
            "GameVersionDropdown" => {
                let items: Vec<String> =
                    editions.iter().map(|&edition| labels.edition_labels[usize::from(edition - 1)].to_owned()).collect();
                let mut index = editions.iter().position(|&edition| edition == view.edition).unwrap_or(0);
                if tree::dropdown(ui, SCOPE, node, at, &mut index, &items, dropdown_enabled)
                    && let Some(&next) = editions.get(index)
                    && next != view.edition
                {
                    click = Click::Edition(next);
                }
            }
            "ToMainMenu" => {
                if tree::button(ui, SCOPE, node, at, true) {
                    click = Click::Back;
                }
            }
            "ToGame" => {
                if tree::button(ui, SCOPE, node, at, enabled) {
                    click = Click::Create;
                }
            }
            _ => return false,
        }
        true
    };
    walk(ui, &layouts.create, at, &hidden, |ui, _, node| {
        // the open list is drawn over widgets walked before it; the dropdown itself must not be wrapped
        if version_dropdown_open && node.name != "GameVersionDropdown" {
            ui.with_pointer_blocked(true, |ui| widget(ui, node))
        } else {
            widget(ui, node)
        }
    });
    click
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2r::{ALL_CAPABILITIES, CAP_WARLOCK, REQUIRED_CAPABILITIES};
    use d2r_ui::frontend::{
        CharacterRow,
        character_select::{CharacterSelect, RosterTab},
    };
    use std::collections::HashMap;

    const PROFILE: Profile = Profile::new(93847, ALL_CAPABILITIES);

    struct Local {
        writer: Option<Profile>,
        exclusive: bool,
        accepts: bool,
        attempts: Vec<(Profile, String, u8, u8)>,
    }

    impl Local {
        fn connected() -> Self {
            Self {
                writer: Some(PROFILE),
                exclusive: true,
                accepts: true,
                attempts: Vec::new(),
            }
        }
    }

    impl CreateNew for Local {
        fn verified_writer_profile(&self) -> Option<Profile> {
            self.writer
        }
        fn supports_no_replace(&self) -> bool {
            self.exclusive
        }
        fn try_enqueue_new(&mut self, id: Identity<'_>) -> bool {
            self.attempts.push((id.profile, id.name.into(), id.class, id.edition));
            self.accepts
        }
    }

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
                native: Some(PROFILE),
                select: &self.select,
                busy: false,
                rows: &[],
                strings: &self.strings,
            }
        }
    }

    fn keys(text: &str) -> Vec<TextKey> {
        text.chars().map(TextKey::Char).collect()
    }

    fn frame(flow: &mut Flow, ctx: &Context<'_>, local: &mut Local, keys: &[TextKey], click: Click) -> Step {
        flow.frame(ctx, Some(local), keys, |_, _, _| click)
    }

    fn selected(ctx: &Context<'_>, local: &mut Local) -> Flow {
        let mut flow = Flow::default();
        assert!(flow.open(ctx, Some(local)));
        assert_eq!(
            frame(&mut flow, ctx, local, &[], Click::Select(7)),
            Step::Editing(Some(7))
        );
        flow
    }

    #[test]
    fn the_list_offers_only_editions_the_data_profile_can_create() {
        let extended = PROFILE.with_data_profile(d2_tables::DataProfile::D2r34Extended);
        for (rotw, retail, modded) in [(true, vec![1, 2, 3], vec![2, 3]), (false, vec![1, 2], vec![2])] {
            crate::ruleset::override_rotw_for_thread(Some(rotw));
            assert_eq!(offered_editions(PROFILE), retail);
            assert_eq!(offered_editions(extended), modded);
        }
        crate::ruleset::override_rotw_for_thread(None);
    }

    #[test]
    fn an_extended_profile_never_queues_a_classic_character() {
        let extended = PROFILE.with_data_profile(d2_tables::DataProfile::D2r34Extended);
        let mut f = Fixture::offline();
        for (key, desc) in d2r_ui::frontend::CLASS_KEYS.iter().zip(d2r_ui::frontend::CLASS_DESCRIPTIONS.iter()) {
            f.strings.insert((*key).into(), format!("@{key}"));
            f.strings.insert((*desc).into(), format!("@{desc}"));
        }
        let mut ctx = f.context();
        ctx.native = Some(extended);
        let mut local = Local { writer: Some(extended), ..Local::connected() };
        let mut flow = Flow::default();
        assert!(flow.open(&ctx, Some(&local)));
        frame(&mut flow, &ctx, &mut local, &[], Click::Edition(1));
        frame(&mut flow, &ctx, &mut local, &[], Click::Select(3));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &keys("Paladin"), Click::Create), Step::Queued);
        // The Classic choice was ignored, so the character keeps the default edition.
        assert_eq!(local.attempts, [(extended, "Paladin".to_owned(), 3, 3)]);
    }

    #[test]
    fn only_matching_writer_and_form_queue_the_installed_build() {
        let f = Fixture::offline();
        for (build, other) in [(93847, 95032), (95032, 93847)] {
            let mut ctx = f.context();
            let profile = Profile::new(build, ALL_CAPABILITIES);
            ctx.native = Some(profile);
            let mut local = Local::connected();
            local.writer = Some(Profile::new(other, ALL_CAPABILITIES));
            assert!(!Flow::default().open(&ctx, Some(&local)));
            local.writer = Some(profile);
            let mut flow = selected(&ctx, &mut local);
            assert_eq!(frame(&mut flow, &ctx, &mut local, &keys("Ash"), Click::Create), Step::Queued);
            assert_eq!(local.attempts, [(profile, "Ash".to_owned(), 7, 3)]);
        }
    }

    #[test]
    fn unavailable_without_both_services_and_exact_offline_profile() {
        let mut f = Fixture::offline();
        let mut flow = Flow::default();
        let mut local = Local::connected();
        let mut ctx = f.context();
        assert!(!flow.open(&ctx, None));
        local.writer = None;
        assert!(!flow.open(&ctx, Some(&local)));
        local.writer = Some(PROFILE);
        local.exclusive = false;
        assert!(!flow.open(&ctx, Some(&local)));
        local.exclusive = true;
        for profile in [
            Profile::new(95033, ALL_CAPABILITIES),
            Profile::new(95032, ALL_CAPABILITIES & !CAP_WARLOCK),
            Profile::new(93847, ALL_CAPABILITIES & !CAP_WARLOCK),
            Profile::new(93847, REQUIRED_CAPABILITIES | CAP_WARLOCK),
            Profile {
                save_version: 104,
                ..PROFILE
            },
            Profile { layout: 1, ..PROFILE },
        ] {
            local.writer = Some(profile);
            ctx.native = Some(PROFILE);
            assert!(!flow.open(&ctx, Some(&local)));
            ctx.native = Some(profile);
            assert!(!flow.open(&ctx, Some(&local)));
        }
        local.writer = Some(PROFILE);
        ctx.native = None;
        assert!(!flow.open(&ctx, Some(&local)));
        ctx.native = Some(PROFILE);
        ctx.busy = true;
        assert!(!flow.open(&ctx, Some(&local)));
        f.select.set_roster(RosterTab::Online);
        assert!(!flow.open(&f.context(), Some(&local)));
        f.select.set_roster(RosterTab::Offline);
        f.select.tcpip = None;
        assert!(!flow.open(&f.context(), Some(&local)));
        assert!(local.attempts.is_empty());
    }

    #[test]
    fn original_edit_is_bounded_and_invalid_input_cannot_submit_a_prefix() {
        let f = Fixture::offline();
        let ctx = f.context();
        let mut local = Local::connected();
        for bad in [
            "",
            "A",
            "A1b",
            "A\u{e9}b",
            "A\u{212a}b",
            "A\0b",
            "A/B",
            ".Ab",
            "Ab-",
            "A.b_c",
            "Abcdefghijklmnop",
        ] {
            let mut flow = selected(&ctx, &mut local);
            let mut input = keys(bad);
            input.push(TextKey::Enter);
            assert_eq!(
                frame(&mut flow, &ctx, &mut local, &input, Click::Create),
                Step::Editing(Some(7))
            );
            assert!(flow.name.len() <= LIMIT);
            assert_eq!(
                frame(&mut flow, &ctx, &mut local, &[TextKey::Enter], Click::None),
                Step::Editing(Some(7))
            );
        }
        assert!(local.attempts.is_empty());
        let mut flow = selected(&ctx, &mut local);
        frame(&mut flow, &ctx, &mut local, &keys("Abcdefghijklmnop"), Click::None);
        let fix = [TextKey::Backspace, TextKey::Char('Z'), TextKey::Enter];
        assert_eq!(frame(&mut flow, &ctx, &mut local, &fix, Click::None), Step::Queued);
        assert_eq!(local.attempts, [(PROFILE, "AbcdefghijklmnZ".to_owned(), 7, 3)]);
    }

    #[test]
    fn device_names_disable_click_and_enter_until_corrected() {
        let f = Fixture::offline();
        let ctx = f.context();
        let mut local = Local::connected();
        for bad in ["CON", "aUx.Hero", "nUl", "PrN.A", "lPt\u{b9}", "COM9", "ConIn$"] {
            let mut flow = selected(&ctx, &mut local);
            let step = flow.frame(&ctx, Some(&mut local), &keys(bad), |view, _, enabled| {
                assert!(!enabled);
                assert_eq!(view.name, bad);
                Click::Create
            });
            assert_eq!(step, Step::Editing(Some(7)));
            assert_eq!(
                frame(&mut flow, &ctx, &mut local, &[TextKey::Enter], Click::None),
                Step::Editing(Some(7))
            );
            assert!(local.attempts.is_empty());
        }
        let mut flow = selected(&ctx, &mut local);
        frame(&mut flow, &ctx, &mut local, &keys("CoN"), Click::Create);
        let mut correction = keys("-Ash");
        correction.push(TextKey::Enter);
        assert_eq!(
            frame(&mut flow, &ctx, &mut local, &correction, Click::None),
            Step::Queued
        );
        assert_eq!(local.attempts, [(PROFILE, "CoN-Ash".to_owned(), 7, 3)]);
    }

    #[test]
    fn selection_fresh_rows_and_cancellation_gate_every_request() {
        let f = Fixture::offline();
        let mut ctx = f.context();
        let mut local = Local::connected();
        let mut flow = selected(&ctx, &mut local);
        let enter = [TextKey::Enter];
        assert_eq!(
            frame(&mut flow, &ctx, &mut local, &keys("Kel"), Click::Select(8)),
            Step::Editing(None)
        );
        assert_eq!(
            frame(&mut flow, &ctx, &mut local, &enter, Click::Create),
            Step::Editing(None)
        );
        frame(&mut flow, &ctx, &mut local, &[], Click::Select(7));
        let occupied = [CharacterRow {
            name: "\u{212a}EL".into(),
            ..Default::default()
        }];
        ctx.rows = &occupied;
        assert_eq!(
            frame(&mut flow, &ctx, &mut local, &enter, Click::Create),
            Step::Editing(Some(7))
        );
        ctx.rows = &[];
        assert_eq!(frame(&mut flow, &ctx, &mut local, &enter, Click::Back), Step::Back);
        assert!(flow.name.is_empty());
        assert_eq!(frame(&mut flow, &ctx, &mut local, &enter, Click::Create), Step::Back);
        let mut flow = selected(&ctx, &mut local);
        frame(&mut flow, &ctx, &mut local, &keys("Kel"), Click::None);
        assert_eq!(
            frame(
                &mut flow,
                &ctx,
                &mut local,
                &[TextKey::Enter, TextKey::Escape],
                Click::Create
            ),
            Step::Back
        );
        assert!(flow.name.is_empty() && local.attempts.is_empty());
    }

    #[test]
    fn losing_context_or_exclusive_creation_discards_the_draft() {
        let mut f = Fixture::offline();
        let mut local = Local::connected();
        for loss in 0..5 {
            let mut ctx = f.context();
            let mut flow = selected(&ctx, &mut local);
            frame(&mut flow, &ctx, &mut local, &keys("Ash"), Click::None);
            match loss {
                0 => ctx.busy = true,
                1 => ctx.native = Some(Profile::new(95032, ALL_CAPABILITIES)),
                2 => local.exclusive = false,
                3 => local.writer = None,
                _ => ctx.native = None,
            }
            assert_eq!(
                frame(&mut flow, &ctx, &mut local, &[TextKey::Enter], Click::Create),
                Step::Back
            );
            local.exclusive = true;
            local.writer = Some(PROFILE);
            assert_eq!(
                frame(&mut flow, &f.context(), &mut local, &[TextKey::Enter], Click::Create),
                Step::Back
            );
            assert!(flow.name.is_empty());
        }
        let mut flow = selected(&f.context(), &mut local);
        f.strings.remove("RotWLong");
        assert_eq!(
            frame(&mut flow, &f.context(), &mut local, &keys("Ash"), Click::Create),
            Step::Back
        );
        assert!(local.attempts.is_empty());
    }

    #[test]
    fn exactly_one_local_request_even_on_queue_refusal() {
        let f = Fixture::offline();
        let ctx = f.context();
        for accepts in [true, false] {
            let mut local = Local::connected();
            local.accepts = accepts;
            let mut flow = selected(&ctx, &mut local);
            let mut input = keys("Ash-Veil");
            input.push(TextKey::Enter);
            let result = frame(&mut flow, &ctx, &mut local, &input, Click::Create);
            assert_eq!(result, if accepts { Step::Queued } else { Step::Refused });
            assert_eq!(frame(&mut flow, &ctx, &mut local, &input, Click::Create), Step::Back);
            assert_eq!(local.attempts, [(PROFILE, "Ash-Veil".to_owned(), 7, 3)]);
            assert!(flow.name.is_empty());
        }
    }

    #[test]
    fn edition_dropdown_queues_classic_and_expansion_characters_with_class_gates() {
        let mut f = Fixture::offline();
        for (&key, &desc) in d2r_ui::frontend::CLASS_KEYS
            .iter()
            .zip(d2r_ui::frontend::CLASS_DESCRIPTIONS.iter())
        {
            f.strings.insert(key.into(), format!("@{key}"));
            f.strings.insert(desc.into(), format!("@{desc}"));
        }
        let ctx = f.context();
        let mut local = Local::connected();
        // Edition 1 (Classic): Paladin (3) succeeds, Druid (5) is blocked.
        let mut flow = Flow::default();
        assert!(flow.open(&ctx, Some(&local)));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &[], Click::Edition(1)), Step::Editing(None));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &[], Click::Select(5)), Step::Editing(None));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &[], Click::Select(3)), Step::Editing(Some(3)));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &keys("Paladin"), Click::Create), Step::Queued);
        // Edition 2 (Expansion): Assassin (6) succeeds, Warlock (7) is blocked.
        let mut flow = Flow::default();
        assert!(flow.open(&ctx, Some(&local)));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &[], Click::Edition(2)), Step::Editing(None));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &[], Click::Select(7)), Step::Editing(None));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &[], Click::Select(6)), Step::Editing(Some(6)));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &keys("Natalya"), Click::Create), Step::Queued);
        assert_eq!(
            local.attempts,
            [
                (PROFILE, "Paladin".to_owned(), 3, 1),
                (PROFILE, "Natalya".to_owned(), 6, 2),
            ]
        );
    }

    #[test]
    #[ignore = "requires installed native character layouts, fonts and strings (D2R_GAME_FILES)"]
    fn installed_open_version_list_does_not_click_through() {
        use d2r_ui::{
            assets::{Assets, GameReader},
            frontend::dropdown_list::{list_rect, row_rect},
            text::Fonts,
            ui::{Input, UiState},
        };
        d2r_assets::gamefiles::require();
        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        let layouts = Layouts::load(&assets).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let f = Fixture::offline();
        let ctx = Context {
            native: Some(PROFILE),
            select: &f.select,
            busy: false,
            rows: &[],
            strings: &assets.strings,
        };
        let mut local = Local::connected();
        let mut flow = Flow::default();
        assert!(flow.open(&ctx, Some(&local)));
        assert_eq!(frame(&mut flow, &ctx, &mut local, &[], Click::Select(4)), Step::Editing(Some(4)));
        let (field, druid) = {
            let mut measure = UiState::default();
            let input = Input::default();
            let ui = Ui::new(&assets, &mut fonts, &input, &mut measure, 1280, 720);
            let rect = |name| tree::rect(&ui, layouts.create.get(name).unwrap(), [0.; 2]);
            (rect("GameVersionDropdown"), rect("Druid"))
        };
        let rows = offered_editions(PROFILE).len();
        let expansion = row_rect(field, 1, rows, true).center();
        assert!(druid.contains(expansion), "the Expansion row {expansion:?} lies over Druid {druid:?}");
        let did = id(&[SCOPE, "GameVersionDropdown"]);
        let mut state = UiState::default();
        let mut run = |flow: &mut Flow, state: &mut UiState, cursor: [f32; 2], press: bool| {
            let mut sounds = Vec::new();
            let mut step = Step::Back;
            for down in [true, false] {
                let input = Input {
                    cursor,
                    down: press && down,
                    pressed: press && down,
                    released: press && !down,
                    dt: 1. / 60.,
                    ..Default::default()
                };
                let mut ui = Ui::new(&assets, &mut fonts, &input, state, 1280, 720);
                step = flow.draw_form(&mut ui, &layouts, &ctx, Some(&mut local), &[]);
                sounds.extend(ui.sounds.iter().cloned());
                let _ = ui.finish();
            }
            (step, sounds)
        };

        run(&mut flow, &mut state, field.center(), true);
        assert_eq!(state.open_dropdown, Some(did));
        let (step, sounds) = run(&mut flow, &mut state, expansion, true);
        assert_eq!((step, sounds), (Step::Editing(Some(4)), Vec::<String>::new()));
        assert_eq!(state.open_dropdown, None);
        assert_eq!(flow.dialog.update(&ctx, Action::Refresh).map(|v| v.edition), Some(2));

        run(&mut flow, &mut state, field.center(), true);
        run(&mut flow, &mut state, expansion, false);
        assert_ne!(state.hovered, Some(id(&[SCOPE, "Druid"])), "a row must not hover the area below");
        run(&mut flow, &mut state, field.center(), true);
        run(&mut flow, &mut state, field.center(), true);
        assert_eq!(run(&mut flow, &mut state, field.center(), true).0, Step::Editing(Some(4)));
        assert_eq!(state.open_dropdown, None);

        let list = list_rect(field, rows, true);
        let outside = [[0.1, 0.1], [0.9, 0.1], [0.1, 0.5], [0.9, 0.5], [0.5, 0.1]]
            .map(|[fx, fy]| [druid.x + druid.w * fx, druid.y + druid.h * fy])
            .into_iter()
            .find(|&p| !list.contains(p) && !field.contains(p))
            .expect("a Druid point outside the list");
        run(&mut flow, &mut state, field.center(), true);
        let (step, sounds) = run(&mut flow, &mut state, outside, true);
        assert_eq!((step, sounds), (Step::Editing(Some(4)), Vec::<String>::new()));
        assert_eq!(state.open_dropdown, None);

        // The release frame consumes the click, so the step of that frame carries the new class.
        let (step, sounds) = run(&mut flow, &mut state, outside, true);
        assert_eq!(step, Step::Editing(Some(5)));
        assert_eq!(sounds, ["cursor_barbarian_deselect_hd", "cursor_druid_select_hd"]);

        // Escape clears an open dropdown so reopening the form does not keep it open or block Druid.
        run(&mut flow, &mut state, field.center(), true);
        assert_eq!(state.open_dropdown, Some(did));
        drop(run);
        {
            let input = Input { dt: 1. / 60., ..Default::default() };
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1280, 720);
            assert_eq!(flow.draw_form(&mut ui, &layouts, &ctx, Some(&mut local), &[TextKey::Escape]), Step::Back);
            let _ = ui.finish();
        }
        assert_eq!(state.open_dropdown, None);
        assert!(flow.open(&ctx, Some(&local)));
        let mut step = Step::Back;
        for down in [true, false] {
            let input = Input {
                cursor: outside,
                down,
                pressed: down,
                released: !down,
                dt: 1. / 60.,
                ..Default::default()
            };
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1280, 720);
            step = flow.draw_form(&mut ui, &layouts, &ctx, Some(&mut local), &[]);
            let _ = ui.finish();
        }
        assert_eq!(step, Step::Editing(Some(5)));
    }

    #[test]
    fn version_dropdown_clears_on_escape_blocked_missing_and_single_edition() {
        use d2r_ui::{
            assets::{Assets, GameReader},
            frontend::tree::Tree,
            jsonc::Profile as JsonProfile,
            text::Fonts,
            ui::{Input, UiState},
        };
        if !matches!(d2r_assets::gamefiles::init_from_env(), Ok(Some(_))) {
            eprintln!("skipped: {} is not set", d2r_assets::gamefiles::ENV);
            return;
        }
        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        let layouts = Layouts::load(&assets).unwrap();
        let empty = || Tree::from_value("empty.json", &serde_json::json!({}), &JsonProfile::default());
        let missing_layouts = Layouts {
            select: empty(),
            menu: empty(),
            ribbon: empty(),
            delete: empty(),
            confirm: empty(),
            play_difficulty: empty(),
            create: empty(),
            lobby: empty(),
            create_game: empty(),
            join_game: empty(),
            queue: empty(),
            join_modal: empty(),
            chat: empty(),
            friends: empty(),
            add_friend: empty(),
            context_menu: empty(),
            ladder: empty(),
            tcpip: None,
        };
        let mut fonts = Fonts::new(&assets).unwrap();
        let did = version_dropdown_id();

        let f = Fixture::offline();
        let ctx = Context {
            native: Some(PROFILE),
            select: &f.select,
            busy: false,
            rows: &[],
            strings: &assets.strings,
        };
        let mut local = Local::connected();
        let mut flow = Flow::default();
        let mut state = UiState::default();
        let input = Input { dt: 1. / 60., ..Default::default() };

        // 1. Escape exits and clears open_dropdown; reopening does not retain stale dropdown state.
        assert!(flow.open(&ctx, Some(&local)));
        state.open_dropdown = Some(did);
        {
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1280, 720);
            assert_eq!(flow.draw_form(&mut ui, &layouts, &ctx, Some(&mut local), &[TextKey::Escape]), Step::Back);
            let _ = ui.finish();
        }
        assert_eq!(state.open_dropdown, None);
        assert!(flow.open(&ctx, Some(&local)));
        {
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1280, 720);
            assert_eq!(flow.draw_form(&mut ui, &layouts, &ctx, Some(&mut local), &[]), Step::Editing(None));
            let _ = ui.finish();
        }
        assert_eq!(state.open_dropdown, None);

        // 2. Pointer-blocked draw_form exits and clears open_dropdown.
        assert!(flow.open(&ctx, Some(&local)));
        state.open_dropdown = Some(did);
        {
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1280, 720);
            let step = ui.with_pointer_blocked(true, |ui| flow.draw_form(ui, &layouts, &ctx, Some(&mut local), &[]));
            assert_eq!(step, Step::Back);
            let _ = ui.finish();
        }
        assert_eq!(state.open_dropdown, None);

        // 3. Missing form layout exits and clears open_dropdown.
        assert!(flow.open(&ctx, Some(&local)));
        state.open_dropdown = Some(did);
        {
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1280, 720);
            assert_eq!(flow.draw_form(&mut ui, &missing_layouts, &ctx, Some(&mut local), &[]), Step::Back);
            let _ = ui.finish();
        }
        assert_eq!(state.open_dropdown, None);

        // 4. Single-edition profile (<2 editions) clears stale open_dropdown, disables opening it, and keeps Druid clickable.
        let extended = PROFILE.with_data_profile(d2_tables::DataProfile::D2r34Extended);
        crate::ruleset::override_rotw_for_thread(Some(false));
        assert_eq!(offered_editions(extended).len(), 1);
        let mut ext_ctx = Context {
            native: Some(extended),
            select: &f.select,
            busy: false,
            rows: &[],
            strings: &assets.strings,
        };
        let mut ext_local = Local { writer: Some(extended), ..Local::connected() };
        let field = {
            let mut measure = UiState::default();
            let ui = Ui::new(&assets, &mut fonts, &input, &mut measure, 1280, 720);
            tree::rect(&ui, layouts.create.get("GameVersionDropdown").unwrap(), [0.; 2])
        };
        assert!(flow.open(&ext_ctx, Some(&ext_local)));
        state.open_dropdown = Some(did);
        {
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1280, 720);
            let step = flow.draw_form(&mut ui, &layouts, &ext_ctx, Some(&mut ext_local), &[]);
            assert!(matches!(step, Step::Editing(_)), "{step:?}");
            let _ = ui.finish();
        }
        assert_eq!(state.open_dropdown, None);
        // Clicking the disabled single-edition dropdown must not reopen it.
        for down in [true, false] {
            let click_dd = Input {
                cursor: field.center(),
                down,
                pressed: down,
                released: !down,
                dt: 1. / 60.,
                ..Default::default()
            };
            let mut ui = Ui::new(&assets, &mut fonts, &click_dd, &mut state, 1280, 720);
            let step = flow.draw_form(&mut ui, &layouts, &ext_ctx, Some(&mut ext_local), &[]);
            assert!(matches!(step, Step::Editing(_)), "{step:?}");
            let _ = ui.finish();
        }
        assert_eq!(state.open_dropdown, None);
        ext_ctx.native = Some(PROFILE);
        let _ = ext_ctx;
        crate::ruleset::override_rotw_for_thread(None);
    }

    #[test]
    #[ignore = "requires installed native character layouts, fonts and strings (D2R_GAME_FILES)"]
    fn installed_offline_button_class_and_submit_use_only_the_local_queue() {
        use d2r_ui::{
            assets::{Assets, GameReader},
            text::Fonts,
            ui::{Input, UiState},
        };
        d2r_assets::gamefiles::require();
        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        let layouts = Layouts::load(&assets).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut state = UiState::default();
        let mut select = Fixture::offline().select;
        let mut local = Local::connected();
        let mut flow = Flow::default();
        let mut click = |target: &str, text: &str| {
            let entry = target == "CreateCharacter";
            let panel = if entry { &layouts.select } else { &layouts.create };
            let node = panel.get(target).unwrap();
            let cursor = {
                let mut measure = UiState::default();
                let input = Input::default();
                let ui = Ui::new(&assets, &mut fonts, &input, &mut measure, 1920, 1080);
                let r = tree::rect(&ui, node, [0.; 2]);
                assert!(r.w > 0. && r.h > 0., "{target}");
                [r.x + r.w * 0.5, r.y + r.h * 0.5]
            };
            let mut step = Step::Back;
            for down in [true, false] {
                let input = Input {
                    cursor,
                    down,
                    pressed: down,
                    released: !down,
                    dt: 1. / 60.,
                    ..Default::default()
                };
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
                if entry {
                    assert_eq!(select.draw(&mut ui, &layouts, &[], false, &[]), None);
                }
                let ctx = Context {
                    native: Some(PROFILE),
                    select: &select,
                    busy: false,
                    rows: &[],
                    strings: &assets.strings,
                };
                if entry {
                    assert!(!flow.draw_entry(&mut ui, &layouts, &ctx, None));
                    if flow.draw_entry(&mut ui, &layouts, &ctx, Some(&local)) {
                        step = Step::Editing(None);
                    }
                } else {
                    let edits = keys(if down { text } else { "" });
                    step = flow.draw_form(&mut ui, &layouts, &ctx, Some(&mut local), &edits);
                }
                let _ = ui.finish();
            }
            step
        };
        assert_eq!(click("CreateCharacter", ""), Step::Editing(None));
        assert_eq!(click("Warlock", ""), Step::Editing(Some(7)));
        assert_eq!(click("ToGame", "A1b"), Step::Editing(Some(7)));
        assert_eq!(click("ToMainMenu", ""), Step::Back);
        assert_eq!(click("CreateCharacter", ""), Step::Editing(None));
        assert_eq!(click("Warlock", ""), Step::Editing(Some(7)));
        assert_eq!(click("ToGame", "Ash_Veil"), Step::Queued);
        assert_eq!(local.attempts, [(PROFILE, "Ash_Veil".to_owned(), 7, 3)]);
    }
}
