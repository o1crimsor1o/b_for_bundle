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
//!   only when both are complete. Archives they replace are set aside first and put back if anything fails. The staging folder is
//!   removed either way, unless it holds a set-aside archive that could not be put back.
//! - **Problems show before a build.** [`plan`] makes every check that needs only names and sizes, so the window reports them early.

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

/// Extensions of plugins and archives. They are packed like any other file, but the game only loads them loose in its `Data` folder.
const LOOSE_ONLY_EXTENSIONS: [&str; 4] = ["ba2", "esm", "esp", "esl"];

/// What to bundle and where: saved and opened as a small JSON file so a bundle can be rebuilt after a member changes.
///
/// A recipe must have a name and members, and unknown fields are refused. Otherwise almost any JSON file would open as an empty
/// recipe, and saving it would overwrite that file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    /// The bundle's name; the archive names are derived from it (see [`general_name`]).
    pub name: String,
    /// Member mod folders in load order: a later one wins a file an earlier one also has.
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
    /// Size in bytes when the plan was made.
    pub size: u64,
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
    /// Planned plugins and archives, with forward slashes, that the game will not load from inside a bundle.
    pub loose_only: Vec<String>,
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
/// another, a member contains a symbolic link, two `Data` folders or two paths that differ only in letter case, the members have no
/// files at all, one has a file where another has a folder, or the files have a name or size that cannot be packed.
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
            let file = PlannedFile { relative, source: item.path().to_path_buf(), member: index, size: item.metadata()?.len() };
            match chosen.get_mut(&key) {
                Some((winner, overridden)) => { overridden.push(winner.member); *winner = file; }
                None => { chosen.insert(key, (file, Vec::new())); }
            }
        }
    }
    anyhow::ensure!(!chosen.is_empty(), "the bundle's mod folders have no files");
    check_files_and_folders(&chosen, members)?;
    let mut plan = Plan::default();
    for (file, overridden) in chosen.into_values() {
        let path = file.relative.to_string_lossy().replace('\\', "/");
        ba2::validate(Path::new(&path))?;
        if is_loose_only(&file.relative) { plan.loose_only.push(path.clone()); }
        if !overridden.is_empty() { plan.overrides.push(Override { path, winner: file.member, overridden }); }
        plan.files.push(file);
    }
    check_limits(&plan.files)?;
    Ok(plan)
}

/// Checks that no planned file has the same path as a folder other planned files are in. `chosen` is [`plan`]'s result so far, by
/// folded path.
///
/// # Errors
/// Returns an error naming the path and both members.
fn check_files_and_folders(chosen: &BTreeMap<String, (PlannedFile, Vec<usize>)>, members: &[PathBuf]) -> Result<()> {
    for (key, (file, _)) in chosen {
        for (at, _) in key.match_indices('/') {
            let Some((blocker, _)) = chosen.get(&key[..at]) else { continue };
            anyhow::bail!("{} is a file in {} but a folder in {}", blocker.relative.display(), members[blocker.member].display(), members[file.member].display());
        }
    }
    Ok(())
}

/// Checks the planned files against the packing limits, so a bundle that is too big is refused before anything is copied.
///
/// # Errors
/// Returns an error when there are too many files, one is too big, or all of them together are.
fn check_limits(files: &[PlannedFile]) -> Result<()> {
    anyhow::ensure!(files.len() <= ba2::MAX_ENTRIES, "the bundle has {} files; one build can hold up to {}", files.len(), ba2::MAX_ENTRIES);
    for file in files {
        anyhow::ensure!(file.size <= ba2::MAX_ENTRY_BYTES, "{} is larger than 512 MiB, the most one file can be", file.source.display());
    }
    let total: u64 = files.iter().map(|file| file.size).sum();
    anyhow::ensure!(total <= ba2::MAX_PACK_BYTES, "the bundle's files add up to {} MiB; one build can hold up to 1024 MiB", total.div_ceil(1024 * 1024));
    Ok(())
}

/// Packs the recipe's members into the bundle's archives in its output folder.
///
/// The merge follows [`plan`]. With `replace` unset, an archive of the same name already in the output folder stops the build.
/// With it set, both of the bundle's archive names are replaced, so a texture archive left over from an earlier build that had
/// textures is removed when this one has none.
///
/// # Errors
/// Returns an error when the name is invalid (see [`check_name`]), there is no output folder or it is not an absolute path, the
/// output folder is inside a member, [`plan`] fails, an archive exists and `replace` is unset, or packing or renaming fails. On
/// any error the archives in the output folder are left as they were. If even putting a set-aside archive back fails, the error
/// says where it was kept.
pub fn build(recipe: &Recipe, replace: bool) -> Result<Built> {
    let name = check_name(&recipe.name)?;
    let output = recipe.output_dir.as_deref().context("choose the folder the bundle goes to")?;
    anyhow::ensure!(output.is_absolute(), "give the output folder as a full path");
    let plan = plan(&recipe.members)?;
    // Checked before the folder is made, since making it inside a member would already change the member.
    let existing = output.ancestors().find_map(|folder| folder.canonicalize().ok()).context("the output folder's drive does not exist")?;
    ensure_outside_members(&existing, &recipe.members)?;
    fs::create_dir_all(output).with_context(|| format!("creating {}", output.display()))?;
    let output = output.canonicalize()?;
    // Checked again because a path with `..` in it can end up somewhere else once its folders exist.
    ensure_outside_members(&output, &recipe.members)?;
    let targets = [output.join(general_name(&name)), output.join(texture_name(&name))];
    if !replace {
        for target in &targets {
            ensure_absent(target)?;
        }
    }
    let mut staging = Staging::new(&output)?;
    let (general_count, texture_count, archives) = build_in(&plan, &targets, &mut staging, replace)?;
    Ok(Built { archives, general_count, texture_count, members: recipe.members.len(), overrides: plan.overrides.len() })
}

/// Checks that nothing is at `target` yet, for a build that may not replace archives.
///
/// # Errors
/// Returns an error that points to Replace when something is there.
fn ensure_absent(target: &Path) -> Result<()> {
    anyhow::ensure!(!target.exists(), "{} already exists; tick Replace to build over it", target.display());
    Ok(())
}

/// Checks that the canonical path `output` is not inside a member. The staging folder would otherwise be packed into its own bundle
/// on the next build.
///
/// # Errors
/// Returns an error naming the member it is inside.
fn ensure_outside_members(output: &Path, members: &[PathBuf]) -> Result<()> {
    for member in canonical_members(members)? {
        anyhow::ensure!(!output.starts_with(&member), "the output folder cannot be inside the mod folder {}", member.display());
    }
    Ok(())
}

/// A build's hidden staging folder, removed on drop so an error or a panic does not leave it behind.
struct Staging {
    /// The folder.
    path: PathBuf,
    /// Set when the folder holds the only copy of an earlier archive, so it must not be removed.
    keep: bool,
}

impl Staging {
    /// Creates a staging folder with a name of its own inside `output`.
    ///
    /// # Errors
    /// Returns an error when the folder cannot be created.
    fn new(output: &Path) -> Result<Self> {
        let path = output.join(format!(".b-for-bundle-{}", nanos()));
        fs::create_dir(&path).with_context(|| format!("creating {}", path.display()))?;
        Ok(Self { path, keep: false })
    }
}

impl Drop for Staging {
    /// Removes the folder unless it must be kept.
    fn drop(&mut self) { if !self.keep { let _ = fs::remove_dir_all(&self.path); } }
}

/// Merges, packs and swaps in the archives for [`build`], using `staging` for every intermediate file. `targets` holds the general
/// and texture archive paths, in that order. Returns the entry counts and the archives written.
///
/// # Errors
/// Returns an error when copying or packing fails, or for the reasons [`swap_in`] gives.
fn build_in(plan: &Plan, targets: &[PathBuf; 2], staging: &mut Staging, replace: bool) -> Result<(usize, usize, Vec<PathBuf>)> {
    let merged = staging.path.join("merged");
    for file in &plan.files {
        let target = merged.join(&file.relative);
        if let Some(parent) = target.parent() { fs::create_dir_all(parent)?; }
        // A hard link costs no space; members on another drive than the output folder are copied instead.
        if fs::hard_link(&file.source, &target).is_err() {
            fs::copy(&file.source, &target).with_context(|| format!("copying {}", file.source.display()))?;
        }
    }
    let built = staging.path.join("built");
    fs::create_dir(&built)?;
    let wanted = [plan.general_count() > 0, plan.texture_count() > 0];
    let staged: Vec<Option<PathBuf>> = targets.iter().zip(wanted).map(|(target, wanted)| wanted.then(|| built.join(target.file_name().unwrap_or_default()))).collect();
    let (general_count, texture_count) = ba2::pack(&merged, staged[0].as_deref(), staged[1].as_deref())?;
    let placed = swap_in(targets, &staged, staging, replace)?;
    Ok((general_count, texture_count, placed))
}

/// Moves the finished archives in `staged` to their `targets` and returns the ones placed. A `None` in `staged` means the build makes
/// no archive of that kind; an earlier one is then only removed. Earlier archives wait in the staging folder until the new ones are in
/// place, and are put back if that fails.
///
/// # Errors
/// Returns an error when a target is a folder, a target exists and `replace` is unset, or a rename fails. If an earlier archive cannot
/// be put back, the staging folder is kept and the error says where the archive is.
fn swap_in(targets: &[PathBuf; 2], staged: &[Option<PathBuf>], staging: &mut Staging, replace: bool) -> Result<Vec<PathBuf>> {
    for target in targets {
        // Checked again here, because another program can create the file while the archives are being packed.
        if !replace { ensure_absent(target)?; }
        anyhow::ensure!(!target.is_dir(), "{} is a folder; move it away or choose another bundle name", target.display());
    }
    let old = staging.path.join("old");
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
        for (target, staged) in targets.iter().zip(staged) {
            let Some(staged) = staged else { continue };
            fs::rename(staged, target).with_context(|| format!("moving {} into place", target.display()))?;
            placed.push(target.clone());
        }
        Ok(())
    })();
    if let Err(error) = swap {
        for path in &placed { let _ = fs::remove_file(path); }
        return Err(match put_back(&set_aside) {
            lost if lost.is_empty() => error,
            lost => {
                staging.keep = true;
                let kept: Vec<String> = lost.iter().map(|path| path.display().to_string()).collect();
                error.context(format!("could not put the previous archive back; it is kept at {}", kept.join(" and ")))
            }
        });
    }
    Ok(placed)
}

/// Moves set-aside archives back, given as pairs of the original path and where the archive is now. Tries all of them and returns the
/// current paths of those that could not be moved.
fn put_back(set_aside: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    set_aside.iter().filter(|(path, aside)| fs::rename(aside, path).is_err()).map(|(_, aside)| aside.clone()).collect()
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
/// Returns an error when the member folder cannot be read or has two `Data` folders that differ only in letter case, since only one
/// of them could be packed.
fn member_root(member: &Path) -> Result<PathBuf> {
    let mut root: Option<PathBuf> = None;
    for entry in fs::read_dir(member).with_context(|| format!("reading {}", member.display()))? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().eq_ignore_ascii_case("data") && entry.file_type()?.is_dir() {
            if let Some(other) = root.replace(entry.path()) {
                anyhow::bail!("{} has two Data folders that differ only in letter case: {} and {}", member.display(), other.display(), entry.path().display());
            }
        }
    }
    Ok(root.unwrap_or_else(|| member.to_path_buf()))
}

/// Returns true for operating-system metadata files that are never packed (see [`IGNORED_FILES`]).
fn is_ignored(path: &Path) -> bool {
    path.file_name().is_some_and(|name| IGNORED_FILES.contains(&name.to_string_lossy().to_ascii_lowercase().as_str()))
}

/// Returns true for DDS textures, which Fallout 76 keeps in DX10 archives.
fn is_texture(path: &Path) -> bool { path.extension().is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("dds")) }

/// Returns true for plugins and archives, which the game does not load from inside a bundle (see [`LOOSE_ONLY_EXTENSIONS`]).
fn is_loose_only(path: &Path) -> bool { path.extension().is_some_and(|ext| LOOSE_ONLY_EXTENSIONS.contains(&ext.to_string_lossy().to_ascii_lowercase().as_str())) }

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
    fn entries(path: &Path) -> Vec<String> { ba2::reading::entries(path).into_keys().collect() }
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
        assert_eq!(ba2::reading::entries(&archive)["meshes/rock.nif"].bytes, b"fixed rock");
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
        assert!(!a.join("out").exists(), "the refused output folder is not created in the member");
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

    /// Regression: another program's JSON opened as an empty recipe, and saving then overwrote that file.
    #[test]
    fn other_json_objects_are_not_recipes() {
        let dir = TempDir::new("foreign-json");
        for (name, text) in [("package.json", r#"{"name": "app", "version": "1"}"#), ("extra.json", r#"{"name": "app", "members": [], "version": "1"}"#), ("empty.json", "{}")] {
            let path = dir.write(name, text.as_bytes());
            assert!(Recipe::load(&path).unwrap_err().to_string().contains("is not a bundle recipe"), "{name} was accepted");
        }
    }

    /// Regression: with both `Data` and `data`, one was packed and the other silently left out. Linux only, because a Windows folder
    /// cannot hold both.
    #[cfg(target_os = "linux")]
    #[test]
    fn two_data_folders_in_one_member_are_refused() {
        let dir = TempDir::new("two-data");
        let a = member(&dir, "A", &[("Data/Meshes/a.nif", b"a"), ("data/Meshes/b.nif", b"b")]);
        assert!(plan(&[a]).unwrap_err().to_string().contains("two Data folders"));
    }

    /// A file where another member has a folder is reported by the plan, with both members, in either order.
    #[test]
    fn a_file_where_another_member_has_a_folder_is_refused() {
        let dir = TempDir::new("file-folder");
        let a = member(&dir, "A", &[("Meshes/X", b"a")]);
        let b = member(&dir, "B", &[("meshes/x/b.nif", b"b"), ("Meshes/x-ray.nif", b"c")]);
        for members in [[a.clone(), b.clone()], [b, a]] {
            let error = plan(&members).unwrap_err().to_string();
            assert!(error.contains("is a file in") && error.contains("but a folder in"), "{error}");
        }
    }

    /// The plan applies the packing limits to files, totals and counts, so nothing is copied for a bundle that cannot be built.
    #[test]
    fn the_plan_applies_the_packing_limits() {
        let file = |size| PlannedFile { relative: "a".into(), source: "a".into(), member: 0, size };
        assert!(check_limits(&[file(ba2::MAX_ENTRY_BYTES), file(ba2::MAX_PACK_BYTES - ba2::MAX_ENTRY_BYTES)]).is_ok());
        assert!(check_limits(&[file(ba2::MAX_ENTRY_BYTES + 1)]).unwrap_err().to_string().contains("512 MiB"));
        assert!(check_limits(&[file(ba2::MAX_ENTRY_BYTES), file(ba2::MAX_ENTRY_BYTES), file(1)]).unwrap_err().to_string().contains("1025 MiB"));
        assert!(check_limits(&vec![file(0); ba2::MAX_ENTRIES + 1]).unwrap_err().to_string().contains("100001 files"));
        let dir = TempDir::new("limits");
        let a = member(&dir, "A", &[("Meshes/a.nif", b"abc")]);
        assert_eq!(plan(&[a]).unwrap().files[0].size, 3);
    }

    /// Plugins and archives inside a member are listed, because the game does not load them from a bundle.
    #[test]
    fn plugins_and_archives_are_listed_as_loose_only() {
        let dir = TempDir::new("loose-only");
        let a = member(&dir, "A", &[("Foo - Main.BA2", b"x"), ("Foo.esm", b"x"), ("Meshes/a.nif", b"a")]);
        assert_eq!(plan(&[a]).unwrap().loose_only, ["Foo - Main.BA2", "Foo.esm"]);
    }

    /// Regression: Replace deleted a folder that has the archive's name.
    #[test]
    fn replace_never_removes_a_folder() {
        let dir = TempDir::new("folder-target");
        let a = member(&dir, "A", &[("Meshes/a.nif", b"a")]);
        let kept = dir.write("out/Pack - Bundle.ba2/keep.txt", b"keep");
        assert!(build(&recipe(&dir, "Pack", vec![a]), true).unwrap_err().to_string().contains("is a folder"));
        assert!(kept.is_file());
        assert_eq!(names_in(&dir.path().join("out")), ["Pack - Bundle.ba2"]);
    }

    /// A swap that fails halfway puts the earlier archives back, and one without Replace leaves a file that appeared meanwhile alone.
    #[test]
    fn a_failed_swap_restores_the_earlier_archives() {
        let dir = TempDir::new("swap");
        let targets = [dir.write("out/a.ba2", b"old a"), dir.write("out/b.ba2", b"old b")];
        let mut staging = Staging::new(&dir.path().join("out")).unwrap();
        let staged = [Some(dir.write("new/a.ba2", b"new a")), Some(dir.path().join("new/missing.ba2"))];
        assert!(swap_in(&targets, &staged, &mut staging, false).unwrap_err().to_string().contains("already exists"));
        assert!(swap_in(&targets, &staged, &mut staging, true).unwrap_err().to_string().contains("into place"));
        assert_eq!((fs::read(&targets[0]).unwrap(), fs::read(&targets[1]).unwrap()), (b"old a".to_vec(), b"old b".to_vec()));
        drop(staging);
        assert_eq!(names_in(&dir.path().join("out")), ["a.ba2", "b.ba2"]);
    }

    /// Regression: an earlier archive that could not be put back was deleted with the staging folder.
    #[test]
    fn an_archive_that_cannot_be_put_back_is_kept() {
        let dir = TempDir::new("put-back");
        let aside = dir.write("old/a.ba2", b"old");
        dir.write("blocked/file", b"x");
        let lost = put_back(&[(dir.path().join("blocked"), aside.clone())]);
        assert_eq!(lost, std::slice::from_ref(&aside), "a folder in the way stops the rename");
        assert_eq!(fs::read(&aside).unwrap(), b"old");
        let mut staging = Staging::new(dir.path()).unwrap();
        staging.keep = true;
        let path = staging.path.clone();
        drop(staging);
        assert!(path.is_dir(), "a kept staging folder survives");
    }
}
