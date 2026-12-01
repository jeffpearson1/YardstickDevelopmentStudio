//! Locating a Yardstick folder, resolving its layout, and deciding whether the
//! Studio may write to it.
//!
//! The Yardstick recipe skill is explicit that a folder which runs on a schedule
//! against the tenant is *production* and must never receive experiments. The
//! Studio therefore classifies every folder before it enables any action that
//! writes files or runs the harness.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use regex::Regex;

use crate::{read_text, same_path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceKind {
    /// `developmentOnly: true` in `Local\preferences.yaml`, or a folder the user
    /// explicitly trusted as a development clone.
    Development,
    /// A fresh clone with no `Local\preferences.yaml` yet. Safe to write to, but
    /// the harness needs `Install-Yardstick.ps1 -DevelopmentOnly` first.
    Unconfigured,
    /// Read-only in the Studio. `reason` explains which rule matched.
    Production { reason: String },
}

impl WorkspaceKind {
    pub fn is_writable(&self) -> bool {
        !matches!(self, WorkspaceKind::Production { .. })
    }

    pub fn label(&self) -> &'static str {
        match self {
            WorkspaceKind::Development => "Development",
            WorkspaceKind::Unconfigured => "Development (not set up)",
            WorkspaceKind::Production { .. } => "Production (read-only)",
        }
    }
}

/// Paths from `Yardstick.Project.psd1`, resolved against the workspace root.
#[derive(Debug, Clone)]
pub struct Layout {
    pub recipes: PathBuf,
    pub development_recipes: PathBuf,
    pub icons: PathBuf,
    pub harness: PathBuf,
    pub artifacts: PathBuf,
    pub harness_artifacts: PathBuf,
    pub preferences: PathBuf,
    pub recipe_overrides: PathBuf,
    pub docs: PathBuf,
    pub templates: PathBuf,
    pub skill: PathBuf,
}

impl Layout {
    fn resolve(root: &Path, psd1: &BTreeMap<String, String>) -> Self {
        let get = |key: &str, default: &str| {
            let rel = psd1.get(key).map(String::as_str).unwrap_or(default);
            if rel == "." { root.to_path_buf() } else { root.join(rel) }
        };
        Layout {
            recipes: get("RecipesPath", "Recipes"),
            development_recipes: get("DevelopmentRecipes", r"Recipes\Development"),
            icons: get("IconsPath", "Icons"),
            harness: get("HarnessPath", r"Tests\RecipeHarness"),
            artifacts: get("ArtifactsPath", "Artifacts"),
            harness_artifacts: get("HarnessArtifacts", r"Artifacts\RecipeHarness"),
            preferences: get("Preferences", r"Local\preferences.yaml"),
            recipe_overrides: get("RecipeOverrides", r"Local\recipeOverrides.yaml"),
            docs: get("Documentation", "Docs"),
            templates: root.join("Templates"),
            skill: root.join(r".claude\skills\yardstick-recipes"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RecipeLocation {
    /// `Recipes\Development` - Git-ignored, where new work happens.
    Development,
    /// A shipped recipe, with the sub-folder name if it is not the top level.
    Shipped(Option<String>),
}

#[derive(Debug, Clone)]
pub struct RecipeEntry {
    pub id: String,
    pub path: PathBuf,
    pub location: RecipeLocation,
    pub groups: Vec<String>,
    pub meta: RecipeMeta,
}

/// The few top-level recipe fields the library, batch matcher and icon engine
/// need, with `base:` inheritance applied. Read with a line regex, not a YAML
/// parse, so listing 250+ recipes stays cheap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecipeMeta {
    pub display_name: String,
    pub publisher: String,
    pub icon_file: String,
    /// The `url` field: usually the vendor's download page.
    pub url: String,
    pub base: String,
    /// `manualDownload: true`: the media is staged in the software dropbox.
    pub manual_download: bool,
}

impl RecipeMeta {
    pub fn parse(text: &str) -> Self {
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"(?m)^(displayName|publisher|iconFile|url|base|manualDownload):[ \t]*(.*?)[ \t]*\r?$").unwrap());
        let mut m = RecipeMeta::default();
        for c in re.captures_iter(text) {
            let raw = c[2].trim();
            let value = if raw.len() >= 2 && ((raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\''))) {
                raw[1..raw.len() - 1].to_string()
            } else {
                raw.split(" #").next().unwrap_or(raw).trim().to_string()
            };
            if &c[1] == "manualDownload" {
                m.manual_download |= value.eq_ignore_ascii_case("true");
                continue;
            }
            let slot = match &c[1] {
                "displayName" => &mut m.display_name,
                "publisher" => &mut m.publisher,
                "iconFile" => &mut m.icon_file,
                "url" => &mut m.url,
                _ => &mut m.base,
            };
            if slot.is_empty() {
                *slot = value;
            }
        }
        m
    }

    fn inherit(&mut self, base: &RecipeMeta) {
        for (mine, theirs) in [
            (&mut self.display_name, &base.display_name),
            (&mut self.publisher, &base.publisher),
            (&mut self.icon_file, &base.icon_file),
            (&mut self.url, &base.url),
        ] {
            if mine.is_empty() {
                mine.clone_from(theirs);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub root: PathBuf,
    pub layout: Layout,
    pub kind: WorkspaceKind,
    pub development_only: bool,
    /// `syncSharedContent: true` in preferences: icons and recipe overrides are
    /// shared with a team location.
    pub sync_shared_content: bool,
    /// `SharedIcons` in preferences: the team's icon folder. Promotion copies
    /// icons there; they are not kept in git.
    pub shared_icons: Option<PathBuf>,
    /// `SoftwareDropbox` in preferences: where licensed media for
    /// `manualDownload` recipes is staged. Without it those recipes cannot be tested.
    pub software_dropbox: Option<PathBuf>,
    /// `SharedRecipeOverrides` in preferences, as written: the team's overrides
    /// file (or a folder holding one). See `overrides::resolve_shared_file`.
    pub shared_recipe_overrides: Option<String>,
}

/// Parses the flat `@{ Key = 'value' }` hashtable in `Yardstick.Project.psd1`.
pub fn parse_project_psd1(text: &str) -> BTreeMap<String, String> {
    let re = Regex::new(r#"(?m)^\s*(\w+)\s*=\s*['"]([^'"]*)['"]"#).unwrap();
    re.captures_iter(text).map(|c| (c[1].to_string(), c[2].to_string())).collect()
}

pub fn is_yardstick_root(path: &Path) -> bool {
    path.join("Yardstick.Project.psd1").is_file() && path.join("Yardstick.ps1").is_file()
}

impl Workspace {
    /// Opens `root` and classifies it. `production_paths` are folders the user
    /// has declared as production; `trusted_dev_paths` override the heuristic for
    /// full (non development-only) installs the user has confirmed are scratch.
    pub fn open(root: &Path, production_paths: &[PathBuf], trusted_dev_paths: &[PathBuf]) -> Result<Self> {
        if !is_yardstick_root(root) {
            bail!(
                "'{}' is not a Yardstick folder (Yardstick.Project.psd1 and Yardstick.ps1 not found).",
                root.display()
            );
        }
        let psd1 = read_text(&root.join("Yardstick.Project.psd1")).context("reading Yardstick.Project.psd1")?;
        let layout = Layout::resolve(root, &parse_project_psd1(&psd1));
        let prefs = read_preferences(&layout.preferences);
        let flag = |key: &str| prefs.as_ref().and_then(|p| p.get(key)).and_then(serde_yaml::Value::as_bool).unwrap_or(false);
        let development_only = flag("developmentOnly");
        let sync_shared_content = flag("syncSharedContent");
        // Explorer's "Copy as path" adds quotes; Yardstick strips one pair too.
        let path = |key: &str| {
            prefs
                .as_ref()
                .and_then(|p| p.get(key))
                .and_then(serde_yaml::Value::as_str)
                .map(|s| s.trim().trim_matches(['"', '\'']).trim())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        };
        let shared_icons = path("SharedIcons");
        let software_dropbox = path("SoftwareDropbox");
        let shared_recipe_overrides = path("SharedRecipeOverrides").map(|p| p.to_string_lossy().into_owned());

        let kind = classify(root, prefs.is_some(), development_only, production_paths, trusted_dev_paths);
        Ok(Workspace { root: root.to_path_buf(), layout, kind, development_only, sync_shared_content, shared_icons, software_dropbox, shared_recipe_overrides })
    }

    pub fn is_writable(&self) -> bool {
        self.kind.is_writable()
    }

    /// A development clone that has been made a full Yardstick instance: the
    /// user listed it as trusted and `developmentOnly` is off, so
    /// `Yardstick.ps1` is allowed to run and sign in to the tenant. A
    /// development-only clone, an unconfigured one and production never are.
    pub fn tenant_connected(&self) -> bool {
        self.kind == WorkspaceKind::Development && !self.development_only
    }

    /// Errors with a user-facing explanation unless the workspace is writable.
    pub fn ensure_writable(&self, action: &str) -> Result<()> {
        if let WorkspaceKind::Production { reason } = &self.kind {
            bail!(
                "Refusing to {action} in '{}': it is a production Yardstick folder ({reason}). \
                 Work in a development clone and promote with Publish-Yardstick.ps1.",
                self.root.display()
            );
        }
        Ok(())
    }

    pub fn has_skill(&self) -> bool {
        self.layout.skill.join("SKILL.md").is_file()
    }

    pub fn development_recipe_path(&self, id: &str) -> PathBuf {
        self.layout.development_recipes.join(format!("{id}.yaml"))
    }

    /// Copies a recipe into `Recipes\Development` as `id`, keeping comments and
    /// formatting. With the same id the copy overrides the shipped recipe while
    /// it is worked on; the source is never changed.
    pub fn copy_to_development(&self, src: &Path, src_id: &str, id: &str) -> Result<PathBuf> {
        self.ensure_writable("copy recipes")?;
        let dest = self.development_recipe_path(id);
        if dest.exists() {
            bail!("{} already exists.", dest.display());
        }
        let mut text = read_text(src)?;
        if id != src_id {
            // Keep `id` equal to the file name.
            let re = Regex::new(&format!(r"(?m)^id:\s*['\x22]?{}['\x22]?\s*$", regex::escape(src_id)))?;
            text = re.replace(&text, format!("id: {id}").as_str()).into_owned();
        }
        std::fs::create_dir_all(&self.layout.development_recipes)?;
        std::fs::write(&dest, text).with_context(|| format!("writing {}", dest.display()))?;
        Ok(dest)
    }

    /// Renames a development recipe: the file and its `id` together, since the two
    /// must match. `text` is the recipe's current contents (unsaved edits included);
    /// the renamed file is written with them and the old file is removed. With
    /// `rename_icon`, an `iconFile` named after the old id is renamed to match.
    pub fn rename_development_recipe(&self, path: &Path, text: &str, new_id: &str, rename_icon: bool) -> Result<Renamed> {
        self.ensure_writable("rename recipes")?;
        if !path.parent().is_some_and(|p| same_path(p, &self.layout.development_recipes)) {
            bail!("Only development recipes can be renamed. Copy a shipped recipe to Development first.");
        }
        let old_id = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let new_id = new_id.trim();
        if !crate::recipe::is_valid_id(new_id) {
            bail!("'{new_id}' is not a valid id: use lowercase letters, digits, '.', '-' or '_'.");
        }
        if new_id == old_id {
            bail!("The recipe is already called {new_id}.");
        }
        let dest = self.development_recipe_path(new_id);
        // ids are lowercase, so a differently-cased existing file is the same recipe only when ids match.
        if dest.exists() && !new_id.eq_ignore_ascii_case(&old_id) {
            bail!("{} already exists.", dest.display());
        }
        if let Some(shipped) = self.find_recipe(new_id).filter(|p| !same_path(p, path) && !same_path(p, &dest)) {
            bail!("A shipped recipe is already called {new_id} ({}); a development recipe with that id would replace it.", shipped.display());
        }
        let mut text = crate::recipe::set_top_level_scalar(text, "id", new_id);
        let mut icon = None;
        if rename_icon && let Some(from) = renamable_icon(text.as_str(), &old_id) {
            let ext = Path::new(&from).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "png".into());
            let to = format!("{new_id}.{ext}");
            let (src, dst) = (self.layout.icons.join(&from), self.layout.icons.join(&to));
            if dst.exists() {
                bail!("{} already exists; choose another id or leave the icon as it is.", dst.display());
            }
            std::fs::rename(&src, &dst).with_context(|| format!("renaming {}", src.display()))?;
            text = crate::recipe::set_top_level_scalar(&text, "iconFile", &to);
            icon = Some((from, to));
        }
        let written = std::fs::write(&dest, &text).with_context(|| format!("writing {}", dest.display()));
        if let Err(e) = written {
            if let Some((from, to)) = &icon {
                let _ = std::fs::rename(self.layout.icons.join(to), self.layout.icons.join(from));
            }
            return Err(e);
        }
        if !same_path(path, &dest) {
            std::fs::remove_file(path).with_context(|| format!("removing {} after writing {}", path.display(), dest.display()))?;
        }
        Ok(Renamed { old_id, path: dest, text, icon })
    }

    pub fn icon_exists(&self, icon_file: &str) -> bool {
        !icon_file.trim().is_empty() && self.layout.icons.join(icon_file.trim()).is_file()
    }

    pub fn list_icons(&self) -> Vec<String> {
        let mut icons: Vec<String> = std::fs::read_dir(&self.layout.icons)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| {
                let n = n.to_lowercase();
                n.ends_with(".png") || n.ends_with(".jpg") || n.ends_with(".jpeg")
            })
            .collect();
        icons.sort_by_key(|n| n.to_lowercase());
        icons
    }

    /// Every `*.yaml` recipe under `Recipes\`, development recipes included.
    pub fn list_recipes(&self) -> Vec<RecipeEntry> {
        let groups = self.recipe_groups();
        let mut out = Vec::new();
        collect_yaml(&self.layout.recipes, &mut |path| {
            let Some(id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { return };
            let location = if path.starts_with(&self.layout.development_recipes) {
                RecipeLocation::Development
            } else {
                let parent = path.parent().unwrap_or(&self.layout.recipes);
                if same_path(parent, &self.layout.recipes) {
                    RecipeLocation::Shipped(None)
                } else {
                    RecipeLocation::Shipped(parent.file_name().map(|n| n.to_string_lossy().into_owned()))
                }
            };
            let member_of = groups
                .iter()
                .filter(|(_, ids)| ids.iter().any(|g| g.eq_ignore_ascii_case(&id)))
                .map(|(g, _)| g.clone())
                .collect();
            let meta = read_text(path).map(|t| RecipeMeta::parse(&t)).unwrap_or_default();
            out.push(RecipeEntry { id, path: path.to_path_buf(), location, groups: member_of, meta });
        });
        out.sort_by(|a, b| a.location.cmp(&b.location).then_with(|| a.id.to_lowercase().cmp(&b.id.to_lowercase())));
        // `base:` names another recipe file; development copies are listed first,
        // so the first match is the one Yardstick would merge with.
        let metas: Vec<(String, RecipeMeta)> = out.iter().map(|r| (r.id.to_lowercase(), r.meta.clone())).collect();
        for r in &mut out {
            let mut base = r.meta.base.trim().trim_end_matches(".yaml").to_lowercase();
            for _ in 0..4 {
                if base.is_empty() || base == r.id.to_lowercase() {
                    break;
                }
                let Some((_, b)) = metas.iter().find(|(id, _)| *id == base) else { break };
                r.meta.inherit(b);
                base = b.base.trim().trim_end_matches(".yaml").to_lowercase();
            }
        }
        out
    }

    /// `RecipeGroups.yaml`: group name -> recipe ids.
    pub fn recipe_groups(&self) -> BTreeMap<String, Vec<String>> {
        let Ok(text) = read_text(&self.root.join("RecipeGroups.yaml")) else { return BTreeMap::new() };
        let Ok(serde_yaml::Value::Mapping(map)) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
            return BTreeMap::new();
        };
        map.into_iter()
            .filter_map(|(k, v)| {
                let name = k.as_str()?.to_string();
                let ids = v
                    .as_sequence()
                    .map(|s| s.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                Some((name, ids))
            })
            .collect()
    }

    /// Finds a recipe by id, preferring the development copy.
    pub fn find_recipe(&self, id: &str) -> Option<PathBuf> {
        let dev = self.development_recipe_path(id);
        if dev.is_file() {
            return Some(dev);
        }
        self.list_recipes().into_iter().find(|r| r.id == id).map(|r| r.path)
    }

    pub fn templates(&self) -> Vec<PathBuf> {
        let mut t: Vec<PathBuf> = std::fs::read_dir(&self.layout.templates)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("yaml")))
            .collect();
        t.sort();
        t
    }

    /// Markdown documents worth surfacing in the Docs view.
    pub fn documents(&self) -> Vec<(String, PathBuf)> {
        let mut docs = Vec::new();
        let mut push = |label: &str, path: PathBuf| {
            if path.is_file() {
                docs.push((label.to_string(), path));
            }
        };
        push("Recipe skill (SKILL.md)", self.layout.skill.join("SKILL.md"));
        push("Skill: field reference", self.layout.skill.join(r"references\fields.md"));
        push("Skill: installer patterns", self.layout.skill.join(r"references\installer-patterns.md"));
        push("Skill: test harness", self.layout.skill.join(r"references\test-harness.md"));
        push("Writing recipes", self.layout.docs.join("WritingRecipes.md"));
        push("Software dropbox", self.layout.docs.join("SoftwareDropbox.md"));
        push("Installation", self.layout.docs.join("Installation.md"));
        push("Harness README", self.layout.harness.join("README.md"));
        push("Yardstick README", self.root.join("README.md"));
        push("Changelog", self.root.join("CHANGELOG.md"));
        docs
    }
}

fn read_preferences(path: &Path) -> Option<serde_yaml::Mapping> {
    let text = read_text(path).ok()?;
    match serde_yaml::from_str::<serde_yaml::Value>(&text) {
        Ok(serde_yaml::Value::Mapping(m)) => Some(m),
        // An empty or comment-only file is still a configured instance.
        _ => Some(serde_yaml::Mapping::new()),
    }
}

fn classify(
    root: &Path,
    has_prefs: bool,
    development_only: bool,
    production_paths: &[PathBuf],
    trusted_dev_paths: &[PathBuf],
) -> WorkspaceKind {
    if production_paths.iter().any(|p| same_path(p, root)) {
        return WorkspaceKind::Production { reason: "listed as a production path in Studio settings".into() };
    }
    if development_only {
        return WorkspaceKind::Development;
    }
    if trusted_dev_paths.iter().any(|p| same_path(p, root)) {
        return WorkspaceKind::Development;
    }
    if has_prefs {
        return WorkspaceKind::Production {
            reason: "Local\\preferences.yaml exists without developmentOnly: true, so this is a full Intune-connected install"
                .into(),
        };
    }
    WorkspaceKind::Unconfigured
}

fn collect_yaml(dir: &Path, f: &mut dyn FnMut(&Path)) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_yaml(&path, f);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("yaml")) {
            f(&path);
        }
    }
}

/// Finds a sensible default Yardstick folder to open on first launch: a sibling
/// development clone if there is one, otherwise the production folder (read-only).
pub fn discover_default(production: &Path) -> Option<PathBuf> {
    let parent = production.parent()?;
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_yardstick_root(p) && !same_path(p, production))
        .collect();
    candidates.sort();
    candidates.into_iter().next().or_else(|| is_yardstick_root(production).then(|| production.to_path_buf()))
}

/// Gives the Yardstick clone at `dest` a copy of `source`'s preferences, so
/// packaging there uses the same SoftwareDropbox, archive, credential target and
/// app defaults. Paths that point inside `source` are rewritten to point inside
/// `dest`. Returns `false`, changing nothing, when `dest` already has
/// preferences or `source` has none.
pub fn copy_preferences(source: &Workspace, dest: &Path) -> Result<bool> {
    let target = Workspace::open(dest, &[], &[])?.layout.preferences;
    if target.exists() || !source.layout.preferences.is_file() {
        return Ok(false);
    }
    let text = read_text(&source.layout.preferences).with_context(|| format!("reading {}", source.layout.preferences.display()))?;
    let text = text.replace(&*source.root.to_string_lossy(), &dest.to_string_lossy());
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::write(&target, text).with_context(|| format!("writing {}", target.display()))?;
    Ok(true)
}

/// The result of [`Workspace::rename_development_recipe`].
#[derive(Debug, Clone, PartialEq)]
pub struct Renamed {
    pub old_id: String,
    pub path: PathBuf,
    /// The contents as written, with the new `id` (and `iconFile`).
    pub text: String,
    /// The icon file renamed, from and to.
    pub icon: Option<(String, String)>,
}

/// The recipe's `iconFile`, when it is named after `id` and can follow a rename.
pub fn renamable_icon(text: &str, id: &str) -> Option<String> {
    let doc = crate::recipe::RecipeDoc::parse(text).ok()?;
    let file = doc.get_str("iconFile")?.trim().to_string();
    let stem = Path::new(&file).file_stem()?.to_string_lossy().into_owned();
    (stem.eq_ignore_ascii_case(id) && !file.contains(['\\', '/', ':'])).then_some(file)
}

#[cfg(test)]
pub(crate) use tests::fake_workspace;

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn fake_workspace(prefs: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("Yardstick.Project.psd1"),
            "@{\n    RuntimeRoot = '.'\n    RecipesPath = 'Recipes'\n    DevelopmentRecipes = 'Recipes\\Development'\n}\n",
        )
        .unwrap();
        std::fs::write(root.join("Yardstick.ps1"), "# stub").unwrap();
        std::fs::create_dir_all(root.join(r"Recipes\Development")).unwrap();
        std::fs::create_dir_all(root.join(r"Recipes\Jetbrains")).unwrap();
        std::fs::create_dir_all(root.join("Icons")).unwrap();
        std::fs::write(root.join(r"Recipes\7zip.yaml"), "id: 7zip\n").unwrap();
        std::fs::write(root.join(r"Recipes\Jetbrains\clion.yaml"), "id: clion\n").unwrap();
        std::fs::write(root.join(r"Recipes\Development\brave.yaml"), "id: brave\n").unwrap();
        std::fs::write(root.join("RecipeGroups.yaml"), "Development:\n  - brave\nCore:\n  - 7zip\n").unwrap();
        std::fs::write(root.join(r"Icons\7zip.png"), [0u8]).unwrap();
        if let Some(p) = prefs {
            std::fs::create_dir_all(root.join("Local")).unwrap();
            std::fs::write(root.join(r"Local\preferences.yaml"), p).unwrap();
        }
        dir
    }

    #[test]
    fn a_new_clone_gets_the_source_preferences_with_its_own_paths() {
        let src = fake_workspace(Some(""));
        let root = src.path().display().to_string();
        let prefs = format!("SoftwareDropbox: '\\\\server\\Dropbox'\ncredentialTarget: \"Yardstick:IntuneGraph\"\nBuildspace: '{root}\\Artifacts\\BuildSpace'\n");
        std::fs::write(src.path().join(r"Local\preferences.yaml"), &prefs).unwrap();
        let source = Workspace::open(src.path(), &[], &[]).unwrap();
        let dest = fake_workspace(None);

        assert!(copy_preferences(&source, dest.path()).unwrap());
        let copied = std::fs::read_to_string(dest.path().join(r"Local\preferences.yaml")).unwrap();
        assert_eq!(copied, prefs.replace(&root, &dest.path().display().to_string()));
        let ws = Workspace::open(dest.path(), &[], &[]).unwrap();
        assert_eq!(ws.software_dropbox, Some(PathBuf::from(r"\\server\Dropbox")));

        // Preferences already there are never replaced.
        std::fs::write(dest.path().join(r"Local\preferences.yaml"), "developmentOnly: true\n").unwrap();
        assert!(!copy_preferences(&source, dest.path()).unwrap());
        assert_eq!(std::fs::read_to_string(dest.path().join(r"Local\preferences.yaml")).unwrap(), "developmentOnly: true\n");

        // A source without preferences has nothing to give.
        let bare_dir = fake_workspace(None);
        let bare = Workspace::open(bare_dir.path(), &[], &[]).unwrap();
        let fresh = fake_workspace(None);
        assert!(!copy_preferences(&bare, fresh.path()).unwrap());
        assert!(!fresh.path().join(r"Local\preferences.yaml").exists());
    }

    #[test]
    fn parses_psd1() {
        let m = parse_project_psd1("@{\n  RecipesPath = 'Recipes'\n  HarnessPath = \"Tests\\RecipeHarness\"\n}");
        assert_eq!(m["RecipesPath"], "Recipes");
        assert_eq!(m["HarnessPath"], r"Tests\RecipeHarness");
    }

    #[test]
    fn renaming_moves_the_file_id_and_icon_together() {
        let d = fake_workspace(None);
        let root = d.path();
        let ws = Workspace::open(root, &[], &[]).unwrap();
        std::fs::write(root.join(r"Icons\brave.png"), [1u8]).unwrap();
        let old = root.join(r"Recipes\Development\brave.yaml");
        // Unsaved edits travel with the rename.
        let edited = "id: brave\ndisplayName: Brave Browser\niconFile: brave.png\n";
        let r = ws.rename_development_recipe(&old, edited, "brave-browser", true).unwrap();
        assert_eq!(r.old_id, "brave");
        assert_eq!(r.path, root.join(r"Recipes\Development\brave-browser.yaml"));
        assert!(!old.exists());
        let written = std::fs::read_to_string(&r.path).unwrap();
        assert_eq!(written, "id: brave-browser\ndisplayName: Brave Browser\niconFile: brave-browser.png\n");
        assert_eq!(r.icon, Some(("brave.png".into(), "brave-browser.png".into())));
        assert!(root.join(r"Icons\brave-browser.png").is_file() && !root.join(r"Icons\brave.png").exists());
    }

    #[test]
    fn renaming_refuses_shipped_recipes_bad_ids_and_collisions() {
        let d = fake_workspace(None);
        let root = d.path();
        let ws = Workspace::open(root, &[], &[]).unwrap();
        let dev = root.join(r"Recipes\Development\brave.yaml");
        let err = |p: &Path, id: &str| format!("{:#}", ws.rename_development_recipe(p, "id: x\n", id, false).unwrap_err());
        assert!(err(&root.join(r"Recipes\7zip.yaml"), "sevenzip").contains("Only development recipes"));
        assert!(err(&dev, "Brave Browser").contains("not a valid id"));
        assert!(err(&dev, "brave").contains("already called"));
        assert!(err(&dev, "7zip").contains("shipped recipe is already called 7zip"));
        std::fs::write(root.join(r"Recipes\Development\other.yaml"), "id: other\n").unwrap();
        assert!(err(&dev, "other").contains("already exists"));
        // An icon that is not named after the recipe stays put.
        let kept = ws.rename_development_recipe(&dev, "id: brave\niconFile: shared.png\n", "brave2", true).unwrap();
        assert_eq!(kept.icon, None);
        assert!(kept.text.contains("iconFile: shared.png"));
        let prod = Workspace::open(root, &[root.to_path_buf()], &[]).unwrap();
        assert!(prod.rename_development_recipe(&kept.path, "id: brave2\n", "brave3", false).is_err());
    }

    #[test]
    fn classifies_unconfigured_clone() {
        let d = fake_workspace(None);
        let ws = Workspace::open(d.path(), &[], &[]).unwrap();
        assert_eq!(ws.kind, WorkspaceKind::Unconfigured);
        assert!(ws.is_writable());
    }

    #[test]
    fn classifies_development_only() {
        let d = fake_workspace(Some("developmentOnly: true\n"));
        let ws = Workspace::open(d.path(), &[], &[]).unwrap();
        assert_eq!(ws.kind, WorkspaceKind::Development);
        assert_eq!(ws.software_dropbox, None);
    }

    #[test]
    fn reads_the_software_dropbox_and_manual_download() {
        let d = fake_workspace(Some("developmentOnly: true\nSoftwareDropbox: '\"\\\\server\\Dropbox\"'\n"));
        let ws = Workspace::open(d.path(), &[], &[]).unwrap();
        assert_eq!(ws.software_dropbox.as_deref(), Some(Path::new(r"\\server\Dropbox")));
        let empty = fake_workspace(Some("developmentOnly: true\nSoftwareDropbox:\n"));
        assert_eq!(Workspace::open(empty.path(), &[], &[]).unwrap().software_dropbox, None);
        assert!(RecipeMeta::parse("id: x\nmanualDownload: true\n").manual_download);
        assert!(!RecipeMeta::parse("id: x\nmanualDownload: false # staged later\n").manual_download);
    }

    #[test]
    fn full_install_is_production_unless_trusted() {
        let d = fake_workspace(Some("defaultScopeTags: []\n"));
        let ws = Workspace::open(d.path(), &[], &[]).unwrap();
        assert!(!ws.is_writable());
        assert!(ws.ensure_writable("save").is_err());
        let ws = Workspace::open(d.path(), &[], &[d.path().to_path_buf()]).unwrap();
        assert!(ws.is_writable());
    }

    #[test]
    fn only_a_trusted_full_install_is_tenant_connected() {
        let full = fake_workspace(Some("defaultScopeTags: []\n"));
        let root = full.path().to_path_buf();
        // Untrusted, a full install is production.
        assert!(!Workspace::open(&root, &[], &[]).unwrap().tenant_connected());
        // Trusted, it is a development clone that may talk to the tenant.
        let trusted = std::slice::from_ref(&root);
        assert!(Workspace::open(&root, &[], trusted).unwrap().tenant_connected());
        // Production wins over trust.
        assert!(!Workspace::open(&root, trusted, trusted).unwrap().tenant_connected());
        // Development-only and unconfigured clones are never connected.
        let dev = fake_workspace(Some("developmentOnly: true\n"));
        assert!(!Workspace::open(dev.path(), &[], &[dev.path().to_path_buf()]).unwrap().tenant_connected());
        let fresh = fake_workspace(None);
        assert!(!Workspace::open(fresh.path(), &[], &[]).unwrap().tenant_connected());
    }

    #[test]
    fn listed_production_path_wins_over_development_only() {
        let d = fake_workspace(Some("developmentOnly: true\n"));
        let ws = Workspace::open(d.path(), &[d.path().to_path_buf()], &[]).unwrap();
        assert!(matches!(ws.kind, WorkspaceKind::Production { .. }));
    }

    #[test]
    fn lists_recipes_with_locations_and_groups() {
        let d = fake_workspace(None);
        let ws = Workspace::open(d.path(), &[], &[]).unwrap();
        let recipes = ws.list_recipes();
        assert_eq!(recipes.len(), 3);
        assert_eq!(recipes[0].id, "brave");
        assert_eq!(recipes[0].location, RecipeLocation::Development);
        assert_eq!(recipes[0].groups, vec!["Development".to_string()]);
        assert!(recipes.iter().any(|r| r.id == "clion" && r.location == RecipeLocation::Shipped(Some("Jetbrains".into()))));
        assert!(ws.icon_exists("7zip.png"));
        assert!(!ws.icon_exists("nope.png"));
        assert_eq!(ws.find_recipe("brave").unwrap(), ws.development_recipe_path("brave"));
    }

    #[test]
    fn reads_meta_with_base_inheritance() {
        let d = fake_workspace(None);
        std::fs::write(
            d.path().join(r"Recipes\7zip.yaml"),
            "id: 7zip\ndisplayName: \"7-Zip\"\npublisher: Igor Pavlov # vendor\niconFile: 7zip.png\nurl: https://7-zip.org\ninstallScript: |\n  displayName: nested\n",
        )
        .unwrap();
        std::fs::write(d.path().join(r"Recipes\Development\brave.yaml"), "id: brave\nbase: 7zip\ndisplayName: Brave\n").unwrap();
        let ws = Workspace::open(d.path(), &[], &[]).unwrap();
        let recipes = ws.list_recipes();
        let seven = recipes.iter().find(|r| r.id == "7zip").unwrap();
        assert_eq!(seven.meta.display_name, "7-Zip");
        assert_eq!(seven.meta.publisher, "Igor Pavlov");
        let brave = recipes.iter().find(|r| r.id == "brave").unwrap();
        assert_eq!(brave.meta.display_name, "Brave");
        assert_eq!(brave.meta.icon_file, "7zip.png");
        assert_eq!(brave.meta.url, "https://7-zip.org");
    }

    #[test]
    fn copies_to_development_keeping_text_and_never_overwriting() {
        let d = fake_workspace(Some("developmentOnly: true\n"));
        let src = d.path().join(r"Recipes\7zip.yaml");
        std::fs::write(&src, "id: 7zip # shipped\ndisplayName: 7-Zip\n").unwrap();
        let ws = Workspace::open(d.path(), &[], &[]).unwrap();
        let same = ws.copy_to_development(&src, "7zip", "7zip").unwrap();
        assert_eq!(std::fs::read_to_string(&same).unwrap(), "id: 7zip # shipped\ndisplayName: 7-Zip\n");
        assert!(ws.copy_to_development(&src, "7zip", "7zip").is_err());
        std::fs::write(&src, "id: 7zip\ndisplayName: 7-Zip\n").unwrap();
        let renamed = ws.copy_to_development(&src, "7zip", "7zipbeta").unwrap();
        assert!(std::fs::read_to_string(renamed).unwrap().starts_with("id: 7zipbeta\n"));
        let prod = Workspace::open(d.path(), &[d.path().to_path_buf()], &[]).unwrap();
        assert!(prod.copy_to_development(&src, "7zip", "other").is_err());
    }

    #[test]
    fn rejects_non_yardstick_folder() {
        let d = tempfile::tempdir().unwrap();
        assert!(Workspace::open(d.path(), &[], &[]).is_err());
    }
}
