//! The developer's own recipe overrides, applied over the team's and the
//! site's overrides when a recipe runs on the tenant: Settings → Recipe
//! overrides for every recipe, and the Test tab's section for one recipe, which
//! also shows the entry a run would stage and where each field comes from.

use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, RichText, Ui};
use ystudio_core::overrides::{self, TeamOrigin, TeamOverrides};

use super::settings::{GROUP_GAP, form_row};
use crate::app::StudioApp;
use crate::theme;

#[derive(Default)]
pub struct OverridesState {
    /// The team's shared overrides, as last read.
    pub team: Option<TeamOverrides>,
    /// A read of the team's overrides in progress (the share can be slow).
    rx: Option<Receiver<TeamOverrides>>,
    /// The per-recipe editor's text, for the recipe id it was read for.
    recipe_text: Option<(String, String)>,
}

impl OverridesState {
    pub fn loading(&self) -> bool {
        self.rx.is_some()
    }

    #[cfg(test)]
    pub(crate) fn set_team_for_tests(&mut self, team: TeamOverrides) {
        self.rx = None;
        self.team = Some(team);
    }
}

/// Reads the team's shared overrides again, off the UI thread.
pub fn reload_team(app: &mut StudioApp) {
    let Some(ws) = app.ws.clone() else {
        app.overrides_ui.team = Some(TeamOverrides::default());
        return;
    };
    let production = app.settings.production_paths.clone();
    let (tx, rx) = channel();
    let waker = app.waker.clone();
    std::thread::spawn(move || {
        let _ = tx.send(overrides::load_team(&ws, &production));
        waker();
    });
    app.overrides_ui.rx = Some(rx);
}

/// Collects a finished read. Runs every frame.
pub fn poll(app: &mut StudioApp) {
    if let Some(team) = app.overrides_ui.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
        app.overrides_ui.rx = None;
        app.overrides_ui.team = Some(team);
    }
}

pub fn card(app: &mut StudioApp, ui: &mut Ui) {
    theme::card(ui, |ui| {
        theme::section_heading(ui, "Recipe overrides");
        ui.label(
            RichText::new(
                "Fields you always need while developing, such as your scope tag. When you run a recipe on your tenant they go over \
                 the team's shared overrides and this site's Local\\recipeOverrides.yaml. They are kept in the Studio's settings; \
                 nothing is written to the Yardstick folder.",
            )
            .weak(),
        );
        if !app.settings.tenant.enabled {
            ui.label(RichText::new("They take effect once tenant validation is switched on above.").small().weak());
        }
        ui.add_space(GROUP_GAP - 6.0);
        ui.spacing_mut().item_spacing.y = 8.0;
        let mut save = false;
        form_row(ui, "All recipes", Some("YAML: one recipe field per line, as in a recipe or an entry of Local\\recipeOverrides.yaml."), |ui| {
            let text = &mut app.settings.overrides.all_recipes;
            let r = ui.add(
                egui::TextEdit::multiline(text)
                    .font(egui::TextStyle::Monospace)
                    .desired_rows(3)
                    .hint_text("scopeTags: [Workstations]")
                    .desired_width(f32::INFINITY),
            );
            save |= r.lost_focus();
            match overrides::parse_fields(text) {
                Err(e) => {
                    ui.label(RichText::new(format!("{e:#} A tenant run is refused until this is fixed.")).small().color(theme::red()));
                }
                Ok(checked) => {
                    for w in checked.warnings {
                        ui.label(RichText::new(w).small().color(theme::amber()));
                    }
                }
            }
            let fields = overrides::TEST_RUN_FIELDS.join(", ");
            ui.label(RichText::new(format!("A tenant run always sets {fields} itself.")).small().weak());
        });
        let per_recipe = app.settings.overrides.per_recipe.len();
        if per_recipe > 0 {
            form_row(ui, "Per recipe", None, |ui| {
                ui.label(RichText::new(format!("{per_recipe} recipe(s) have overrides of their own, applied over these.")).small().weak());
            });
        }
        form_row(ui, "Team overrides", Some("The shared overrides file named by SharedRecipeOverrides in Local\\preferences.yaml."), |ui| {
            team_line(app, ui);
        });
        if save {
            app.save_settings();
        }
    });
}

/// The Test tab's overrides for one recipe: your own fields for it, and the
/// entry a tenant run would stage. Shown only with tenant validation on.
pub fn recipe_section(app: &mut StudioApp, ui: &mut Ui, id: &str) {
    if !app.settings.tenant.enabled || app.ws.is_none() {
        return;
    }
    if app.overrides_ui.team.is_none() && !app.overrides_ui.loading() {
        reload_team(app);
    }
    if app.overrides_ui.recipe_text.as_ref().is_none_or(|(for_id, _)| !for_id.eq_ignore_ascii_case(id)) {
        let text = app.settings.overrides.for_recipe(id).unwrap_or_default().to_string();
        app.overrides_ui.recipe_text = Some((id.to_string(), text));
    }
    let mine = app.settings.overrides.for_recipe(id).is_some();
    let title = if mine { "Overrides (yours for this recipe)" } else { "Overrides" };
    egui::CollapsingHeader::new(RichText::new(title).small())
        .id_salt(("recipe-overrides", id.to_lowercase()))
        .default_open(mine)
        .show(ui, |ui| {
            ui.label(
                RichText::new("Fields of yours for this recipe only, applied over your overrides for all recipes when it runs on your tenant.")
                    .small()
                    .weak(),
            );
            editor(app, ui, id);
            ui.add_space(6.0);
            effective(app, ui, id);
        });
}

fn editor(app: &mut StudioApp, ui: &mut Ui, id: &str) {
    let team_entry = app.overrides_ui.team.as_ref().and_then(|t| t.entry(id)).cloned();
    let Some((_, text)) = app.overrides_ui.recipe_text.as_mut() else { return };
    let r = ui.add(
        egui::TextEdit::multiline(text)
            .font(egui::TextStyle::Monospace)
            .desired_rows(3)
            .hint_text("scopeTags: [Workstations]")
            .desired_width(f32::INFINITY),
    );
    let mut save = r.lost_focus();
    match overrides::parse_fields(text) {
        Err(e) => {
            ui.label(RichText::new(format!("{e:#}")).small().color(theme::red()));
        }
        Ok(checked) => {
            for w in checked.warnings {
                ui.label(RichText::new(w).small().color(theme::amber()));
            }
        }
    }
    if let Some(entry) = team_entry
        && text.trim().is_empty()
        && ui
            .small_button("Copy the team's entry to edit")
            .on_hover_text("Starts your overrides from the team's shared entry for this recipe. The team's file is not changed.")
            .clicked()
    {
        let mut fields = entry;
        // A tenant run sets these itself, so they would not check.
        for f in overrides::TEST_RUN_FIELDS {
            fields.retain(|k, _| !k.as_str().is_some_and(|s| s.eq_ignore_ascii_case(f)));
        }
        *text = overrides::fields_to_yaml(&fields);
        save = true;
    }
    if save {
        let text = text.clone();
        app.settings.overrides.set_recipe(id, &text);
        app.save_settings();
    }
}

/// The entry a tenant run would stage, field by field.
fn effective(app: &StudioApp, ui: &mut Ui, id: &str) {
    if app.overrides_ui.team.is_none() || app.overrides_ui.loading() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Reading the team's overrides…").small().weak());
        });
        return;
    }
    let (Some(ws), Some(recipe)) = (&app.ws, &app.recipe) else { return };
    let doc = ystudio_core::recipe::RecipeDoc::parse(&recipe.text).ok();
    let name = doc.as_ref().and_then(|d| d.get_str("displayName")).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| id.to_string());
    let mut options = super::tenant::run_options(app, false);
    // What is in the editor, even before it is saved. A problem there is
    // already shown under it.
    if let Some((_, text)) = &app.overrides_ui.recipe_text {
        if overrides::parse_fields(text).is_err() {
            return;
        }
        options.studio.set_recipe(id, text);
    }
    let rows = match ystudio_core::tenant::run::planned_entry(ws, id, &ystudio_core::tenant::run::test_display_name(&name), &options) {
        Ok(plan) => plan.rows(doc.as_ref()),
        Err(e) => {
            ui.label(RichText::new(format!("{e:#}")).small().color(theme::red()));
            return;
        }
    };
    let (forced, rows): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.source == overrides::Source::TestRun);
    if rows.is_empty() {
        ui.label(RichText::new("No overrides apply to this recipe.").small().weak());
    } else {
        ui.label(RichText::new("A tenant run applies these to the recipe:").small());
        for row in rows {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&row.field).small().monospace().strong());
                ui.label(RichText::new(row.source.label()).small().weak());
            });
            ui.indent(("override-value", &row.field), |ui| {
                ui.add(egui::Label::new(RichText::new(&row.value).small().monospace()).wrap());
                if let Some(old) = row.replaces.as_ref().filter(|old| **old != row.value) {
                    ui.add(egui::Label::new(RichText::new(format!("instead of the recipe's {old}")).small().weak()).wrap());
                }
            });
        }
    }
    let names: Vec<&str> = forced.iter().map(|r| r.field.as_str()).collect();
    ui.label(RichText::new(format!("The run also sets {} itself.", names.join(", "))).small().weak());
}

fn team_line(app: &mut StudioApp, ui: &mut Ui) {
    let st = &app.overrides_ui;
    let summary = match (&st.team, st.loading()) {
        (_, true) => None,
        (None, false) => Some(("Not read yet.".to_string(), false)),
        (Some(t), false) if t.origin == TeamOrigin::None => Some((t.summary(), t.note.is_some())),
        (Some(t), false) => Some((format!("{} {} recipe(s) have entries.", t.summary(), t.entries.len()), matches!(t.origin, TeamOrigin::Cache(_)))),
    };
    ui.horizontal_wrapped(|ui| {
        match summary {
            None => {
                ui.spinner();
                ui.label(RichText::new("Reading the team's overrides…").small().weak());
            }
            Some((text, stale)) => {
                let text = RichText::new(text).small();
                ui.label(if stale { text.color(theme::amber()) } else { text.weak() });
            }
        }
        if ui.add_enabled(!app.overrides_ui.loading(), egui::Button::new("Read again").small()).clicked() {
            reload_team(app);
        }
    });
}

#[cfg(test)]
mod tests {
    use ystudio_core::overrides::TeamOverrides;

    use crate::app::View;
    use crate::workflow::tests::{fake_app, render};

    #[test]
    fn the_card_renders_with_good_and_bad_overrides() {
        let (_dir, mut app) = fake_app();
        app.view = View::Settings;
        app.overrides_ui.team = Some(TeamOverrides::default());
        for (name, text) in [("overrides-ok", "scopeTags: [Mine]
mystery: 1
"), ("overrides-bad", "base: other"), ("overrides-empty", "")] {
            app.settings.overrides.all_recipes = text.into();
            render(&mut app, name, 1400, 2600);
        }
    }

    /// A connected clone with tenant validation on, showing `app` on the Test tab.
    fn on_the_test_tab() -> (tempfile::TempDir, crate::app::StudioApp) {
        let (dir, mut app) = fake_app();
        std::fs::create_dir_all(dir.path().join("Local")).unwrap();
        std::fs::write(dir.path().join(r"Local\preferences.yaml"), "defaultScopeTags: []\n").unwrap();
        app.ws = Some(ystudio_core::workspace::Workspace::open(dir.path(), &[], &[dir.path().to_path_buf()]).unwrap());
        app.settings.tenant.enabled = true;
        app.refresh_recipes();
        app.open_recipe(&dir.path().join(r"Recipes\Development\app.yaml"));
        app.view = View::TestBench;
        (dir, app)
    }

    #[test]
    fn the_test_tab_shows_your_overrides_and_the_staged_entry() {
        let (dir, mut app) = on_the_test_tab();
        // Off: nothing is read or shown.
        app.settings.tenant.enabled = false;
        render(&mut app, "recipe-overrides-off", 1400, 900);
        assert!(app.overrides_ui.recipe_text.is_none() && !app.overrides_ui.loading());

        app.settings.tenant.enabled = true;
        std::fs::write(dir.path().join(r"Local\recipeOverrides.yaml"), "app:\n  owner: Site\n").unwrap();
        app.settings.overrides.all_recipes = "scopeTags: [Workstations]\n".into();
        app.settings.overrides.set_recipe("app", "scopeTags: [Labs]\nnotes: mine\n");
        app.overrides_ui.set_team_for_tests(TeamOverrides { entries: ystudio_core::overrides::parse_entries("APP:\n  categories: [Shared]\n").unwrap(), ..Default::default() });
        render(&mut app, "recipe-overrides", 1400, 1100);
        assert_eq!(app.overrides_ui.recipe_text, Some(("app".into(), "scopeTags: [Labs]\nnotes: mine\n".into())));

        // A broken override says so where it is typed.
        app.overrides_ui.recipe_text = Some(("app".into(), "displayName: Real\n".into()));
        render(&mut app, "recipe-overrides-bad", 1400, 1100);

        // Another recipe's text is not carried over.
        app.overrides_ui.recipe_text = Some(("other".into(), "notes: other\n".into()));
        render(&mut app, "recipe-overrides-reread", 1400, 1100);
        assert_eq!(app.overrides_ui.recipe_text.as_ref().map(|(id, _)| id.as_str()), Some("app"));
    }

    #[test]
    fn the_test_tab_reads_the_team_once_when_it_has_not() {
        let (_dir, mut app) = on_the_test_tab();
        assert!(app.overrides_ui.team.is_none());
        render(&mut app, "recipe-overrides-reading", 1400, 900);
        assert!(app.overrides_ui.loading() || app.overrides_ui.team.is_some());
    }

    #[test]
    fn without_a_workspace_the_team_is_empty_at_once() {
        let (_dir, mut app) = fake_app();
        app.ws = None;
        super::reload_team(&mut app);
        assert!(!app.overrides_ui.loading());
        assert_eq!(app.overrides_ui.team, Some(TeamOverrides::default()));
    }
}
