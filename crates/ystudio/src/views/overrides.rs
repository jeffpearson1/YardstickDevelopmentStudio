//! Settings → Recipe overrides: the developer's own fields for every recipe,
//! applied over the team's and the site's overrides when a recipe runs on the
//! tenant, and a look at where the team's shared overrides come from.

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

    #[test]
    fn without_a_workspace_the_team_is_empty_at_once() {
        let (_dir, mut app) = fake_app();
        app.ws = None;
        super::reload_team(&mut app);
        assert!(!app.overrides_ui.loading());
        assert_eq!(app.overrides_ui.team, Some(TeamOverrides::default()));
    }
}
