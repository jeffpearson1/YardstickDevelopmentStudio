//! Recipe overrides for development: the team's shared entries, this site's
//! `Local\recipeOverrides.yaml`, and the developer's own overrides kept in the
//! Studio's settings, for every recipe and per recipe.
//!
//! Yardstick matches overrides by recipe id only, and applies the team's shared
//! file only when `syncSharedContent` is on, which a development clone that runs
//! on the tenant has off. So the Studio layers them itself, in this order (last
//! wins, field by field):
//!
//! 1. the team's shared entry for the recipe, read straight from the share
//!    (`SharedRecipeOverrides`), or from the last synced copy when it is offline;
//! 2. the site's entry in `Local\recipeOverrides.yaml`;
//! 3. the developer's overrides for every recipe;
//! 4. the developer's overrides for this recipe;
//! 5. whatever the caller forces (a tenant run's test name, groups and switches).
//!
//! The developer's overrides live in the Studio's settings; nothing here
//! writes to a Yardstick folder; [`crate::site_overrides`] can copy them into
//! the site file when asked.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
pub use serde_yaml::Mapping;
use serde_yaml::Value;

use crate::workspace::Workspace;

/// Fields Yardstick refuses in an override entry, or that would make the entry
/// something other than an override.
pub const RESERVED: &[&str] = &["id", "base", "variantOf"];

/// Fields a tenant run sets itself, so its test app cannot reach a real one.
pub const TEST_RUN_FIELDS: &[&str] = &["displayName", "defaultDeploymentGroups", "supersedence", "autoUpdateOnAssignment"];

/// The developer's own overrides, as YAML text so the editor keeps comments
/// and layout. Each text is a mapping of recipe field to value.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StudioOverrides {
    /// Applied to every recipe.
    pub all_recipes: String,
    /// Per recipe, by lower-case recipe id.
    pub per_recipe: BTreeMap<String, String>,
    /// Also write `all_recipes` into the workspace's `Local\recipeOverrides.yaml`
    /// for every development recipe (see [`crate::site_overrides`]).
    pub site_all_recipes: bool,
    /// Lower-case ids of the recipes whose own overrides are also written there.
    pub site_recipes: std::collections::BTreeSet<String>,
}

impl StudioOverrides {
    /// The YAML for `recipe_id`, if any.
    pub fn for_recipe(&self, recipe_id: &str) -> Option<&str> {
        self.per_recipe.get(&recipe_id.to_lowercase()).map(String::as_str).filter(|t| !t.trim().is_empty())
    }

    /// Sets (or, with blank text, removes) the YAML for `recipe_id`.
    pub fn set_recipe(&mut self, recipe_id: &str, text: &str) {
        let key = recipe_id.to_lowercase();
        if text.trim().is_empty() {
            self.per_recipe.remove(&key);
        } else {
            self.per_recipe.insert(key, text.to_string());
        }
    }
}

/// A checked block of override fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Checked {
    pub fields: Mapping,
    /// Fields the Studio does not know. They are kept: Yardstick's own recipe
    /// check is the authority, and the Studio's field list may lag behind it.
    pub warnings: Vec<String>,
}

/// Parses and checks one block of override fields. Blank text means none.
pub fn parse_fields(text: &str) -> Result<Checked> {
    if text.trim().is_empty() {
        return Ok(Checked::default());
    }
    let fields = match serde_yaml::from_str::<Value>(text) {
        Ok(Value::Null) => return Ok(Checked::default()),
        Ok(Value::Mapping(m)) => m,
        Ok(_) => bail!("List each field on its own line as `field: value`, for example `scopeTags: [Workstations]`."),
        Err(e) => bail!("This is not valid YAML: {e}"),
    };
    let mut warnings = Vec::new();
    for key in fields.keys() {
        let Some(name) = key.as_str() else { bail!("Every field name must be text, and {key:?} is not.") };
        if let Some(r) = RESERVED.iter().find(|r| r.eq_ignore_ascii_case(name)) {
            bail!("'{r}' cannot be overridden.");
        }
        if let Some(f) = TEST_RUN_FIELDS.iter().find(|f| f.eq_ignore_ascii_case(name)) {
            bail!("'{f}' is set by a tenant run itself, so the test app cannot reach a real one.");
        }
        match crate::fields::FIELDS.iter().find(|f| f.name.eq_ignore_ascii_case(name)) {
            Some(spec) if spec.name != name => bail!("'{name}' should be spelled '{}'.", spec.name),
            Some(_) => {}
            None => warnings.push(format!("'{name}' is not a recipe field the Studio knows. It is passed on as written.")),
        }
    }
    Ok(Checked { fields, warnings })
}

/// Where a field of the layered entry came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Team,
    Site,
    AllRecipes,
    ThisRecipe,
    TestRun,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Team => "team overrides",
            Source::Site => "site overrides",
            Source::AllRecipes => "yours, all recipes",
            Source::ThisRecipe => "yours, this recipe",
            Source::TestRun => "tenant run",
        }
    }
}

/// An override entry built from every layer, and where each field came from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layered {
    pub entry: Mapping,
    /// One per field of `entry`, in its order.
    pub sources: Vec<(String, Source)>,
}

impl Layered {
    fn apply(&mut self, fields: &Mapping, source: Source) {
        for (k, v) in fields {
            let name = k.as_str().unwrap_or_default().to_string();
            // Yardstick reads field names case-insensitively, so one spelling wins.
            let existing = self.entry.keys().find(|e| e.as_str().is_some_and(|s| s.eq_ignore_ascii_case(&name))).cloned();
            if let Some(old) = &existing
                && old != k
            {
                self.entry.remove(old);
            }
            self.entry.insert(k.clone(), v.clone());
            match self.sources.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(&name)) {
                Some(slot) => *slot = (name, source),
                None => self.sources.push((name, source)),
            }
        }
        // Keep `sources` in the entry's order.
        let order: Vec<String> = self.entry.keys().filter_map(|k| k.as_str().map(str::to_string)).collect();
        self.sources.sort_by_key(|(n, _)| order.iter().position(|o| o.eq_ignore_ascii_case(n)).unwrap_or(usize::MAX));
    }

    /// `field`'s value on one short line, for display.
    pub fn short_value(&self, field: &str) -> String {
        self.entry.get(field).map(short).unwrap_or_default()
    }

    /// One row per field, with the recipe's own value it replaces, if any.
    pub fn rows(&self, recipe: Option<&crate::recipe::RecipeDoc>) -> Vec<EffectiveRow> {
        self.sources
            .iter()
            .map(|(field, source)| EffectiveRow {
                field: field.clone(),
                value: self.short_value(field),
                source: *source,
                replaces: recipe.and_then(|r| r.get_ci(field)).map(short),
            })
            .collect()
    }

    /// The fields that came from somewhere other than the site file, which
    /// Yardstick would have applied anyway.
    pub fn added(&self) -> impl Iterator<Item = &(String, Source)> {
        self.sources.iter().filter(|(_, s)| *s != Source::Site)
    }
}

/// One field of the entry a run would stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveRow {
    pub field: String,
    /// The value, on one short line.
    pub value: String,
    pub source: Source,
    /// The recipe's own value it replaces, on one short line.
    pub replaces: Option<String>,
}

/// A value on one short line, for display.
pub fn short(v: &Value) -> String {
    let text = match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    let text = text.replace(['\r', '\n'], " ");
    if text.chars().count() > 60 { format!("{}…", text.chars().take(59).collect::<String>()) } else { text }
}

/// An entry's fields as YAML, for starting an editor from them.
pub fn fields_to_yaml(fields: &Mapping) -> String {
    if fields.is_empty() { String::new() } else { serde_yaml::to_string(fields).unwrap_or_default() }
}

/// The entry for `recipe_id` in a mapping of recipe id to fields, matched
/// case-insensitively as Yardstick does. An entry that is not a mapping is an error.
pub fn entry_for<'a>(entries: &'a Mapping, recipe_id: &str, what: &str) -> Result<Option<&'a Mapping>> {
    let found = entries.iter().find(|(k, _)| k.as_str().is_some_and(|s| s.eq_ignore_ascii_case(recipe_id)));
    match found {
        None | Some((_, Value::Null)) => Ok(None),
        Some((_, Value::Mapping(m))) => Ok(Some(m)),
        Some(_) => bail!("The {what} entry for '{recipe_id}' is not a mapping of fields."),
    }
}

/// Builds the entry for `recipe_id` from every layer. Fails if a layer is a
/// variant definition, or if the developer's overrides do not parse.
pub fn layer(team: Option<&Mapping>, site: Option<&Mapping>, studio: &StudioOverrides, recipe_id: &str, forced: &Mapping) -> Result<Layered> {
    for (entry, what) in [(team, "team overrides"), (site, "site overrides")] {
        if entry.is_some_and(|e| e.keys().any(|k| k.as_str().is_some_and(|s| s.eq_ignore_ascii_case("variantOf")))) {
            bail!("'{recipe_id}' is defined as a variant in the {what}, which a tenant run does not support.");
        }
    }
    let all = parse_fields(&studio.all_recipes).map_err(|e| anyhow::anyhow!("Your overrides for all recipes (Settings → Recipe overrides): {e}"))?;
    let mine = parse_fields(studio.for_recipe(recipe_id).unwrap_or_default()).map_err(|e| anyhow::anyhow!("Your overrides for '{recipe_id}': {e}"))?;
    let mut out = Layered::default();
    if let Some(t) = team {
        out.apply(t, Source::Team);
    }
    if let Some(s) = site {
        out.apply(s, Source::Site);
    }
    out.apply(&all.fields, Source::AllRecipes);
    out.apply(&mine.fields, Source::ThisRecipe);
    out.apply(forced, Source::TestRun);
    Ok(out)
}

// ---- the team's shared overrides --------------------------------------------------

/// The file a `SharedRecipeOverrides` value means, as Yardstick reads it:
/// environment variables expanded and one pair of quotes removed; a folder, or a
/// path without a `.yaml`/`.yml` extension that is not a file, means the
/// `recipeOverrides.yaml` in it.
pub fn resolve_shared_file(raw: &str) -> PathBuf {
    let path = PathBuf::from(expand_env(raw.trim().trim_matches(['"', '\'']).trim()));
    let yaml = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml"));
    if path.is_dir() || (!yaml && !path.is_file()) { path.join("recipeOverrides.yaml") } else { path }
}

/// Expands `%NAME%` as `[Environment]::ExpandEnvironmentVariables` does: an
/// unknown name is left as it is.
pub(crate) fn expand_env(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => match std::env::var(&after[..end]) {
                Ok(v) => {
                    out.push_str(&v);
                    rest = &after[end + 1..];
                }
                Err(_) => {
                    out.push('%');
                    rest = after;
                }
            },
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Where the team's entries were read from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum TeamOrigin {
    /// No shared overrides are configured, or none could be read.
    #[default]
    None,
    /// The shared file itself.
    Share(PathBuf),
    /// The last synced copy, because the share could not be read.
    Cache(PathBuf),
}

/// The team's shared override entries, by recipe id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TeamOverrides {
    pub entries: Mapping,
    pub origin: TeamOrigin,
    /// Why the share itself was not used, when that matters.
    pub note: Option<String>,
}

impl TeamOverrides {
    pub fn entry(&self, recipe_id: &str) -> Option<&Mapping> {
        entry_for(&self.entries, recipe_id, "team overrides").ok().flatten()
    }

    pub fn summary(&self) -> String {
        match &self.origin {
            TeamOrigin::Share(p) => format!("Team overrides read from {}.", p.display()),
            TeamOrigin::Cache(p) => format!("{} Used the last synced copy, {}.", self.note.clone().unwrap_or_default(), p.display()).trim().to_string(),
            TeamOrigin::None => self.note.clone().unwrap_or_else(|| "No team overrides are configured.".into()),
        }
    }
}

/// Parses an overrides file's text: a mapping of recipe id to fields.
pub fn parse_entries(text: &str) -> Result<Mapping> {
    match serde_yaml::from_str::<Value>(text) {
        Ok(Value::Null) => Ok(Mapping::new()),
        Ok(Value::Mapping(m)) => Ok(m),
        Ok(_) => bail!("it is not a mapping of recipe ids."),
        Err(e) => bail!("it is not valid YAML: {e}"),
    }
}

fn read_entries(path: &Path) -> Result<Option<Mapping>> {
    let text = match crate::read_text(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => bail!("{} could not be read: {e}", path.display()),
    };
    parse_entries(&text).map(Some).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

/// The synced copy of the shared file beside a workspace's own overrides file.
pub fn cache_path(ws: &Workspace) -> PathBuf {
    let local = &ws.layout.recipe_overrides;
    local.parent().map_or_else(|| ws.root.join("Local"), Path::to_path_buf).join("recipeOverrides.shared.yaml")
}

/// Reads the team's shared overrides for `ws`. The share is the one `ws`
/// configures, else the first production folder's. When it cannot be read, the
/// last synced copy (the workspace's, then production's) stands in.
///
/// This reads a network share and can block for a while: call it off the UI thread.
pub fn load_team(ws: &Workspace, production_roots: &[PathBuf]) -> TeamOverrides {
    let production: Vec<Workspace> = production_roots
        .iter()
        .filter(|r| !crate::same_path(r, &ws.root))
        .filter_map(|r| Workspace::open(r, &[], &[]).ok())
        .collect();
    let raw = ws.shared_recipe_overrides.clone().or_else(|| production.iter().find_map(|p| p.shared_recipe_overrides.clone()));
    let mut note = None;
    if let Some(raw) = &raw {
        let file = resolve_shared_file(raw);
        match read_entries(&file) {
            Ok(Some(entries)) => return TeamOverrides { entries, origin: TeamOrigin::Share(file), note: None },
            Ok(None) => note = Some(format!("The team overrides file {} does not exist.", file.display())),
            Err(e) => note = Some(format!("{e:#}")),
        }
    }
    for cache in std::iter::once(cache_path(ws)).chain(production.iter().map(cache_path)) {
        match read_entries(&cache) {
            Ok(Some(entries)) if raw.is_some() => return TeamOverrides { entries, origin: TeamOrigin::Cache(cache), note },
            Err(e) if raw.is_some() => note = Some(format!("{} {e:#}", note.unwrap_or_default()).trim().to_string()),
            _ => {}
        }
    }
    TeamOverrides { entries: Mapping::new(), origin: TeamOrigin::None, note }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(yaml: &str) -> Mapping {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn fields_are_checked() {
        assert_eq!(parse_fields("  \n# nothing yet\n").unwrap(), Checked::default());
        let ok = parse_fields("scopeTags: [Workstations]\nnotAField: 1\n").unwrap();
        assert_eq!(ok.fields.len(), 2);
        assert_eq!(ok.warnings.len(), 1);
        assert!(ok.warnings[0].contains("notAField"));
        for (text, want) in [
            ("- a list", "field: value"),
            ("scopeTags: [", "not valid YAML"),
            ("base: other", "'base' cannot"),
            ("VariantOf: other", "'variantOf' cannot"),
            ("displayName: Mine", "set by a tenant run"),
            ("defaultdeploymentgroups: []", "set by a tenant run"),
            ("scopetags: [A]", "spelled 'scopeTags'"),
            ("1: x", "must be text"),
        ] {
            let err = parse_fields(text).unwrap_err().to_string();
            assert!(err.contains(want), "{text}: {err}");
        }
    }

    #[test]
    fn layers_apply_in_order_and_record_their_source() {
        let team = map("scopeTags: [Team]\nowner: IT\ncategories: [Shared]\n");
        let site = map("owner: Site\n");
        let mut studio = StudioOverrides { all_recipes: "scopeTags: [Mine]\nnotes: dev\n".into(), ..Default::default() };
        studio.set_recipe("App", "notes: this one\n");
        let forced = map("displayName: YDS TEST - App\n");
        let l = layer(Some(&team), Some(&site), &studio, "APP", &forced).unwrap();
        let get = |k: &str| l.entry.get(k).cloned().unwrap();
        assert_eq!(get("scopeTags"), serde_yaml::from_str::<Value>("[Mine]").unwrap());
        assert_eq!(get("owner"), Value::from("Site"));
        assert_eq!(get("notes"), Value::from("this one"));
        assert_eq!(
            l.sources,
            vec![
                ("scopeTags".into(), Source::AllRecipes),
                ("owner".into(), Source::Site),
                ("categories".into(), Source::Team),
                ("notes".into(), Source::ThisRecipe),
                ("displayName".into(), Source::TestRun),
            ]
        );
        assert_eq!(l.added().count(), 4);
    }

    #[test]
    fn rows_name_the_recipe_value_each_field_replaces() {
        let recipe = crate::recipe::RecipeDoc::parse("id: app\ndisplayName: 7-Zip\nscopeTags: [Default]\ninstallCommand: |\n  setup.exe\n  /S\n").unwrap();
        let team = map("installCommand: |\n  setup.exe\n  /quiet\n");
        let studio = StudioOverrides { all_recipes: "scopeTags: [Mine]\nnotes: dev\n".into(), ..Default::default() };
        let l = layer(Some(&team), None, &studio, "app", &map("displayName: YDS TEST - 7-Zip\n")).unwrap();
        let rows = l.rows(Some(&recipe));
        let row = |f: &str| rows.iter().find(|r| r.field == f).unwrap().clone();
        assert_eq!(row("scopeTags"), EffectiveRow { field: "scopeTags".into(), value: r#"["Mine"]"#.into(), source: Source::AllRecipes, replaces: Some(r#"["Default"]"#.into()) });
        assert_eq!(row("installCommand").value, "setup.exe /quiet ", "one line");
        assert_eq!(row("notes").replaces, None);
        assert_eq!(row("displayName").replaces.as_deref(), Some("7-Zip"));
        assert_eq!(fields_to_yaml(&team), "installCommand: |\n  setup.exe\n  /quiet\n");
        assert_eq!(fields_to_yaml(&Mapping::new()), "");
    }

    #[test]
    fn one_spelling_of_a_field_survives() {
        let site = map("ScopeTags: [Site]\n");
        let studio = StudioOverrides { all_recipes: "scopeTags: [Mine]\n".into(), ..Default::default() };
        let l = layer(None, Some(&site), &studio, "app", &Mapping::new()).unwrap();
        assert_eq!(l.entry, map("scopeTags: [Mine]\n"));
        assert_eq!(l.sources, vec![("scopeTags".into(), Source::AllRecipes)]);
    }

    #[test]
    fn variants_and_bad_overrides_are_refused() {
        let variant = map("variantOf: zoom\n");
        let e = layer(Some(&variant), None, &StudioOverrides::default(), "zoom-lab", &Mapping::new()).unwrap_err();
        assert!(e.to_string().contains("variant in the team overrides"), "{e}");
        let bad = StudioOverrides { all_recipes: "base: x".into(), ..Default::default() };
        assert!(layer(None, None, &bad, "app", &Mapping::new()).unwrap_err().to_string().contains("all recipes"));
        let mut bad = StudioOverrides::default();
        bad.set_recipe("app", "[1, 2]");
        assert!(layer(None, None, &bad, "app", &Mapping::new()).unwrap_err().to_string().contains("for 'app'"));
        // Someone else's broken override does not matter for this recipe.
        assert!(layer(None, None, &bad, "other", &Mapping::new()).is_ok());
    }

    #[test]
    fn per_recipe_text_is_keyed_case_insensitively() {
        let mut s = StudioOverrides::default();
        s.set_recipe("7Zip", "notes: x\n");
        assert_eq!(s.for_recipe("7zip"), Some("notes: x\n"));
        s.set_recipe("7ZIP", "  ");
        assert!(s.per_recipe.is_empty() && s.for_recipe("7zip").is_none());
    }

    #[test]
    fn shared_paths_resolve_like_yardstick() {
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("Team");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(resolve_shared_file(&folder.to_string_lossy()), folder.join("recipeOverrides.yaml"));
        assert_eq!(resolve_shared_file(&format!("\"{}\"", folder.display())), folder.join("recipeOverrides.yaml"));
        let offline = d.path().join("Offline");
        assert_eq!(resolve_shared_file(&offline.to_string_lossy()), offline.join("recipeOverrides.yaml"));
        let named = d.path().join("team.YML");
        assert_eq!(resolve_shared_file(&named.to_string_lossy()), named);
        // SAFETY: tests in this module do not read this variable concurrently.
        unsafe { std::env::set_var("YDS_OVERRIDES_TEST_SHARE", d.path()) };
        assert_eq!(resolve_shared_file(r"%YDS_OVERRIDES_TEST_SHARE%\Team"), d.path().join("Team").join("recipeOverrides.yaml"));
        assert_eq!(expand_env("100% %NOPE_NOT_SET% 50%"), "100% %NOPE_NOT_SET% 50%");
    }

    fn clone(root: &Path, prefs: &str) -> Workspace {
        std::fs::create_dir_all(root.join("Local")).unwrap();
        std::fs::write(root.join("Yardstick.Project.psd1"), "@{}").unwrap();
        std::fs::write(root.join("Yardstick.ps1"), "").unwrap();
        std::fs::write(root.join("Local").join("preferences.yaml"), prefs).unwrap();
        Workspace::open(root, &[], &[]).unwrap()
    }

    #[test]
    fn team_entries_come_from_the_share_then_the_synced_copy() {
        let d = tempfile::tempdir().unwrap();
        let share = d.path().join("share");
        std::fs::create_dir(&share).unwrap();
        std::fs::write(share.join("recipeOverrides.yaml"), "\u{feff}app:\n  scopeTags: [Team]\n").unwrap();
        let ws = clone(&d.path().join("dev"), &format!("developmentOnly: false\nSharedRecipeOverrides: '{}'\n", share.display()));
        let team = load_team(&ws, &[]);
        assert_eq!(team.origin, TeamOrigin::Share(share.join("recipeOverrides.yaml")));
        assert_eq!(team.entry("APP"), Some(&map("scopeTags: [Team]\n")));
        assert!(team.entry("other").is_none());

        // The share goes offline: the last synced copy stands in, and says so.
        std::fs::remove_file(share.join("recipeOverrides.yaml")).unwrap();
        std::fs::write(cache_path(&ws), "app:\n  scopeTags: [Cached]\n").unwrap();
        let team = load_team(&ws, &[]);
        assert_eq!(team.origin, TeamOrigin::Cache(cache_path(&ws)));
        assert!(team.summary().contains("does not exist") && team.summary().contains("last synced copy"), "{}", team.summary());
        assert_eq!(team.entry("app"), Some(&map("scopeTags: [Cached]\n")));
    }

    #[test]
    fn a_dev_clone_without_a_share_uses_productions() {
        let d = tempfile::tempdir().unwrap();
        let share = d.path().join("team.yaml");
        std::fs::write(&share, "app:\n  owner: IT\n").unwrap();
        let prod = d.path().join("prod");
        clone(&prod, &format!("SharedRecipeOverrides: '{}'\n", share.display()));
        let ws = clone(&d.path().join("dev"), "developmentOnly: true\n");
        let team = load_team(&ws, std::slice::from_ref(&prod));
        assert_eq!(team.origin, TeamOrigin::Share(share.clone()));
        assert_eq!(team.entry("app"), Some(&map("owner: IT\n")));
        // No share anywhere: nothing, and no stale cache is applied.
        std::fs::write(cache_path(&ws), "app:\n  owner: Stale\n").unwrap();
        let none = load_team(&ws, &[]);
        assert_eq!(none.origin, TeamOrigin::None);
        assert!(none.entries.is_empty());
    }
}
