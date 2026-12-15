pub mod agent;
pub mod batch;
pub mod chat;
pub mod branches;
pub mod designer;
pub mod docs;
pub mod editor;
pub mod home;
pub mod icons;
pub mod others;
pub mod overrides;
pub mod plugin_page;
pub mod plugins;
pub mod promote;
pub mod recipes;
pub mod runs;
pub mod settings;
pub mod setup;
pub mod tenant;
pub mod testbench;
pub mod tools;
pub mod update;
pub mod ylog;
pub mod usage;
pub mod vm;

use eframe::egui::{self, RichText, Ui};

use ystudio_core::workspace::RecipeLocation;

use crate::app::{StudioApp, View};
use crate::theme::{self, FluentText as _};

/// Shows a placeholder when no workspace is open. Returns true if one is.
pub fn need_workspace(app: &mut StudioApp, ui: &mut Ui) -> bool {
    if app.ws.is_some() {
        return true;
    }
    ui.add_space(24.0);
    ui.label(RichText::new("No Yardstick folder is open.").heading());
    ui.label(RichText::new("Open or clone a workspace on the Home page.").weak());
    ui.add_space(8.0);
    if theme::primary(ui, true, "Go to Home").clicked() {
        app.view = crate::app::View::Home;
    }
    false
}

/// Shows a placeholder when no recipe is open. Returns true if one is.
pub fn need_recipe(app: &mut StudioApp, ui: &mut Ui) -> bool {
    if !need_workspace(app, ui) {
        return false;
    }
    if app.recipe.is_some() {
        return true;
    }
    ui.add_space(24.0);
    ui.label(RichText::new("No recipe is open.").heading());
    ui.label(RichText::new("Pick one in the library, or start a new one - written by the agent or from a template.").weak());
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if theme::primary(ui, true, format!("{}  Recipe Library", theme::icon::LIBRARY)).clicked() {
            app.view = crate::app::View::Recipes;
        }
        if ui.add_enabled(app.writable(), egui::Button::new("\u{E710}  New recipe…")).clicked() {
            batch::show_new_recipe(app);
        }
    });
    false
}

/// Shows how far a recipe has got: complete (the tested contents, not yet
/// published), changed since it was validated, or its latest test verdict.
/// Returns false when there is nothing to show.
pub fn recipe_status_badge(app: &StudioApp, ui: &mut Ui, id: &str) -> bool {
    use ystudio_core::validation::Completion;
    let development = app.recipes.iter().find(|r| r.id.eq_ignore_ascii_case(id))
        .is_some_and(|r| r.location == ystudio_core::workspace::RecipeLocation::Development);
    match app.completion(id) {
        Completion::Complete(r) => {
            let text = if development { "Complete · not published" } else { "Validated" };
            let warn = if r.warnings { " with warnings" } else { "" };
            theme::badge(ui, text, theme::green()).on_hover_text(format!("Passed its live install test{warn} on {}, and is unchanged since.", r.tested));
        }
        Completion::Changed(r) => {
            theme::badge(ui, "Changed since validation", theme::amber())
                .on_hover_text(format!("Passed its live install test on {}, but has been edited since. Run the live test again.", r.tested));
        }
        Completion::NotValidated => {
            let Some((v, ts)) = app.verdicts.get(id) else { return false };
            theme::badge(ui, v.label(), theme::verdict_color(*v)).on_hover_text(format!("Install test {ts}"));
        }
    }
    true
}

/// The pages of the open recipe, shown as tabs under its header.
pub const RECIPE_TABS: [(View, &str, &str); 4] = [
    (View::Designer, theme::icon::EDIT, "Design"),
    (View::Editor, theme::icon::CODE, "YAML"),
    (View::TestBench, theme::icon::CHECKLIST, "Test"),
    (View::Icons, theme::icon::PHOTO, "Icon"),
];

/// Shows one of the open recipe's pages, pointing the icon finder at it so
/// every tab works on the same app.
pub fn open_recipe_tab(app: &mut StudioApp, view: View) {
    let Some(id) = app.recipe.as_ref().map(|r| r.id.clone()) else { return };
    match view {
        View::Icons if app.icons.recipe_id.as_deref() != Some(id.as_str()) || app.icons.batch_item.is_some() => {
            icons::prepare_for_recipe(app, &id);
            // Search the web only when the recipe has no usable icon yet.
            let file = app.recipes.iter().find(|r| r.id == id).map(|r| r.meta.icon_file.clone()).unwrap_or_default();
            app.icons.auto_search = file.is_empty() || !app.ws_cache.icons.iter().any(|i| i.eq_ignore_ascii_case(&file));
        }
        _ => {}
    }
    app.view = view;
}

/// The open recipe's id, location, status, Save/Revert, and its page tabs.
pub fn recipe_header(app: &mut StudioApp, ui: &mut Ui) {
    let Some(r) = &app.recipe else { return };
    let id = r.id.clone();
    let mut save = false;
    let mut revert = false;
    let mut rename = false;
    let can_rename = r.location == RecipeLocation::Development && !r.read_only;
    // The name and badges wrap in what the buttons (measured last frame) leave,
    // so a long badge moves to a second line instead of under the buttons.
    let buttons_id = egui::Id::unique("recipe-header-buttons-width");
    let buttons_width = ui.data(|d| d.get_temp::<f32>(buttons_id)).unwrap_or(280.0);
    ui.horizontal(|ui| {
        let left = egui::vec2((ui.available_width() - buttons_width - 16.0).max(160.0), ui.available_height());
        ui.allocate_ui_with_layout(left, egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true), |ui| {
            ui.label(RichText::new(&r.id).monospace().size(24.0).strong());
            if can_rename
                && ui
                    .add(egui::Button::new("\u{E8AC}").frame(false))
                    .on_hover_text("Rename this recipe: its file name and id change together.")
                    .clicked()
            {
                rename = true;
            }
            match &r.location {
                RecipeLocation::Development => theme::badge(ui, "development", theme::amber()),
                RecipeLocation::Shipped(Some(group)) => theme::badge(ui, format!("shipped / {group}"), theme::grey()),
                RecipeLocation::Shipped(None) => theme::badge(ui, "shipped", theme::grey()),
            };
            if r.dirty() {
                theme::badge(ui, "unsaved", theme::amber());
            }
            if r.read_only {
                theme::badge(ui, "read-only", theme::red());
            }
            recipe_status_badge(app, ui, &id);
            tenant::status_badge(app, ui, &id);
        });
        let r = app.recipe.as_ref().unwrap();
        let buttons = ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            let blocked = matches!(r.conflict, Some(crate::app::DiskConflict::Changed { .. }));
            let saved = theme::primary(ui, r.dirty() && !r.read_only && !blocked, "\u{E74E}  Save  (Ctrl+S)");
            if blocked {
                saved.on_disabled_hover_text("The file changed on disk. Choose Reload from disk or Keep my edits first.");
            } else if saved.clicked() {
                save = true;
            }
            let can_revert = (r.dirty() || r.conflict.is_some()) && r.path.is_file();
            if ui.add_enabled(can_revert, egui::Button::new("\u{E7A7}  Revert"))
                .on_hover_text("Reload the file from disk, discarding unsaved edits.")
                .clicked()
            {
                revert = true;
            }
            if ui.button("\u{E838}").on_hover_text(format!("Open {} in VS Code / the default editor", r.path.display())).clicked() {
                open_external(&r.path);
            }
        });
        let width = buttons.response.rect.width();
        ui.data_mut(|d| d.insert_temp(buttons_id, width));
    });
    let mut goto = None;
    ui.horizontal_wrapped(|ui| {
        for (view, icon, name) in RECIPE_TABS {
            if ui.selectable_label(app.view == view, format!("{icon}  {name}")).clicked() && app.view != view {
                goto = Some(view);
            }
        }
    });
    conflict_bar(app, ui);
    ui.separator();
    if rename {
        open_rename(app);
    }
    if save {
        app.save_recipe();
    }
    if revert {
        app.reload_from_disk();
    }
    if let Some(view) = goto {
        open_recipe_tab(app, view);
    }
}

/// What to do about the open recipe's file changing or going away on disk
/// while it has unsaved edits (a pull, a cancelled pull request, another
/// editor, the agent).
fn conflict_bar(app: &mut StudioApp, ui: &mut Ui) {
    let Some(r) = &app.recipe else { return };
    let Some(conflict) = r.conflict.clone() else { return };
    let file = r.path.file_name().map_or_else(|| r.path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let diff_id = egui::Id::unique("recipe-disk-diff").with(r.path.clone());
    let mut action = None;
    theme::banner(ui, theme::amber(), |ui| {
        ui.horizontal_wrapped(|ui| match &conflict {
            crate::app::DiskConflict::Changed { disk } => {
                let (removed, added) = ystudio_core::textdiff::counts(&ystudio_core::textdiff::lines(&r.text, disk));
                let lines = |n: usize| if n == 1 { "1 line".to_string() } else { format!("{n} lines") };
                ui.label(format!("{file} changed on disk while you have unsaved edits: {} only in yours, {} only on disk.", lines(removed), lines(added)));
                if ui.button("Reload from disk").on_hover_text("Use the file as it is on disk. Your unsaved edits are lost.").clicked() {
                    action = Some("reload");
                }
                if ui.button("Keep my edits").on_hover_text("Keep editing your copy. Saving writes it over the file on disk.").clicked() {
                    action = Some("keep");
                }
                if ui.button("Compare").on_hover_text("Show how the file on disk differs from yours.").clicked() {
                    action = Some("compare");
                }
            }
            crate::app::DiskConflict::Deleted => {
                ui.label(format!("{file} was deleted or moved on disk."));
                if ui.button("Close it").on_hover_text("Close the recipe. Unsaved edits are lost.").clicked() {
                    action = Some("close");
                }
                if !r.read_only && ui.button("Save it again").on_hover_text("Write your copy back to the same place.").clicked() {
                    action = Some("save");
                }
            }
        });
    });
    match action {
        Some("reload") => app.reload_from_disk(),
        Some("keep") => app.keep_my_edits(),
        Some("compare") => {
            ui.data_mut(|d| d.insert_temp(diff_id, true));
        }
        Some("close") => {
            app.recipe = None;
            return;
        }
        Some("save") => {
            app.save_recipe();
        }
        _ => {}
    }
    disk_diff_window(app, ui, diff_id);
}

/// The open recipe against its file on disk, line by line.
fn disk_diff_window(app: &StudioApp, ui: &mut Ui, id: egui::Id) {
    let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let Some(r) = &app.recipe else { return };
    let Some(crate::app::DiskConflict::Changed { disk }) = &r.conflict else { return };
    if !open {
        return;
    }
    let p = theme::palette();
    egui::Window::new(format!("{} on disk", r.id))
        .id(id.with("window"))
        .open(&mut open)
        .default_size([720.0, 520.0])
        .collapsible(false)
        .show(ui.ctx(), |ui| {
            ui.label(RichText::new("Lines starting with \u{2212} are only in yours; lines starting with + are only on disk.").small().weak());
            ui.add_space(4.0);
            egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                let font = egui::FontId::monospace(12.5);
                for line in ystudio_core::textdiff::lines(&r.text, disk) {
                    let (mark, text, color, fill) = match line {
                        ystudio_core::textdiff::Line::Same(t) => (" ", t, p.text_secondary, None),
                        ystudio_core::textdiff::Line::Removed(t) => ("\u{2212}", t, p.text, Some(theme::signal_bg(theme::red()))),
                        ystudio_core::textdiff::Line::Added(t) => ("+", t, p.text, Some(theme::signal_bg(theme::green()))),
                    };
                    let frame = egui::Frame::new().fill(fill.unwrap_or(egui::Color32::TRANSPARENT)).inner_margin(egui::Margin::symmetric(4, 0));
                    frame.show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(RichText::new(format!("{mark} {text}")).font(font.clone()).color(color));
                    });
                }
            });
        });
    ui.data_mut(|d| d.insert_temp(id, open));
}

/// The Rename dialog's state for the open recipe.
#[derive(Debug, Clone, PartialEq)]
pub struct RenameDraft {
    pub new_id: String,
    pub rename_icon: bool,
    pub error: Option<String>,
}

/// Opens the Rename dialog for the open recipe. It starts from the YAML's id
/// when that no longer matches the file, so it doubles as the fix for that lint error.
pub fn open_rename(app: &mut StudioApp) {
    let Some(r) = &mut app.recipe else { return };
    let yaml_id = ystudio_core::recipe::RecipeDoc::parse(&r.text).ok().and_then(|d| d.get_str("id").map(|s| s.trim().to_string()));
    let new_id = yaml_id.filter(|y| *y != r.id && ystudio_core::recipe::is_valid_id(y)).unwrap_or_else(|| r.id.clone());
    r.rename = Some(RenameDraft { new_id, rename_icon: true, error: None });
}

/// Renames the open development recipe (file name and id together) from its
/// header, carrying unsaved edits, the icon when it is named after the recipe,
/// and the Studio's own references to the id.
pub fn rename_modal(app: &mut StudioApp, ctx: &egui::Context) {
    let Some(r) = &app.recipe else { return };
    let Some(draft) = r.rename.clone() else { return };
    let old_id = r.id.clone();
    let dirty = r.dirty();
    let icon = ystudio_core::workspace::renamable_icon(&r.text, &old_id);
    let complete = app.completion(&old_id).is_complete();
    let mut draft_out = draft.clone();
    let mut action = None;
    egui::Modal::new(egui::Id::unique("rename-recipe")).show(ctx, |ui| {
        ui.set_width(440.0);
        ui.heading("Rename recipe");
        ui.label(RichText::new("The file name and the recipe id must match, so both change.").weak());
        ui.add_space(8.0);
        ui.label("New id");
        let edit = ui.add(egui::TextEdit::singleline(&mut draft_out.new_id).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY));
        if edit.changed() {
            draft_out.error = None;
        }
        let new_id = draft_out.new_id.trim().to_string();
        let valid = ystudio_core::recipe::is_valid_id(&new_id);
        if !new_id.is_empty() && !valid {
            ui.colored_label(theme::red(), "Use lowercase letters, digits, '.', '-' or '_'.");
        } else if valid {
            ui.label(RichText::new(format!("Recipes\\Development\\{old_id}.yaml  →  {new_id}.yaml")).small().monospace().weak());
        }
        if let Some(icon) = &icon {
            let ext = std::path::Path::new(icon).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "png".into());
            ui.checkbox(&mut draft_out.rename_icon, format!("Rename the icon too: Icons\\{icon} → {new_id}.{ext}"));
        }
        if dirty {
            ui.label(RichText::new("Your unsaved changes are saved with the rename.").small());
        }
        if complete {
            ui.label(RichText::new("The recipe will no longer be complete: its contents change, so publishing needs a fresh live test.").small().color(theme::amber()));
        }
        if let Some(e) = &draft_out.error {
            ui.colored_label(theme::red(), e);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (theme::primary(ui, valid && new_id != old_id, "\u{E8AC}  Rename").clicked() || enter) && valid && new_id != old_id {
                action = Some(true);
            }
            if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                action = Some(false);
            }
        });
    });
    match action {
        Some(false) => {
            if let Some(r) = &mut app.recipe {
                r.rename = None;
            }
        }
        Some(true) => match rename_open_recipe(app, &draft_out.new_id, draft_out.rename_icon) {
            Ok(()) => {}
            Err(e) => {
                draft_out.error = Some(e);
                if let Some(r) = &mut app.recipe {
                    r.rename = Some(draft_out);
                }
            }
        },
        None => {
            if let Some(r) = &mut app.recipe {
                r.rename = Some(draft_out);
            }
        }
    }
}

fn rename_open_recipe(app: &mut StudioApp, new_id: &str, rename_icon: bool) -> Result<(), String> {
    if crate::workflow::busy(app) || !app.batch.queue.is_empty() {
        return Err("Wait for the running agent or checks to finish before renaming.".into());
    }
    let Some(r) = &app.recipe else { return Err("No recipe is open.".into()) };
    let (old_id, path, text) = (r.id.clone(), r.path.clone(), r.text.clone());
    if batch::linked_to_plugin(app, &old_id) {
        return Err(format!("A plugin work item is linked to {old_id} by id; finish or return that work before renaming."));
    }
    let ws = app.ws.as_ref().ok_or("Open a workspace first.")?;
    let renamed = ws.rename_development_recipe(&path, &text, new_id, rename_icon).map_err(|e| format!("{e:#}"))?;
    let new_id = new_id.trim().to_string();
    batch::recipe_renamed(app, &old_id, &new_id);
    app.agent.rename(&old_id, &new_id);
    chat::rename(app, &old_id, &new_id);
    if app.icons.recipe_id.as_deref().is_some_and(|i| i.eq_ignore_ascii_case(&old_id)) {
        app.icons.recipe_id = Some(new_id.clone());
    }
    app.refresh_recipes();
    let view = app.view;
    app.open_recipe(&renamed.path);
    app.view = view;
    let icon = renamed.icon.map(|(from, to)| format!("; icon {from} → {to}")).unwrap_or_default();
    app.notify(format!("Renamed {old_id} to {new_id}{icon}."));
    Ok(())
}

/// Banner explaining why actions are disabled in a production folder.
pub fn production_banner(app: &StudioApp, ui: &mut Ui) {
    if let Some(ws) = &app.ws
        && let ystudio_core::workspace::WorkspaceKind::Production { reason } = &ws.kind
    {
        theme::banner(ui, theme::red(), |ui| {
            ui.label(RichText::new("\u{E72E}  Production folder - read-only").semibold().color(theme::red()));
            ui.label(format!(
                "The Studio never writes to or runs the harness in a folder that deploys to your tenant ({reason}). \
                 Create a development clone on the Home page, then promote finished recipes with Publish-Yardstick."
            ));
        });
        ui.add_space(6.0);
    }
}

/// Branch, ahead/behind, and Fetch / Pull / Sync buttons for the open workspace.
pub fn git_bar(app: &mut StudioApp, ui: &mut Ui) {
    use crate::app::JobKind;
    let Some(ws) = &app.ws else { return };
    let writable = ws.is_writable();
    let sync_on = ws.sync_shared_content;
    let running = |k: fn(&JobKind) -> bool| app.jobs.iter().any(|j| k(&j.kind) && j.proc.is_running());
    let fetching = running(|k| matches!(k, JobKind::GitFetch));
    let pulling = running(|k| matches!(k, JobKind::GitPull));
    let syncing = running(|k| matches!(k, JobKind::SyncShared));
    let (mut fetch, mut pull, mut sync) = (false, false, false);
    ui.horizontal_wrapped(|ui| {
        match &app.git_status {
            None if app.git_checking() => {
                ui.label(RichText::new("Checking git…").small().weak());
            }
            None => {
                ui.label(RichText::new("Not a git clone").small().weak());
            }
            Some(Err(e)) => {
                ui.label(RichText::new("\u{E7BA}  git unavailable").small().color(theme::amber())).on_hover_text(e);
            }
            Some(Ok(s)) => {
                let up = s.upstream.as_deref().unwrap_or("no upstream");
                ui.label(RichText::new(format!("{} → {up}", s.branch)).small().monospace());
                if s.upstream.is_some() {
                    if s.behind > 0 {
                        theme::badge(ui, format!("{} behind", s.behind), theme::amber());
                    }
                    if s.ahead > 0 {
                        theme::badge(ui, format!("{} ahead", s.ahead), theme::blue());
                    }
                    if s.behind == 0 && s.ahead == 0 {
                        ui.label(RichText::new("up to date as of last fetch").small().weak());
                    }
                }
                if writable {
                    if ui.add_enabled(!fetching && !pulling, egui::Button::new("\u{E895}  Fetch").small()).on_hover_text("git fetch --prune").clicked() {
                        fetch = true;
                    }
                    if s.behind > 0
                        && ui
                            .add_enabled(!fetching && !pulling, egui::Button::new(format!("\u{E896}  Pull {}", s.behind)).small())
                            .on_hover_text("git pull --ff-only. Recipes\\Development is git-ignored, so your work there is untouched.")
                            .clicked()
                    {
                        pull = true;
                    }
                }
                if fetching || pulling {
                    ui.spinner();
                }
            }
        }
        if writable && sync_on {
            ui.separator();
            if ui
                .add_enabled(!syncing, egui::Button::new("\u{E895}  Sync icons & overrides").small())
                .on_hover_text("Yardstick's shared-content sync (SharedIcons / SharedRecipeOverrides in preferences.yaml)")
                .clicked()
            {
                sync = true;
            }
            if syncing {
                ui.spinner();
            }
        }
    });
    if fetch {
        app.start_git_fetch(true);
    }
    if pull {
        app.start_git_pull();
    }
    if sync {
        app.start_shared_sync(true);
    }
}

/// Recipes among `ids` with `manualDownload: true` cannot be tested without a
/// software dropbox: say so before an agent or a test run finds out the hard way.
pub fn dropbox_banner(app: &mut StudioApp, ui: &mut Ui, ids: &[String]) {
    let Some(ws) = app.ws.as_ref().filter(|w| w.is_writable() && w.software_dropbox.is_none()) else { return };
    let manual: Vec<&str> = ids
        .iter()
        .filter_map(|id| app.recipes.iter().find(|r| r.id.eq_ignore_ascii_case(id) && r.meta.manual_download))
        .map(|r| r.id.as_str())
        .collect();
    if manual.is_empty() {
        return;
    }
    let prefs = ws.layout.preferences.clone();
    let production = app.ws_cache.production_dropbox.clone();
    let mut copy = None;
    theme::banner(ui, theme::amber(), |ui| {
        ui.label(RichText::new("No software dropbox in this workspace").semibold().color(theme::amber()));
        ui.label(format!(
            "{} use{} manualDownload, so the media comes from the software dropbox, but SoftwareDropbox is not set in {}. \
             Tests stop before the download step and agents can only report that.",
            manual.join(", "),
            if manual.len() == 1 { "s" } else { "" },
            prefs.display()
        ));
        if let Some(p) = &production {
            ui.label(RichText::new(format!("Production uses {}.", p.display())).small());
        }
        ui.horizontal(|ui| {
            if ui.button("\u{E8E5}  Open preferences.yaml").clicked() {
                open_in_explorer(&prefs);
            }
            if let Some(p) = &production
                && ui.button("\u{E8C8}  Copy production's path").clicked()
            {
                copy = Some(format!("SoftwareDropbox: '{}'", p.display()));
            }
        });
    });
    if let Some(text) = copy {
        ui.ctx().copy_text(text);
        app.notify("Copied. Paste it over the SoftwareDropbox line in preferences.yaml, save, then Refresh.");
    }
    ui.add_space(6.0);
}

/// Says when a recipe's checks stopped because this computer lacks a build tool
/// the recipe declares (`buildTools`) and Yardstick could not get it, and offers
/// to try again. Shown for `ids` with a remembered `Build machine:` problem.
pub fn build_machine_banner(app: &mut StudioApp, ui: &mut Ui, ids: &[String]) {
    let problems: Vec<(String, String)> = ids
        .iter()
        .filter_map(|id| app.bench.build_machine.get(id).map(|p| (id.clone(), p.clone())))
        .collect();
    if problems.is_empty() {
        return;
    }
    let busy = app.job_running(|k| matches!(k, crate::app::JobKind::BuildTools { .. }));
    let mut get = None;
    let mut dismiss = None;
    theme::banner(ui, theme::amber(), |ui| {
        ui.label(RichText::new("This computer is missing a build tool").semibold().color(theme::amber()));
        for (id, problem) in &problems {
            ui.label(format!("{id}: {problem}"));
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new("\u{E896}  Get build tools"))
                    .on_hover_text("Runs Yardstick's Get-YardstickBuildTool for the tools this recipe declares: an installed copy if there is one, otherwise Yardstick's pinned download into Tools. Nothing is installed.")
                    .clicked()
                {
                    get = Some(id.clone());
                }
                if ui.button("Dismiss").clicked() {
                    dismiss = Some(id.clone());
                }
            });
        }
        ui.label(RichText::new("The recipe is not at fault, so no agent is sent to change it. Test it again once the tool is there.").small());
    });
    if let Some(id) = dismiss {
        app.bench.build_machine.remove(&id);
    }
    if let Some(id) = get {
        start_build_tools(app, &id);
    }
    ui.add_space(6.0);
}

/// Starts Yardstick's `Get-YardstickBuildTool` for the tools recipe `id` declares.
fn start_build_tools(app: &mut StudioApp, id: &str) {
    let Some(ws) = &app.ws else { return };
    let Some(path) = ystudio_core::pipeline::recipe_path(ws, id) else {
        app.error(format!("Could not find the recipe {id}."));
        return;
    };
    match ystudio_core::harness::get_build_tools(ws, &app.pwsh(), &path) {
        Ok(spec) => {
            app.start_job(spec, crate::app::JobKind::BuildTools { recipe_id: id.to_string() });
        }
        Err(e) => app.error(format!("{e:#}")),
    }
}

/// `Get-YardstickBuildTool` finished for recipe `id`.
pub fn build_tools_finished(app: &mut StudioApp, job: u64, id: &str, ok: bool, text: &str) {
    if ok {
        app.bench.build_machine.remove(id);
        app.notify(format!("The build tools {id} needs are ready. Test it again."));
    } else {
        if let Some(problem) = ystudio_core::pipeline::build_machine_problem(text) {
            app.bench.build_machine.insert(id.to_string(), problem);
        }
        app.console_job = Some(job);
        app.console_open = true;
        app.error(format!("Could not get the build tools {id} needs - see the console."));
    }
}

pub fn open_in_explorer(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

/// Moves a file or folder to the Recycle Bin, so a delete from the Studio can
/// be undone from Explorer.
#[cfg(windows)]
pub fn recycle(path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW};
    let path = std::path::absolute(path)?;
    if !path.exists() {
        return Ok(());
    }
    // A double-NUL-terminated list of one path.
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    // SAFETY: an all-zero SHFILEOPSTRUCTW is valid (null handles and strings).
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as _;
    // SAFETY: `op` points at `from`, which outlives the call.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 || op.fAnyOperationsAborted != 0 {
        anyhow::bail!("Windows could not move {} to the Recycle Bin (code {code:#x}).", path.display());
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn recycle(path: &std::path::Path) -> anyhow::Result<()> {
    if path.is_dir() { std::fs::remove_dir_all(path)? } else if path.exists() { std::fs::remove_file(path)? }
    Ok(())
}

/// Opens a file in VS Code if available, otherwise with the default handler.
pub fn open_external(path: &std::path::Path) {
    if let Some(code) = ystudio_core::process::which("code") {
        let _ = std::process::Command::new(code).arg(path).spawn();
    } else {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::tests::{fake_app, render};
    use ystudio_core::intake::{Batch, BatchItem};

    /// The development recipe `app`, open in the editor.
    fn open_app() -> (tempfile::TempDir, crate::app::StudioApp, std::path::PathBuf) {
        let (dir, mut app) = fake_app();
        app.refresh_recipes();
        let path = dir.path().join(r"Recipes\Development\app.yaml");
        app.open_recipe(&path);
        app.view = View::Designer;
        (dir, app, path)
    }

    /// Long badges wrap under the name; Save and Revert never cover them.
    #[test]
    fn long_header_badges_wrap_beside_the_buttons() {
        let (_dir, mut app, _path) = open_app();
        app.verdicts.insert("app".into(), (ystudio_core::results::Verdict::DryRunPassed, "now".into()));
        let r = app.recipe.as_mut().unwrap();
        r.text.push('\n');
        r.changed();
        render(&mut app, "recipe-header-badges-min", crate::app::MIN_LAYOUT.x as u32, crate::app::MIN_LAYOUT.y as u32);
        render(&mut app, "recipe-header-badges-wide", 1600, 900);
    }

    #[test]
    fn a_recipe_without_edits_follows_its_file() {
        let (_dir, mut app, path) = open_app();
        let before = app.recipe.as_ref().unwrap().text.clone();
        std::fs::write(&path, format!("{before}# changed by git\n")).unwrap();
        app.check_recipe_on_disk(true);
        let r = app.recipe.as_ref().unwrap();
        assert!(r.text.ends_with("# changed by git\n"));
        assert!(!r.dirty() && r.conflict.is_none());
        assert_eq!(app.view, View::Designer, "the page stays");

        // A touch that changes nothing is not a reload.
        let rev = app.recipe.as_ref().unwrap().rev;
        std::fs::write(&path, app.recipe.as_ref().unwrap().text.clone()).unwrap();
        app.check_recipe_on_disk(true);
        assert_eq!(app.recipe.as_ref().unwrap().rev, rev);
    }

    #[test]
    fn unsaved_edits_and_a_change_on_disk_are_resolved_by_the_user() {
        let (_dir, mut app, path) = open_app();
        let original = app.recipe.as_ref().unwrap().text.clone();
        let mine = format!("{original}# mine\n");
        let theirs = format!("{original}# theirs\n");
        {
            let r = app.recipe.as_mut().unwrap();
            r.text.clone_from(&mine);
            r.changed();
        }
        std::fs::write(&path, &theirs).unwrap();
        app.check_recipe_on_disk(true);
        assert_eq!(app.recipe.as_ref().unwrap().conflict, Some(crate::app::DiskConflict::Changed { disk: theirs.clone() }));
        assert_eq!(app.recipe.as_ref().unwrap().text, mine, "nothing of yours is lost");

        // Saving now would overwrite their change unseen.
        assert!(!app.save_recipe());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
        render(&mut app, "recipe-disk-conflict", 1400, 900);
        let id = egui::Id::unique("recipe-disk-diff").with(path.clone());
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(id, true));
        render_with(&ctx, &mut app, "recipe-disk-compare");

        // Keep my edits: still unsaved, and Save then writes them.
        app.keep_my_edits();
        let r = app.recipe.as_ref().unwrap();
        assert!(r.conflict.is_none() && r.dirty());
        assert!(app.save_recipe());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), mine);

        // Or Reload from disk (Revert reads the file too).
        std::fs::write(&path, &theirs).unwrap();
        {
            let r = app.recipe.as_mut().unwrap();
            r.text = format!("{original}# again\n");
            r.changed();
        }
        app.check_recipe_on_disk(true);
        assert!(app.recipe.as_ref().unwrap().conflict.is_some());
        app.reload_from_disk();
        let r = app.recipe.as_ref().unwrap();
        assert_eq!(r.text, theirs);
        assert!(!r.dirty() && r.conflict.is_none());

        // If the file ends up holding your text, there is nothing to resolve.
        {
            let r = app.recipe.as_mut().unwrap();
            r.text.clone_from(&mine);
            r.changed();
        }
        std::fs::write(&path, &mine).unwrap();
        app.check_recipe_on_disk(true);
        let r = app.recipe.as_ref().unwrap();
        assert!(!r.dirty() && r.conflict.is_none());
    }

    #[test]
    fn a_deleted_recipe_file_is_closed_or_saved_again() {
        let (_dir, mut app, path) = open_app();
        let text = app.recipe.as_ref().unwrap().text.clone();
        std::fs::remove_file(&path).unwrap();
        app.check_recipe_on_disk(true);
        assert_eq!(app.recipe.as_ref().unwrap().conflict, Some(crate::app::DiskConflict::Deleted));
        render(&mut app, "recipe-disk-deleted", 1400, 900);
        assert!(app.save_recipe(), "Save it again");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(app.recipe.as_ref().unwrap().conflict.is_none());
    }

    /// [`render`] on a context the test has prepared (open windows, memory).
    fn render_with(ctx: &egui::Context, app: &mut crate::app::StudioApp, name: &str) {
        crate::theme::install_fonts(ctx);
        crate::theme::apply(ctx, true);
        let mut renderer = crate::soft::SoftRenderer::new();
        for frame in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0))),
                time: Some(f64::from(frame) * 0.5),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.frame(ui));
            renderer.set_textures(&output.textures_delta);
            let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
            renderer.paint(1400, 900, output.pixels_per_point, ctx.global_style().visuals.panel_fill, &primitives);
            renderer.free_textures(&output.textures_delta);
            output.textures_delta.clear();
        }
        crate::workflow::tests::save_screenshot(&renderer, name, 1400, 900);
    }

    #[test]
    fn renaming_the_open_recipe_moves_its_file_icon_and_references() {
        let (dir, mut app) = fake_app();
        let dev = dir.path().join("Recipes").join("Development");
        let mut list = Batch::from_items("working", vec![BatchItem { app: "App".into(), existing_recipe: "app".into(), recipes: vec!["app".into()], ..Default::default() }]);
        list.id = dir.path().join("working-list").to_string_lossy().into_owned();
        app.batch.batch = Some(list);
        assert!(app.open_recipe_by_id("app"));
        app.agent.focus("app");
        app.agent.draft.freeform = "keep me".into();
        // An unsaved edit travels with the rename.
        let r = app.recipe.as_mut().unwrap();
        r.text = r.text.replace("displayName: App", "displayName: App Two");
        r.changed();
        crate::views::open_recipe_tab(&mut app, View::Designer);
        app.recipe.as_mut().unwrap().rename = Some(RenameDraft { new_id: "app-two".into(), rename_icon: true, error: None });
        render(&mut app, "rename-dialog", 1200, 760);

        rename_open_recipe(&mut app, "app-two", true).unwrap();
        assert!(!dev.join("app.yaml").exists());
        let text = std::fs::read_to_string(dev.join("app-two.yaml")).unwrap();
        assert!(text.contains("id: app-two") && text.contains("iconFile: app-two.png") && text.contains("displayName: App Two"), "{text}");
        assert!(dir.path().join("Icons").join("app-two.png").is_file());
        let r = app.recipe.as_ref().unwrap();
        assert_eq!((r.id.as_str(), r.dirty()), ("app-two", false));
        let item = &app.batch.batch.as_ref().unwrap().items[0];
        assert_eq!((item.existing_recipe.as_str(), item.recipes.as_slice()), ("app-two", ["app-two".to_string()].as_slice()));
        app.agent.focus("app-two");
        assert_eq!(app.agent.draft.freeform, "keep me");
        // A taken id is refused with a message, and nothing moves.
        assert!(rename_open_recipe(&mut app, "broken", true).unwrap_err().contains("already exists"));
        assert!(dev.join("app-two.yaml").is_file());
    }
}
