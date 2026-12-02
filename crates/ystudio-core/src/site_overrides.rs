//! Writing the developer's own overrides into the workspace's
//! `Local\recipeOverrides.yaml`, so Yardstick's own runs apply them too, not
//! only the Studio's tenant runs.
//!
//! Two settings choose what is written (see [`StudioOverrides`]): the overrides
//! for every recipe, written for each recipe in `Recipes\Development`, and a
//! recipe's own overrides, for the recipes ticked to have them written. The file
//! is kept in step with them: when a setting changes, a development recipe is
//! added or removed, or a recipe is unticked, the fields follow.
//!
//! The site file is the user's, so the Studio only ever changes the fields it
//! wrote itself. It records them, with the value it wrote, in a ledger beside
//! the file (`recipeOverrides.studio.json`):
//!
//! - a field the site file already sets is left alone and reported;
//! - a field the Studio wrote and someone has since edited is no longer the
//!   Studio's, and is left alone;
//! - entries elsewhere in the file keep their text, comments and order.
//!
//! Nothing is written while `syncSharedContent` is on, because the file then
//! syncs both ways with the team's shared copy, or to a production folder.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};

use crate::overrides::{StudioOverrides, parse_fields, short};
use crate::workspace::{RecipeEntry, RecipeLocation, Workspace};

/// The ledger's file name, beside the site file.
pub const LEDGER_FILE: &str = "recipeOverrides.studio.json";

/// The fields the Studio wrote into the site file, by lower-case recipe id.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteLedger {
    pub entries: BTreeMap<String, LedgerEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LedgerEntry {
    /// The recipe id as it is written in the site file.
    pub key: String,
    /// The Studio added the entry, so it removes it once it holds nothing else.
    pub created: bool,
    /// Field name to the value written, as YAML.
    pub fields: BTreeMap<String, String>,
}

impl SiteLedger {
    pub fn field_count(&self) -> usize {
        self.entries.values().map(|e| e.fields.len()).sum()
    }
}

/// A field the Studio wanted to write but did not, because the site file
/// already sets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub recipe: String,
    pub field: String,
    /// The site file's value, on one short line.
    pub site_value: String,
}

/// The outcome of keeping the site file in step.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SiteReport {
    pub path: PathBuf,
    /// What the Studio manages in the file afterwards.
    pub ledger: SiteLedger,
    pub skipped: Vec<Skipped>,
    /// Entries left alone, and why.
    pub notes: Vec<String>,
    /// The file was changed.
    pub wrote: bool,
}

impl SiteReport {
    /// The fields managed for `recipe_id`.
    pub fn managed_for(&self, recipe_id: &str) -> Vec<&str> {
        self.ledger.entries.get(&recipe_id.to_lowercase()).map(|e| e.fields.keys().map(String::as_str).collect()).unwrap_or_default()
    }

    pub fn skipped_for<'a>(&'a self, recipe_id: &'a str) -> impl Iterator<Item = &'a Skipped> {
        self.skipped.iter().filter(move |s| s.recipe.eq_ignore_ascii_case(recipe_id))
    }

    pub fn summary(&self) -> String {
        let fields = self.ledger.field_count();
        let recipes = self.ledger.entries.len();
        if fields == 0 {
            return format!("The Studio has no fields in {}.", self.path.display());
        }
        format!(
            "The Studio keeps {fields} field{} for {recipes} recipe{} in {}.",
            if fields == 1 { "" } else { "s" },
            if recipes == 1 { "" } else { "s" },
            self.path.display()
        )
    }
}

/// What the settings ask to have written: lower-case recipe id to the recipe id
/// as listed and its fields. Only recipes in `recipes` are included, so a
/// deleted recipe's fields are taken out again.
pub fn wanted(studio: &StudioOverrides, recipes: &[RecipeEntry]) -> Result<BTreeMap<String, (String, Mapping)>> {
    let all = if studio.site_all_recipes {
        parse_fields(&studio.all_recipes).map_err(|e| anyhow::anyhow!("Your overrides for all recipes (Settings → Recipe overrides): {e}"))?.fields
    } else {
        Mapping::new()
    };
    // One per id; a development copy is the one Yardstick runs, so it counts.
    let mut ids: BTreeMap<String, (&str, bool)> = BTreeMap::new();
    for r in recipes {
        let dev = matches!(r.location, RecipeLocation::Development);
        let slot = ids.entry(r.id.to_lowercase()).or_insert((&r.id, dev));
        if dev && !slot.1 {
            *slot = (&r.id, true);
        }
    }
    let mut out = BTreeMap::new();
    for (lower, (id, dev)) in ids {
        let mut fields = if dev { all.clone() } else { Mapping::new() };
        if studio.site_recipes.contains(&lower) {
            let mine = parse_fields(studio.for_recipe(id).unwrap_or_default()).map_err(|e| anyhow::anyhow!("Your overrides for '{id}': {e}"))?;
            for (k, v) in mine.fields {
                if let Some(old) = find_ci(&fields, k.as_str().unwrap_or_default()) {
                    fields.remove(&old);
                }
                fields.insert(k, v);
            }
        }
        if !fields.is_empty() {
            out.insert(lower, (id.to_string(), fields));
        }
    }
    Ok(out)
}

fn find_ci(m: &Mapping, name: &str) -> Option<Value> {
    m.keys().find(|k| k.as_str().is_some_and(|s| s.eq_ignore_ascii_case(name))).cloned()
}

fn yaml_of(v: &Value) -> String {
    serde_yaml::to_string(v).unwrap_or_default()
}

fn value_of(text: &str) -> Option<Value> {
    serde_yaml::from_str(text).ok()
}

/// The site file and ledger after bringing them in step with `want`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub root: Mapping,
    pub ledger: SiteLedger,
    pub skipped: Vec<Skipped>,
    pub notes: Vec<String>,
}

/// Brings `root` (the site file's entries) in step with `want`, changing only
/// fields `ledger` says the Studio wrote. Pure, for testing.
pub fn plan(root: &Mapping, ledger: &SiteLedger, want: &BTreeMap<String, (String, Mapping)>) -> Plan {
    let mut out = Plan { root: root.clone(), ..Default::default() };
    let ids: BTreeSet<&String> = ledger.entries.keys().chain(want.keys()).collect();
    for lower in ids {
        let owned = ledger.entries.get(lower);
        let desired = want.get(lower);
        let key = find_ci(&out.root, lower);
        let entry = match key.as_ref().and_then(|k| out.root.get(k)) {
            None | Some(Value::Null) => None,
            Some(Value::Mapping(m)) => Some(m.clone()),
            Some(_) => {
                out.notes.push(format!("The site entry for '{lower}' is not a list of fields, so the Studio left it alone."));
                if let Some(o) = owned {
                    out.ledger.entries.insert(lower.clone(), o.clone());
                }
                continue;
            }
        };
        if entry.as_ref().is_some_and(|e| find_ci(e, "variantOf").is_some()) {
            out.notes.push(format!("The site file defines '{lower}' as a variant, so the Studio left it alone."));
            if let Some(o) = owned {
                out.ledger.entries.insert(lower.clone(), o.clone());
            }
            continue;
        }
        let existed = entry.is_some();
        let mut e = entry.unwrap_or_default();
        let empty = Mapping::new();
        let desired_fields = desired.map_or(&empty, |d| &d.1);
        let owned_value = |field: &str| owned.and_then(|o| o.fields.iter().find(|(f, _)| f.eq_ignore_ascii_case(field))).and_then(|(_, t)| value_of(t));
        let mut changed = false;

        // Fields the Studio wrote that are no longer wanted.
        if let Some(o) = owned {
            for (field, text) in &o.fields {
                if find_ci(desired_fields, field).is_some() {
                    continue;
                }
                if let Some(k) = find_ci(&e, field)
                    && value_of(text).as_ref() == e.get(&k)
                {
                    e.remove(&k);
                    changed = true;
                }
            }
        }

        let mut now_owned = BTreeMap::new();
        for (k, v) in desired_fields {
            let field = k.as_str().unwrap_or_default();
            match find_ci(&e, field) {
                None => {
                    e.insert(k.clone(), v.clone());
                    now_owned.insert(field.to_string(), yaml_of(v));
                    changed = true;
                }
                Some(existing) => {
                    let current = e.get(&existing).cloned().unwrap_or(Value::Null);
                    if owned_value(field).as_ref() == Some(&current) {
                        if current != *v || existing != *k {
                            if existing == *k {
                                e.insert(k.clone(), v.clone());
                            } else {
                                e.remove(&existing);
                                e.insert(k.clone(), v.clone());
                            }
                            changed = true;
                        }
                        now_owned.insert(field.to_string(), yaml_of(v));
                    } else if current != *v {
                        // The site's own value, or one edited since the Studio wrote it.
                        out.skipped.push(Skipped { recipe: desired.map_or_else(|| lower.clone(), |d| d.0.clone()), field: field.to_string(), site_value: short(&current) });
                    }
                }
            }
        }

        let created = owned.is_some_and(|o| o.created) || (!existed && !now_owned.is_empty());
        if changed {
            if e.is_empty() {
                if let Some(k) = &key {
                    out.root.remove(k);
                }
            } else {
                let k = key.clone().unwrap_or_else(|| Value::String(desired.map_or_else(|| lower.clone(), |d| d.0.clone())));
                out.root.insert(k, Value::Mapping(e));
            }
        }
        if !now_owned.is_empty() {
            let written_key = key
                .as_ref()
                .and_then(|k| k.as_str().map(str::to_string))
                .or_else(|| desired.map(|d| d.0.clone()))
                .unwrap_or_else(|| lower.clone());
            out.ledger.entries.insert(lower.clone(), LedgerEntry { key: written_key, created, fields: now_owned });
        }
    }
    out
}

/// The file's new text: `old` with the changed entries' blocks rewritten, the
/// removed ones taken out and new ones added at the end, so the rest keeps its
/// comments and layout. Falls back to writing the whole file when `old` has a
/// shape the block edit cannot follow.
pub fn rewrite(old: &str, old_root: &Mapping, new_root: &Mapping) -> String {
    let crlf = old.contains("\r\n");
    let lf = old.replace("\r\n", "\n");
    let text = edit_blocks(&lf, old_root, new_root)
        .filter(|t| serde_yaml::from_str::<Value>(t).ok().is_some_and(|v| v == Value::Mapping(new_root.clone()) || (new_root.is_empty() && v == Value::Null)))
        .unwrap_or_else(|| whole(new_root));
    if crlf { text.replace('\n', "\r\n") } else { text }
}

fn whole(root: &Mapping) -> String {
    if root.is_empty() { String::new() } else { serde_yaml::to_string(root).unwrap_or_default() }
}

fn block_of(key: &Value, value: &Value) -> String {
    let mut m = Mapping::new();
    m.insert(key.clone(), value.clone());
    serde_yaml::to_string(&m).unwrap_or_default()
}

fn edit_blocks(text: &str, old_root: &Mapping, new_root: &Mapping) -> Option<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let is_key = |l: &str| l.chars().next().is_some_and(|c| !matches!(c, ' ' | '\t' | '#' | '\r' | '\n'));
    let starts: Vec<usize> = (0..lines.len()).filter(|&i| is_key(lines[i])).collect();
    if starts.iter().any(|&i| lines[i].starts_with(['-', '{', '[', '.', '%', '!', '&', '*', '?', '|', '>'])) {
        return None;
    }
    let mut out = String::new();
    let header_end = starts.first().copied().unwrap_or(lines.len());
    out.extend(lines[..header_end].iter().copied());
    let mut seen = Vec::new();
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(lines.len());
        // The entry runs to its last indented line; blank lines and comments
        // at the margin after it belong between entries and are kept.
        let mut body_end = start + 1;
        for (i, line) in lines.iter().enumerate().take(end).skip(start + 1) {
            let t = line.trim();
            if !t.is_empty() && !line.starts_with('#') {
                body_end = i + 1;
            }
        }
        let body: String = lines[start..body_end].concat();
        let Ok(Value::Mapping(one)) = serde_yaml::from_str::<Value>(&body) else { return None };
        if one.len() != 1 {
            return None;
        }
        let (key, value) = one.into_iter().next()?;
        if old_root.get(&key) != Some(&value) {
            return None;
        }
        match new_root.get(&key) {
            None => {}
            Some(v) if *v == value => out.push_str(&body),
            Some(v) => out.push_str(&block_of(&key, v)),
        }
        out.extend(lines[body_end..end].iter().copied());
        seen.push(key);
    }
    if seen.len() != old_root.len() {
        return None;
    }
    for (k, v) in new_root {
        if !seen.contains(k) {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&block_of(k, v));
        }
    }
    Some(out)
}

/// The ledger's path for a site file.
pub fn ledger_path(site_file: &Path) -> PathBuf {
    site_file.with_file_name(LEDGER_FILE)
}

fn read_ledger(path: &Path) -> Result<SiteLedger> {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).with_context(|| format!("{} is not a ledger the Studio can read", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SiteLedger::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Why the Studio will not write to `ws`'s site file, if it will not.
pub fn refusal(ws: &Workspace) -> Option<String> {
    if let crate::workspace::WorkspaceKind::Production { .. } = ws.kind {
        return Some("This is a production folder, so the Studio does not write overrides into it.".into());
    }
    if ws.sync_shared_content {
        return Some(
            "syncSharedContent is on here, so Local\\recipeOverrides.yaml syncs both ways with the team's shared copy. The Studio does not write to it."
                .into(),
        );
    }
    None
}

/// Brings `ws`'s site file in step with the settings. Does nothing (and reads
/// nothing) when neither setting asks for anything and the Studio has never
/// written to the file.
pub fn sync(ws: &Workspace, studio: &StudioOverrides, recipes: &[RecipeEntry]) -> Result<SiteReport> {
    let path = crate::tenant::run::overrides_path(ws);
    let ledger_file = ledger_path(&path);
    let asked = studio.site_all_recipes || !studio.site_recipes.is_empty();
    if !asked && !ledger_file.exists() {
        return Ok(SiteReport { path, ..Default::default() });
    }
    let ledger = read_ledger(&ledger_file)?;
    if let Some(why) = refusal(ws) {
        if ledger.field_count() > 0 {
            bail!(
                "{why} It still holds {} field(s) the Studio wrote earlier; Yardstick may copy them to the shared file. The list is in {}.",
                ledger.field_count(),
                ledger_file.display()
            );
        }
        bail!("{why}");
    }
    let want = wanted(studio, recipes)?;
    let bytes = match std::fs::read(&path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let bom = bytes.as_deref().is_some_and(|b| b.starts_with(&[0xEF, 0xBB, 0xBF]));
    let text = match &bytes {
        Some(b) => String::from_utf8(b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(b).to_vec()).with_context(|| format!("{} is not UTF-8 text", path.display()))?,
        None => String::new(),
    };
    let root = crate::overrides::parse_entries(&text).map_err(|e| anyhow::anyhow!("{} was left as it is: {e}", path.display()))?;
    let planned = plan(&root, &ledger, &want);
    let mut report = SiteReport { path: path.clone(), ledger: planned.ledger.clone(), skipped: planned.skipped, notes: planned.notes, wrote: false };

    // The ledger first: if the file write below fails, the next sync still
    // knows which fields were the Studio's.
    if planned.ledger != ledger {
        if planned.ledger.entries.is_empty() {
            let _ = std::fs::remove_file(&ledger_file);
        } else {
            if let Some(parent) = ledger_file.parent() {
                std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
            }
            std::fs::write(&ledger_file, serde_json::to_string_pretty(&planned.ledger)?).with_context(|| format!("writing {}", ledger_file.display()))?;
        }
    }
    if planned.root != root {
        // The Studio only takes out its own fields, so a file left empty, with
        // no comments of anyone's, held only what it wrote.
        if planned.root.is_empty() && !text.lines().any(|l| l.trim_start().starts_with('#')) {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            report.wrote = true;
            return Ok(report);
        }
        let new_text = rewrite(&text, &root, &planned.root);
        let mut out = Vec::new();
        if bom {
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }
        out.extend_from_slice(new_text.as_bytes());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::write(&path, out).with_context(|| format!("writing {}", path.display()))?;
        report.wrote = true;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::RecipeMeta;

    fn map(yaml: &str) -> Mapping {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn recipe(id: &str, dev: bool) -> RecipeEntry {
        RecipeEntry {
            id: id.into(),
            path: PathBuf::from(format!("{id}.yaml")),
            location: if dev { RecipeLocation::Development } else { RecipeLocation::Shipped(None) },
            groups: vec![],
            meta: RecipeMeta::default(),
        }
    }

    fn studio(all: &str, site_all: bool, per: &[(&str, &str)], ticked: &[&str]) -> StudioOverrides {
        let mut s = StudioOverrides { all_recipes: all.into(), site_all_recipes: site_all, ..Default::default() };
        for (id, text) in per {
            s.set_recipe(id, text);
        }
        s.site_recipes = ticked.iter().map(|t| t.to_lowercase()).collect();
        s
    }

    #[test]
    fn wanted_covers_development_recipes_and_ticked_ones() {
        let recipes = [recipe("DevApp", true), recipe("Shipped", false), recipe("Other", false)];
        let s = studio("scopeTags: [Mine]\n", true, &[("shipped", "notes: hi\n"), ("other", "notes: no\n")], &["Shipped"]);
        let w = wanted(&s, &recipes).unwrap();
        assert_eq!(w.keys().collect::<Vec<_>>(), ["devapp", "shipped"]);
        assert_eq!(w["devapp"].0, "DevApp");
        assert_eq!(w["devapp"].1, map("scopeTags: [Mine]"));
        assert_eq!(w["shipped"].1, map("notes: hi"), "a shipped recipe does not get the all-recipes fields");

        let off = studio("scopeTags: [Mine]\n", false, &[], &[]);
        assert!(wanted(&off, &recipes).unwrap().is_empty());
        let broken = studio("scopeTags: [", true, &[], &[]);
        assert!(wanted(&broken, &recipes).unwrap_err().to_string().contains("all recipes"));
    }

    #[test]
    fn the_recipes_own_fields_win_over_all_recipes() {
        let s = studio("scopeTags: [Mine]\nnotes: all\n", true, &[("devapp", "scopeTags: [Special]\n")], &["devapp"]);
        let w = wanted(&s, &[recipe("DevApp", true)]).unwrap();
        assert_eq!(w["devapp"].1, map("scopeTags: [Special]\nnotes: all"));
    }

    fn want(entries: &[(&str, &str)]) -> BTreeMap<String, (String, Mapping)> {
        entries.iter().map(|(id, y)| (id.to_lowercase(), (id.to_string(), map(y)))).collect()
    }

    #[test]
    fn fields_are_added_kept_in_step_and_removed() {
        let site = map("Keep:\n  notes: theirs\n");
        let p = plan(&site, &SiteLedger::default(), &want(&[("NewApp", "scopeTags: [Mine]")]));
        assert_eq!(p.root, map("Keep:\n  notes: theirs\nNewApp:\n  scopeTags: [Mine]\n"));
        assert!(p.ledger.entries["newapp"].created);
        assert!(p.skipped.is_empty());

        // The setting changes: the value follows.
        let p2 = plan(&p.root, &p.ledger, &want(&[("NewApp", "scopeTags: [Other]")]));
        assert_eq!(p2.root, map("Keep:\n  notes: theirs\nNewApp:\n  scopeTags: [Other]\n"));

        // The recipe goes: the entry the Studio created goes with it.
        let p3 = plan(&p2.root, &p2.ledger, &BTreeMap::new());
        assert_eq!(p3.root, site);
        assert!(p3.ledger.entries.is_empty());
    }

    #[test]
    fn the_site_files_own_fields_are_never_changed() {
        let site = map("App:\n  scopeTags: [Site]\n  notes: theirs\n");
        let p = plan(&site, &SiteLedger::default(), &want(&[("App", "scopeTags: [Mine]\nowner: me")]));
        assert_eq!(p.root, map("App:\n  scopeTags: [Site]\n  notes: theirs\n  owner: me\n"));
        assert_eq!(p.skipped, vec![Skipped { recipe: "App".into(), field: "scopeTags".into(), site_value: "[\"Site\"]".into() }]);
        let entry = &p.ledger.entries["app"];
        assert!(!entry.created);
        assert_eq!(entry.fields.keys().collect::<Vec<_>>(), ["owner"]);

        // Untouched when the Studio stops: only its own field leaves, and the entry stays.
        let p2 = plan(&p.root, &p.ledger, &BTreeMap::new());
        assert_eq!(p2.root, site);

        // A field already holding the wanted value is fine, and not the Studio's.
        let p3 = plan(&site, &SiteLedger::default(), &want(&[("App", "notes: theirs")]));
        assert!(p3.skipped.is_empty());
        assert!(p3.ledger.entries.is_empty());
        assert_eq!(p3.root, site);
    }

    #[test]
    fn a_field_edited_by_hand_stops_being_the_studios() {
        let p = plan(&Mapping::new(), &SiteLedger::default(), &want(&[("App", "scopeTags: [Mine]")]));
        let mut edited = p.root.clone();
        edited.insert("App".into(), Value::Mapping(map("scopeTags: [Edited]")));
        let p2 = plan(&edited, &p.ledger, &want(&[("App", "scopeTags: [Newer]")]));
        assert_eq!(p2.root, edited, "the edit stands");
        assert_eq!(p2.skipped.len(), 1);
        assert!(p2.ledger.entries.is_empty());
        let p3 = plan(&edited, &p2.ledger, &BTreeMap::new());
        assert_eq!(p3.root, edited, "and is not removed when the Studio stops");

        // A field the Studio wrote and someone deleted is written again while still wanted.
        let p4 = plan(&Mapping::new(), &p.ledger, &want(&[("App", "scopeTags: [Mine]")]));
        assert_eq!(p4.root, p.root);
    }

    #[test]
    fn variants_and_odd_entries_are_left_alone() {
        let site = map("App:\n  variantOf: Base\nOdd: text\n");
        let p = plan(&site, &SiteLedger::default(), &want(&[("App", "scopeTags: [Mine]"), ("Odd", "scopeTags: [Mine]")]));
        assert_eq!(p.root, site);
        assert_eq!(p.notes.len(), 2);
    }

    #[test]
    fn keys_match_case_insensitively_and_keep_their_spelling() {
        let site = map("myapp:\n  notes: theirs\n");
        let p = plan(&site, &SiteLedger::default(), &want(&[("MyApp", "scopeTags: [Mine]")]));
        assert_eq!(p.root, map("myapp:\n  notes: theirs\n  scopeTags: [Mine]\n"));
        assert_eq!(p.ledger.entries["myapp"].key, "myapp");
    }

    #[test]
    fn rewriting_keeps_the_other_entries_text() {
        let old = "# Site overrides, by hand\r\n\r\nKeep:   # a note\r\n  scopeTags: [ Site ]   # why\r\n\r\n# about Change\r\nChange:\r\n  notes: x\r\nGone:\r\n  owner: me\r\n";
        let old_root = crate::overrides::parse_entries(old).unwrap();
        let mut new_root = old_root.clone();
        new_root.insert("Change".into(), Value::Mapping(map("notes: x\nscopeTags: [Mine]")));
        new_root.remove("Gone");
        new_root.insert("Added".into(), Value::Mapping(map("scopeTags: [Mine]")));
        let text = rewrite(old, &old_root, &new_root);
        assert!(text.starts_with("# Site overrides, by hand\r\n\r\nKeep:   # a note\r\n  scopeTags: [ Site ]   # why\r\n\r\n# about Change\r\nChange:\r\n"), "{text}");
        assert!(!text.contains("Gone"));
        assert!(text.contains("Added:"));
        assert!(!text.replace("\r\n", "").contains('\n'), "line endings stay CRLF");
        assert_eq!(serde_yaml::from_str::<Value>(&text).unwrap(), Value::Mapping(new_root));
    }

    #[test]
    fn rewriting_an_unusual_file_writes_it_whole() {
        let old = "{A: {notes: x}}\n";
        let old_root = crate::overrides::parse_entries(old).unwrap();
        let mut new_root = old_root.clone();
        new_root.insert("B".into(), Value::Mapping(map("notes: y")));
        let text = rewrite(old, &old_root, &new_root);
        assert_eq!(serde_yaml::from_str::<Value>(&text).unwrap(), Value::Mapping(new_root));
    }

    fn workspace(dir: &Path, prefs: &str) -> Workspace {
        std::fs::write(dir.join("Yardstick.Project.psd1"), "@{}\n").unwrap();
        std::fs::write(dir.join("Yardstick.ps1"), "").unwrap();
        std::fs::create_dir_all(dir.join("Local")).unwrap();
        std::fs::write(dir.join("Local").join("preferences.yaml"), prefs).unwrap();
        Workspace::open(dir, &[], &[]).unwrap()
    }

    #[test]
    fn sync_writes_the_file_and_ledger_and_cleans_up_after_itself() {
        let d = tempfile::tempdir().unwrap();
        let ws = workspace(d.path(), "developmentOnly: true\n");
        let site = d.path().join("Local").join("recipeOverrides.yaml");
        let recipes = [recipe("DevApp", true)];

        // Nothing asked and nothing written before: nothing happens.
        let r = sync(&ws, &StudioOverrides::default(), &recipes).unwrap();
        assert!(!r.wrote && !site.exists() && !ledger_path(&site).exists());

        let on = studio("scopeTags: [Mine]\n", true, &[], &[]);
        let r = sync(&ws, &on, &recipes).unwrap();
        assert!(r.wrote);
        assert_eq!(crate::overrides::parse_entries(&std::fs::read_to_string(&site).unwrap()).unwrap(), map("DevApp:\n  scopeTags: [Mine]\n"));
        assert_eq!(r.managed_for("devapp"), ["scopeTags"]);
        assert!(r.summary().contains("1 field for 1 recipe"), "{}", r.summary());
        assert!(!sync(&ws, &on, &recipes).unwrap().wrote, "already in step");

        // Turned off: the Studio's file and ledger go, as they held only its own entry.
        let r = sync(&ws, &StudioOverrides::default(), &recipes).unwrap();
        assert!(r.wrote);
        assert!(!site.exists() && !ledger_path(&site).exists());
    }

    #[test]
    fn sync_keeps_a_hand_written_file() {
        let d = tempfile::tempdir().unwrap();
        let ws = workspace(d.path(), "developmentOnly: true\n");
        let site = d.path().join("Local").join("recipeOverrides.yaml");
        let original = "\u{feff}# mine\nOther:\n  scopeTags: [Site]\n";
        std::fs::write(&site, original).unwrap();
        let on = studio("scopeTags: [Mine]\n", true, &[], &[]);
        sync(&ws, &on, &[recipe("DevApp", true)]).unwrap();
        let written = std::fs::read_to_string(&site).unwrap();
        assert!(written.starts_with("\u{feff}# mine\nOther:\n  scopeTags: [Site]\n"), "{written}");
        assert!(written.contains("DevApp"));
        sync(&ws, &StudioOverrides::default(), &[recipe("DevApp", true)]).unwrap();
        assert_eq!(std::fs::read_to_string(&site).unwrap(), original);
    }

    #[test]
    fn sync_refuses_shared_and_production_folders() {
        let d = tempfile::tempdir().unwrap();
        let ws = workspace(d.path(), "developmentOnly: true\nsyncSharedContent: true\n");
        let on = studio("scopeTags: [Mine]\n", true, &[], &[]);
        let err = sync(&ws, &on, &[recipe("DevApp", true)]).unwrap_err().to_string();
        assert!(err.contains("syncSharedContent"), "{err}");
        assert!(!d.path().join("Local").join("recipeOverrides.yaml").exists());
        // Nothing asked: no complaint.
        assert!(sync(&ws, &StudioOverrides::default(), &[]).is_ok());

        // A malformed site file is left alone.
        let d2 = tempfile::tempdir().unwrap();
        let ws2 = workspace(d2.path(), "developmentOnly: true\n");
        let site2 = d2.path().join("Local").join("recipeOverrides.yaml");
        std::fs::write(&site2, "- not: a mapping\n").unwrap();
        assert!(sync(&ws2, &on, &[recipe("DevApp", true)]).unwrap_err().to_string().contains("left as it is"));
        assert_eq!(std::fs::read_to_string(&site2).unwrap(), "- not: a mapping\n");
    }
}
