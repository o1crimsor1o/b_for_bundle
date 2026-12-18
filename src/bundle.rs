//! Bundles: several loose-file mods merged and packed into one shared BA2.
//!
//! A bundle is described by a [`Recipe`]: a name, the member mod folders in order, and the folder the archives go to. [`plan`]
//! works out which file each path comes from without writing anything, so the app can show what a build will do and which members
//! override which. [`build`] then packs the merged files into `<name> - Bundle.ba2` and, when there are DDS textures, a separate
//! `<name> - Bundle - Textures.ba2` (Fallout 76 keeps textures in DX10 archives and everything else in GNRL ones).
//!
//! Rules a change must keep:
//! - **Member order is load order.** A later member wins a path that an earlier one also has, matched without letter case and
//!   with either slash, as the game does. This is the same rule B for Brahmin's deploy uses.
//! - **Member folders are only read.** A member with a `Data` folder at its top is packed from inside that folder, so both
//!   `Rocks/Data/Meshes/...` and `Rocks/Meshes/...` layouts work.
//! - **Nothing is half-written.** Archives are built in a hidden staging folder inside the output folder and renamed into place
//!   only when both are complete. Archives they replace are set aside first and put back if anything fails, and the staging
//!   folder is removed either way.

use crate::ba2;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Longest bundle name accepted, in bytes. It keeps the archive names well inside every filesystem's limit.
pub const MAX_NAME_BYTES: usize = 100;

/// Operating-system metadata files that are never packed, compared without letter case. Explorer and Finder leave them in folders
/// that were browsed, and they mean nothing to the game.
const IGNORED_FILES: [&str; 3] = ["thumbs.db", "desktop.ini", ".ds_store"];

/// Device names Windows reserves in every folder, so they cannot be a file name there whatever the extension.
const RESERVED_WINDOWS_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4",
    "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// What to bundle and where: saved and opened as a small JSON file so a bundle can be rebuilt after a member changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipe {
    /// The bundle's name; the archive names are derived from it (see [`general_name`]).
    #[serde(default)]
    pub name: String,
    /// Member mod folders in load order: a later one wins a file an earlier one also has.
    #[serde(default)]
    pub members: Vec<PathBuf>,
    /// The folder the archives are written to; `None` until the user picks one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_dir: Option<PathBuf>,
}

impl Recipe {
    /// Reads a recipe saved by [`Recipe::save`].
    ///
    /// # Errors
    /// Returns an error when the file cannot be read or is not a recipe.
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("{} is not a bundle recipe", path.display()))
    }

    /// Writes the recipe as pretty JSON to `path`, through a temporary file beside it so a crash never leaves half a recipe.
    ///
    /// # Errors
    /// Returns an error when the file cannot be written or renamed into place; `path` is then left as it was.
    pub fn save(&self, path: &Path) -> Result<()> {
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        let file_name = path.file_name().context("the recipe path has no file name")?;
        let temp = path.with_file_name(format!(".{}.{}.tmp", file_name.to_string_lossy(), nanos()));
        fs::write(&temp, text).with_context(|| format!("writing {}", temp.display()))?;
        fs::rename(&temp, path).inspect_err(|_| { let _ = fs::remove_file(&temp); }).with_context(|| format!("saving {}", path.display()))
    }
}

/// Returns the file name of the bundle's general (GNRL) archive: `<name> - Bundle.ba2`.
pub fn general_name(name: &str) -> String { format!("{} - Bundle.ba2", name.trim()) }

/// Returns the file name of the bundle's texture (DX10) archive: `<name> - Bundle - Textures.ba2`.
pub fn texture_name(name: &str) -> String { format!("{} - Bundle - Textures.ba2", name.trim()) }

/// Checks a bundle name and returns it trimmed.
///
/// A name has to work as part of a file name on both Windows and Linux and inside the game's comma-separated INI archive lists.
///
/// # Errors
/// Returns an error when the name is empty, longer than [`MAX_NAME_BYTES`], starts with a dot, ends with a dot, contains a comma,
/// a control character or one of `/ \ : * ? " < > |`, or is a device name Windows reserves (such as `CON` or `LPT1`).
///
/// # Examples
/// ```
/// use b_for_bundle::bundle::check_name;
/// assert_eq!(check_name("  Scenery ").unwrap(), "Scenery");
/// assert!(check_name("a/b").is_err());
/// assert!(check_name("nul").is_err());
/// ```
pub fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    anyhow::ensure!(!name.is_empty(), "type a name for the bundle");
    anyhow::ensure!(name.len() <= MAX_NAME_BYTES, "a bundle name can be at most {MAX_NAME_BYTES} bytes long");
    anyhow::ensure!(!name.starts_with('.') && !name.ends_with('.'), "a bundle name cannot start or end with a dot");
    anyhow::ensure!(
        !name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | ',')),
        "a bundle name cannot contain commas or any of / \\ : * ? \" < > |"
    );
    anyhow::ensure!(!RESERVED_WINDOWS_NAMES.contains(&name.to_ascii_lowercase().as_str()), "{name} is a name Windows reserves; choose another");
    Ok(name.to_string())
}

/// One file the bundle will contain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedFile {
    /// Path inside the archive, relative to the member's root, as the winning member spells it.
    pub relative: PathBuf,
    /// The file on disk the bytes come from.
    pub source: PathBuf,
    /// Index into the recipe's members of the member it comes from.
    pub member: usize,
}

/// A path that more than one member provides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Override {
    /// Path inside the archive, with forward slashes, as the winning member spells it.
    pub path: String,
    /// Index of the member whose copy is packed (the last one that has the path).
    pub winner: usize,
    /// Indexes of the earlier members whose copies are left out, in member order.
    pub overridden: Vec<usize>,
}

/// What a build will pack, worked out by [`plan`] without writing anything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Every file the bundle will contain, sorted by folded path.
    pub files: Vec<PlannedFile>,
    /// Paths provided by more than one member, sorted by folded path.
    pub overrides: Vec<Override>,
}

impl Plan {
    /// Returns the number of DDS textures, which go into the texture archive.
    pub fn texture_count(&self) -> usize { self.files.iter().filter(|file| is_texture(&file.relative)).count() }
    /// Returns the number of other files, which go into the general archive.
    pub fn general_count(&self) -> usize { self.files.len() - self.texture_count() }
}

/// What a finished [`build`] produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Built {
    /// The archives written, general first. Each one replaced any earlier archive of the same name.
    pub archives: Vec<PathBuf>,
    /// Entries in the general archive.
    pub general_count: usize,
    /// Entries in the texture archive.
    pub texture_count: usize,
    /// How many members went in.
    pub members: usize,
    /// How many paths more than one member provided.
    pub overrides: usize,
}

impl Built {
    /// Returns one line for the status bar, such as `Built Scenery - Bundle.ba2: 12 file(s) from 3 mod(s), 2 overridden`.
    pub fn summary(&self) -> String {
        let names: Vec<String> = self.archives.iter().map(|path| path.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
        format!(
            "Built {}: {} file(s) from {} mod(s), {} overridden",
            names.join(" and "),
            self.general_count + self.texture_count,
            self.members,
            self.overrides
        )
    }
}

/// Works out which file every path of the bundle comes from, without writing anything.
///
/// Members are taken in order and a later member's file replaces an earlier one's at the same path (compared without letter case
/// and with either slash). A member with a `Data` folder at its top (any letter case) is read from inside it. Operating-system
/// metadata files such as `Thumbs.db` are skipped.
///
/// # Errors
/// Returns an error when there are no members, a member is not a folder, the same folder is listed twice, one member is inside
/// another, a member contains a symbolic link or two paths that differ only in letter case, or the members have no files at all.
pub fn plan(members: &[PathBuf]) -> Result<Plan> {
    anyhow::ensure!(!members.is_empty(), "add at least one mod folder to the bundle");
    let canonical = canonical_members(members)?;
    // folded path -> (file, earlier members that also had it)
    let mut chosen: BTreeMap<String, (PlannedFile, Vec<usize>)> = BTreeMap::new();
    for (index, member) in canonical.iter().enumerate() {
        let root = member_root(member)?;
        let mut own: BTreeMap<String, PathBuf> = BTreeMap::new();
        for item in walkdir::WalkDir::new(&root).follow_links(false) {
            let item = item.with_context(|| format!("reading {}", root.display()))?;
            anyhow::ensure!(!item.file_type().is_symlink(), "{} contains a symbolic link: {}", members[index].display(), item.path().display());
            if !item.file_type().is_file() || is_ignored(item.path()) { continue; }
            let relative = item.path().strip_prefix(&root)?.to_path_buf();
            let key = fold_path(&relative);
            if let Some(other) = own.insert(key.clone(), relative.clone()) {
                anyhow::bail!("{} has two files that differ only in letter case: {} and {}", members[index].display(), other.display(), relative.display());
            }
            let file = PlannedFile { relative, source: item.path().to_path_buf(), member: index };
            match chosen.get_mut(&key) {
                Some((winner, overridden)) => { overridden.push(winner.member); *winner = file; }
                None => { chosen.insert(key, (file, Vec::new())); }
            }
        }
    }
    anyhow::ensure!(!chosen.is_empty(), "the bundle's mod folders have no files");
    let mut plan = Plan::default();
    for (file, overridden) in chosen.into_values() {
        if !overridden.is_empty() {
            plan.overrides.push(Override { path: file.relative.to_string_lossy().replace('\\', "/"), winner: file.member, overridden });
        }
        plan.files.push(file);
    }
    Ok(plan)
}

/// Packs the recipe's members into the bundle's archives in its output folder.
///
/// The merge follows [`plan`]. With `replace` unset, an archive of the same name already in the output folder stops the build.
/// With it set, both of the bundle's archive names are replaced, so a texture archive left over from an earlier build that had
/// textures is removed when this one has none.
///
/// # Errors
/// Returns an error when the name is invalid (see [`check_name`]), there is no output folder or it is not an absolute path, the
/// output folder is inside a member, [`plan`] fails, an archive exists and `replace` is unset, or packing or renaming fails. On any
/// error the output folder is left as it was.
pub fn build(recipe: &Recipe, replace: bool) -> Result<Built> {
    let name = check_name(&recipe.name)?;
    let output = recipe.output_dir.as_deref().context("choose the folder the bundle goes to")?;
    anyhow::ensure!(output.is_absolute(), "give the output folder as a full path");
    let plan = plan(&recipe.members)?;
    fs::create_dir_all(output).with_context(|| format!("creating {}", output.display()))?;
    let output = output.canonicalize()?;
    for member in canonical_members(&recipe.members)? {
        // The staging folder would otherwise sit inside a member and be packed into its own bundle on the next build.
        anyhow::ensure!(!output.starts_with(&member), "the output folder cannot be inside the mod folder {}", member.display());
    }
    let targets = [output.join(general_name(&name)), output.join(texture_name(&name))];
    if !replace {
        for target in &targets {
            anyhow::ensure!(!target.exists(), "{} already exists; tick Replace to build over it", target.display());
        }
    }
    let staging = output.join(format!(".b-for-bundle-{}", nanos()));
    fs::create_dir(&staging).with_context(|| format!("creating {}", staging.display()))?;
    let outcome = build_in(&plan, &targets, &staging);
    let _ = fs::remove_dir_all(&staging);
    let (general_count, texture_count, archives) = outcome?;
    Ok(Built { archives, general_count, texture_count, members: recipe.members.len(), overrides: plan.overrides.len() })
}

/// Merges, packs and swaps in the archives for [`build`], using `staging` for every intermediate file. `targets` holds the general
/// and texture archive paths, in that order. Returns the entry counts and the archives written.
///
/// # Errors
/// Returns an error when copying, packing or renaming fails; archives that were set aside are then put back.
fn build_in(plan: &Plan, targets: &[PathBuf; 2], staging: &Path) -> Result<(usize, usize, Vec<PathBuf>)> {
    let merged = staging.join("merged");
    for file in &plan.files {
        let target = merged.join(&file.relative);
        if let Some(parent) = target.parent() { fs::create_dir_all(parent)?; }
        // A hard link costs no space; members on another drive than the output folder are copied instead.
        if fs::hard_link(&file.source, &target).is_err() {
            fs::copy(&file.source, &target).with_context(|| format!("copying {}", file.source.display()))?;
        }
    }
    let built = staging.join("built");
    fs::create_dir(&built)?;
    let wanted = [plan.general_count() > 0, plan.texture_count() > 0];
    let staged: Vec<Option<PathBuf>> = targets.iter().zip(wanted).map(|(target, wanted)| wanted.then(|| built.join(target.file_name().unwrap_or_default()))).collect();
    let (general_count, texture_count) = ba2::pack(&merged, staged[0].as_deref(), staged[1].as_deref())?;

    // Set the previous archives aside until the new ones are in place, so a failure can put them back.
    let old = staging.join("old");
    fs::create_dir(&old)?;
    let mut set_aside: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut placed: Vec<PathBuf> = Vec::new();
    let swap = (|| -> Result<()> {
        for target in targets {
            if target.exists() {
                let aside = old.join(target.file_name().unwrap_or_default());
                fs::rename(target, &aside).with_context(|| format!("moving {} aside", target.display()))?;
                set_aside.push((target.clone(), aside));
            }
        }
        for (target, staged) in targets.iter().zip(&staged) {
            let Some(staged) = staged else { continue };
            fs::rename(staged, target).with_context(|| format!("moving {} into place", target.display()))?;
            placed.push(target.clone());
        }
        Ok(())
    })();
    if let Err(error) = swap {
        for path in &placed { let _ = fs::remove_file(path); }
        for (path, aside) in &set_aside { let _ = fs::rename(aside, path); }
        return Err(error);
    }
    Ok((general_count, texture_count, placed))
}

/// Canonicalizes the member folders and checks that each is a folder, listed once, and not inside another member.
///
/// # Errors
/// Returns an error naming the first member that breaks one of those rules.
fn canonical_members(members: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut canonical: Vec<PathBuf> = Vec::with_capacity(members.len());
    for member in members {
        anyhow::ensure!(member.is_dir(), "{} is not a folder", member.display());
        let path = member.canonicalize().with_context(|| format!("reading {}", member.display()))?;
        for earlier in &canonical {
            anyhow::ensure!(*earlier != path, "{} is in the bundle twice", member.display());
            anyhow::ensure!(!path.starts_with(earlier) && !earlier.starts_with(&path), "{} and {} are inside one another; add only one of them", earlier.display(), path.display());
        }
        canonical.push(path);
    }
    Ok(canonical)
}

/// Returns the folder a member's files are packed from: its top-level `Data` folder (any letter case) if it has one, else itself.
///
/// # Errors
/// Returns an error when the member folder cannot be read.
fn member_root(member: &Path) -> Result<PathBuf> {
    for entry in fs::read_dir(member).with_context(|| format!("reading {}", member.display()))? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().eq_ignore_ascii_case("data") && entry.file_type()?.is_dir() { return Ok(entry.path()); }
    }
    Ok(member.to_path_buf())
}

/// Returns true for operating-system metadata files that are never packed (see [`IGNORED_FILES`]).
fn is_ignored(path: &Path) -> bool {
    path.file_name().is_some_and(|name| IGNORED_FILES.contains(&name.to_string_lossy().to_ascii_lowercase().as_str()))
}

/// Returns true for DDS textures, which Fallout 76 keeps in DX10 archives.
fn is_texture(path: &Path) -> bool { path.extension().is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("dds")) }

/// Returns the key two archive paths are compared by: lowercase, with forward slashes.
fn fold_path(path: &Path) -> String { path.to_string_lossy().replace('\\', "/").to_lowercase() }

/// Returns nanoseconds since the Unix epoch, used to give staging and temporary files names no other run picks.
fn nanos() -> u128 { SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_nanos()).unwrap_or_default() }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{tiny_dds, TempDir};

    /// Writes a member folder `name` with the given files under `dir/mods` and returns its path.
    fn member(dir: &TempDir, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        for (relative, contents) in files { dir.write(&format!("mods/{name}/{relative}"), contents); }
        dir.path().join("mods").join(name)
    }
    /// Returns a recipe named `name` for `members` that writes into `dir/out`.
    fn recipe(dir: &TempDir, name: &str, members: Vec<PathBuf>) -> Recipe { Recipe { name: name.into(), members, output_dir: Some(dir.path().join("out")) } }
    /// Returns an archive's entry names, lowercase with forward slashes, sorted.
    fn entries(path: &Path) -> Vec<String> {
        let (_, list) = ba2::list(path).unwrap();
        let mut list: Vec<String> = list.into_iter().map(|name| name.replace('\\', "/").to_lowercase()).collect();
        list.sort();
        list
    }
    /// Returns the names in a folder, sorted.
    fn names_in(path: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(path).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// A later member wins a path an earlier one has, regardless of letter case, and the plan records the override.
    #[test]
    fn later_members_win_shared_paths_and_the_archive_holds_their_copy() {
        let dir = TempDir::new("merge");
        let rocks = member(&dir, "Rocks", &[("Meshes/rock.nif", b"old rock"), ("Meshes/pebble.nif", b"pebble")]);
        let fixes = member(&dir, "Fixes", &[("meshes/ROCK.nif", b"fixed rock")]);
        let plan = plan(&[rocks.clone(), fixes.clone()]).unwrap();
        assert_eq!(plan.files.len(), 2);
        assert_eq!(plan.overrides, [Override { path: "meshes/ROCK.nif".into(), winner: 1, overridden: vec![0] }]);
        let built = build(&recipe(&dir, "Scenery", vec![rocks, fixes]), false).unwrap();
        assert_eq!(built.summary(), "Built Scenery - Bundle.ba2: 2 file(s) from 2 mod(s), 1 overridden");
        let archive = dir.path().join("out/Scenery - Bundle.ba2");
        assert_eq!(built.archives, [archive.canonicalize().unwrap()]);
        assert_eq!(entries(&archive), ["meshes/pebble.nif", "meshes/rock.nif"]);
        let check = dir.path().join("check");
        ba2::extract(&archive, &check).unwrap();
        assert_eq!(fs::read(check.join("meshes/rock.nif")).unwrap(), b"fixed rock");
        assert_eq!(names_in(&dir.path().join("out")), ["Scenery - Bundle.ba2"], "no staging folder is left behind");
    }

    /// A member's top-level Data folder is its root, so both common mod layouts pack to the same archive paths.
    #[test]
    fn a_data_folder_at_the_top_of_a_member_is_its_root() {
        let dir = TempDir::new("data-root");
        let nested = member(&dir, "Nested", &[("data/Interface/a.swf", b"a"), ("readme.txt", b"not packed")]);
        let flat = member(&dir, "Flat", &[("Interface/b.swf", b"b")]);
        build(&recipe(&dir, "Ui", vec![nested, flat]), false).unwrap();
        assert_eq!(entries(&dir.path().join("out/Ui - Bundle.ba2")), ["interface/a.swf", "interface/b.swf"]);
    }

    /// DDS textures go into their own DX10 archive, and a texture-only bundle writes no general archive.
    #[test]
    fn textures_get_their_own_archive() {
        let dir = TempDir::new("textures");
        let mixed = member(&dir, "Mixed", &[("Meshes/a.nif", b"a"), ("Textures/a.dds", &tiny_dds(1))]);
        let built = build(&recipe(&dir, "Pack", vec![mixed]), false).unwrap();
        assert_eq!((built.general_count, built.texture_count, built.archives.len()), (1, 1, 2));
        assert_eq!(entries(&dir.path().join("out/Pack - Bundle - Textures.ba2")), ["textures/a.dds"]);

        let only = member(&dir, "Only", &[("Textures/b.DDS", &tiny_dds(2))]);
        let built = build(&recipe(&dir, "Tex", vec![only]), false).unwrap();
        assert_eq!(built.archives, [dir.path().join("out/Tex - Bundle - Textures.ba2").canonicalize().unwrap()]);
        assert!(!dir.path().join("out/Tex - Bundle.ba2").exists());
    }

    /// An existing archive stops a build unless Replace is set; replacing also removes a texture archive the new build no longer makes.
    #[test]
    fn existing_archives_are_kept_unless_replace_is_set() {
        let dir = TempDir::new("replace");
        let a = member(&dir, "A", &[("Meshes/a.nif", b"a"), ("Textures/a.dds", &tiny_dds(1))]);
        build(&recipe(&dir, "Pack", vec![a.clone()]), false).unwrap();
        let error = build(&recipe(&dir, "Pack", vec![a.clone()]), false).unwrap_err().to_string();
        assert!(error.contains("already exists; tick Replace"), "{error}");
        fs::remove_file(a.join("Textures/a.dds")).unwrap();
        let built = build(&recipe(&dir, "Pack", vec![a]), true).unwrap();
        assert_eq!(built.texture_count, 0);
        assert_eq!(names_in(&dir.path().join("out")), ["Pack - Bundle.ba2"], "the stale texture archive went with the old build");
    }

    /// A build that fails while packing leaves the previous archive untouched and removes its staging folder.
    #[cfg(unix)]
    #[test]
    fn a_failed_rebuild_keeps_the_previous_archive() {
        let dir = TempDir::new("rebuild-fail");
        let a = member(&dir, "A", &[("Meshes/a.nif", b"a")]);
        build(&recipe(&dir, "Pack", vec![a.clone()]), false).unwrap();
        let archive = dir.path().join("out/Pack - Bundle.ba2");
        let first = fs::read(&archive).unwrap();
        std::os::unix::fs::symlink(a.join("Meshes/a.nif"), a.join("Meshes/link.nif")).unwrap();
        assert!(build(&recipe(&dir, "Pack", vec![a]), true).unwrap_err().to_string().contains("symbolic link"));
        assert_eq!(fs::read(&archive).unwrap(), first);
        assert_eq!(names_in(&dir.path().join("out")), ["Pack - Bundle.ba2"]);
    }

    /// Two files in one member that differ only in letter case are ambiguous on Windows and in the game, so planning stops.
    #[cfg(target_os = "linux")]
    #[test]
    fn case_twins_inside_one_member_are_refused() {
        let dir = TempDir::new("case-twins");
        let a = member(&dir, "A", &[("Meshes/a.nif", b"1"), ("meshes/A.nif", b"2")]);
        assert!(plan(&[a]).unwrap_err().to_string().contains("differ only in letter case"));
    }

    /// Members must be distinct, non-nested folders with files, and metadata files are skipped.
    #[test]
    fn members_are_checked_before_anything_is_written() {
        let dir = TempDir::new("members");
        let a = member(&dir, "A", &[("Meshes/a.nif", b"a"), ("Meshes/Thumbs.db", b"x"), ("desktop.ini", b"x")]);
        assert_eq!(plan(std::slice::from_ref(&a)).unwrap().files.len(), 1, "metadata files are not packed");
        assert!(plan(&[]).unwrap_err().to_string().contains("at least one"));
        assert!(plan(&[a.clone(), a.clone()]).unwrap_err().to_string().contains("twice"));
        assert!(plan(&[a.clone(), a.join("Meshes")]).unwrap_err().to_string().contains("inside one another"));
        assert!(plan(&[dir.path().join("missing")]).unwrap_err().to_string().contains("is not a folder"));
        let empty = dir.path().join("mods/Empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(plan(&[empty]).unwrap_err().to_string().contains("no files"));
    }

    /// The output folder may not sit inside a member, or the next build would pack its own staging folder.
    #[test]
    fn the_output_folder_cannot_be_inside_a_member() {
        let dir = TempDir::new("output-inside");
        let a = member(&dir, "A", &[("Meshes/a.nif", b"a")]);
        let mut inside = recipe(&dir, "Pack", vec![a.clone()]);
        inside.output_dir = Some(a.join("out"));
        assert!(build(&inside, false).unwrap_err().to_string().contains("cannot be inside the mod folder"));
        let mut relative = recipe(&dir, "Pack", vec![a]);
        relative.output_dir = Some(PathBuf::from("out"));
        assert!(build(&relative, false).unwrap_err().to_string().contains("full path"));
    }

    /// Bundle names must be usable as file names on Windows and Linux and inside an INI archive list.
    #[test]
    fn names_are_checked_for_both_platforms() {
        assert_eq!(check_name(" Scenery ").unwrap(), "Scenery");
        for bad in ["", "  ", ".hidden", "trailing.", "a,b", "a:b", "a?b", "a|b", "a\u{7}b", "COM1", "Lpt9"] {
            assert!(check_name(bad).is_err(), "{bad:?} was accepted");
        }
        assert!(check_name(&"x".repeat(MAX_NAME_BYTES + 1)).is_err());
        assert_eq!((general_name(" A "), texture_name("A")), ("A - Bundle.ba2".to_string(), "A - Bundle - Textures.ba2".to_string()));
    }

    /// A recipe survives a save and load, and loading something else says what went wrong.
    #[test]
    fn recipes_round_trip_through_json() {
        let dir = TempDir::new("recipe");
        let saved = Recipe { name: "Scenery".into(), members: vec![PathBuf::from("/mods/A"), PathBuf::from("/mods/B")], output_dir: Some(PathBuf::from("/out")) };
        let path = dir.path().join("scenery.json");
        saved.save(&path).unwrap();
        assert_eq!(Recipe::load(&path).unwrap(), saved);
        assert_eq!(names_in(dir.path()), ["scenery.json"], "no temporary file is left");
        let other = dir.write("other.json", b"[1, 2]");
        assert!(Recipe::load(&other).unwrap_err().to_string().contains("is not a bundle recipe"));
    }
}
