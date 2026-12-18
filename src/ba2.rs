//! Writes Fallout 76 BA2 archives from loose files.
//!
//! [`pack`] came from B for Brahmin's `src/ba2.rs` (same author, MIT). The manager keeps its own copy, along with the code that
//! reads archives, so port packing fixes between the two by hand. This app never reads an archive: the reading helpers in
//! `reading` exist only for tests, which use them to check what was written.

use anyhow::{Context, Result};
use btdx::{Dx10Writer, GnrlWriter};
use std::{collections::HashSet, fs, path::{Component, Path}};

/// Largest single file packed, in bytes (512 MiB).
pub(crate) const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
/// Largest total input one [`pack`] call holds in memory, in bytes (1 GiB).
pub(crate) const MAX_PACK_BYTES: u64 = 1024 * 1024 * 1024;
/// Most files one [`pack`] call takes.
pub(crate) const MAX_ENTRIES: usize = 100_000;
/// Top folders whose files are stored uncompressed, as every file in them is in the game's own archives.
const STORED_FOLDERS: [&str; 8] = ["interface", "programs", "sound", "music", "strings", "scripts", "misc", "shadersfx"];
/// Extensions stored uncompressed in any folder: sound, voice, lip sync, menus and string tables.
const STORED_EXTENSIONS: [&str; 8] = ["xwm", "wav", "fuz", "lip", "swf", "strings", "dlstrings", "ilstrings"];

/// Returns whether a file goes into the general archive uncompressed. `archive_name` is its path with forward slashes.
///
/// Fallout 76's own archives decide this: sound, interface, strings, scripts and misc files are uncompressed there, while meshes,
/// materials, animations and textures are compressed. Fallout 76 Quick Configuration documents the same settings for sound, menus
/// and strings: <https://github.com/FelisDiligens/Fallout76-QuickConfiguration/blob/master/Docs/Fundamentals.md#types-of-assets>.
/// Each file records its own packed size, so one archive can hold both kinds.
fn is_stored(archive_name: &str) -> bool {
    let name = archive_name.to_lowercase();
    name.split_once('/').is_some_and(|(folder, _)| STORED_FOLDERS.contains(&folder))
        || name.rsplit_once('.').is_some_and(|(_, ext)| STORED_EXTENSIONS.contains(&ext))
}

/// Packs the loose files under `source` into the requested general and texture archives and returns their entry counts in that
/// order. Files the game's own archives keep uncompressed, such as sound and interface files, are
/// stored that way; the rest are compressed.
///
/// Outputs are written in sequence. Use staging paths if both archives must be published together.
///
/// # Errors
/// Returns an error when the source has no files or none of a requested kind, contains a symbolic link, an unusable path or paths
/// that differ only in letter case, exceeds a size limit, holds a DDS file that cannot be packed, or cannot be read or written.
pub fn pack(source: &Path, general_output: Option<&Path>, texture_output: Option<&Path>) -> Result<(usize, usize)> {
    let mut general = GnrlWriter::new();
    let mut textures = Dx10Writer::new();
    let mut general_count = 0;
    let mut texture_count = 0;
    let mut total_size = 0_u64;
    let mut seen = HashSet::new();
    let mut count = 0_usize;
    for result in walkdir::WalkDir::new(source).follow_links(false) {
        let entry = result?;
        if entry.file_type().is_symlink() { anyhow::bail!("source contains a symbolic link: {}", entry.path().display()); }
        if !entry.file_type().is_file() { continue; }
        let relative = entry.path().strip_prefix(source)?;
        let archive_name = relative.to_string_lossy().replace('\\', "/");
        validate(Path::new(&archive_name))?;
        anyhow::ensure!(seen.insert(archive_name.to_lowercase()), "source contains paths that collide on a case-insensitive filesystem: {archive_name}");
        count += 1;
        anyhow::ensure!(count <= MAX_ENTRIES, "BA2 build source contains too many files");
        let source_size = entry.metadata()?.len();
        anyhow::ensure!(source_size <= MAX_ENTRY_BYTES, "BA2 source file is larger than 512 MiB: {}", relative.display());
        total_size = total_size.checked_add(source_size).context("BA2 source size overflow")?;
        anyhow::ensure!(total_size <= MAX_PACK_BYTES, "BA2 build input exceeds the 1 GiB in-memory safety limit");
        let bytes = fs::read(entry.path()).with_context(|| format!("reading {}", entry.path().display()))?;
        anyhow::ensure!(bytes.len() as u64 == source_size, "source file changed while packing: {}", relative.display());
        if entry.path().extension().is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("dds")) {
            textures.add_texture(&archive_name, bytes).with_context(|| format!("adding DDS texture {}", relative.display()))?;
            texture_count += 1;
        } else {
            let added = if is_stored(&archive_name) { general.add_file_stored(&archive_name, bytes) } else { general.add_file(&archive_name, bytes) };
            added.with_context(|| format!("adding {}", relative.display()))?;
            general_count += 1;
        }
    }
    anyhow::ensure!(general_count + texture_count > 0, "source folder contains no files");
    if let Some(output) = general_output {
        anyhow::ensure!(general_count > 0, "no general files to pack");
        fs::write(output, general.to_vec().context("building GNRL BA2")?)?;
    }
    if let Some(output) = texture_output {
        anyhow::ensure!(texture_count > 0, "no DDS textures to pack");
        fs::write(output, textures.to_vec().context("building DX10 BA2")?)?;
    }
    Ok((general_count, texture_count))
}

/// Checks that an entry path is non-empty, relative, has no `..` or root parts and no drive separator.
///
/// # Errors
/// Returns an error describing the first rule the path breaks.
pub(crate) fn validate(path: &Path) -> Result<()> {
    anyhow::ensure!(!path.as_os_str().is_empty(), "empty BA2 entry path");
    anyhow::ensure!(path.components().all(|c| matches!(c, Component::Normal(_))), "unsafe BA2 path: {}", path.display());
    anyhow::ensure!(!path.components().any(|c| c.as_os_str().to_string_lossy().contains(':')), "BA2 path contains a drive separator: {}", path.display());
    Ok(())
}

/// Reads archives back so tests can check them. It trusts its input, so it is not for archives from anywhere else.
#[cfg(test)]
pub(crate) mod reading {
    use btdx::{Archive, Entries};
    use std::{collections::BTreeMap, fs, path::Path};

    /// One entry of an archive a test wrote.
    #[derive(Debug, PartialEq, Eq)]
    pub struct Entry {
        /// The unpacked bytes; a texture comes back as a complete DDS file.
        pub bytes: Vec<u8>,
        /// Whether the archive holds the data uncompressed.
        pub stored: bool,
    }

    /// Returns an archive's entries by path, lowercase with forward slashes. Panics on anything but a readable archive.
    pub fn entries(path: &Path) -> BTreeMap<String, Entry> {
        let data = fs::read(path).unwrap();
        let archive = Archive::read(&data).unwrap();
        let key = |name: &Option<String>| name.as_deref().unwrap().replace('\\', "/").to_lowercase();
        match archive.entries() {
            Entries::General(list) => list.iter().map(|entry| (key(&entry.path), Entry { bytes: archive.extract(entry).unwrap(), stored: entry.packed_size == 0 })).collect(),
            Entries::Texture(list) => list.iter().map(|entry| (key(&entry.path), Entry { bytes: archive.extract_texture(entry).unwrap(), stored: entry.chunks.iter().all(|chunk| chunk.packed_size == 0) })).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{reading::entries, *};
    use crate::test_util::{tiny_dds, TempDir};

    /// A general archive keeps every file and byte, including an empty file.
    #[test]
    fn a_general_archive_keeps_every_file() {
        let dir = TempDir::new("ba2-gnrl");
        dir.write("src/Meshes/menu.txt", b"hello");
        dir.write("src/Sound/fx/boom.bin", &[0u8, 1, 2, 3, 255]);
        dir.write("src/Strings/empty.txt", b"");
        let archive = dir.path().join("out.ba2");
        assert_eq!(pack(&dir.path().join("src"), Some(&archive), None).unwrap(), (3, 0));
        let packed: Vec<(String, Vec<u8>)> = entries(&archive).into_iter().map(|(name, entry)| (name, entry.bytes)).collect();
        assert_eq!(packed, [("meshes/menu.txt".into(), b"hello".to_vec()), ("sound/fx/boom.bin".into(), vec![0u8, 1, 2, 3, 255]), ("strings/empty.txt".into(), vec![])]);
    }

    /// Files are compressed or stored as in the game's own archives, by top folder or extension and whatever their letter case.
    #[test]
    fn files_are_compressed_as_in_the_games_own_archives() {
        let dir = TempDir::new("ba2-stored");
        let data = [7u8; 5000];
        for name in ["Sound/fx/a.XWM", "Sound/fx/b.wav", "Sound/Voice/c.fuz", "Sound/Voice/c.lip", "Interface/d.swf", "Programs/e.xml", "Music/f.bin", "Strings/g_en.DLSTRINGS", "Scripts/h.pex", "Misc/i.json",
            "ShadersFX/j.fxp", "Extra/k.swf", "Meshes/l.nif", "Meshes/interface/m.hkx", "Materials/n.bgsm", "loose.txt"] {
            dir.write(&format!("src/{name}"), &data);
        }
        let archive = dir.path().join("out.ba2");
        pack(&dir.path().join("src"), Some(&archive), None).unwrap();
        let packed = entries(&archive);
        assert!(packed.values().all(|entry| entry.bytes == data));
        let compressed: Vec<&str> = packed.iter().filter(|(_, entry)| !entry.stored).map(|(name, _)| name.as_str()).collect();
        assert_eq!(compressed, ["loose.txt", "materials/n.bgsm", "meshes/interface/m.hkx", "meshes/l.nif"]);
    }

    /// Textures and general files in one folder go to their own archives, and a texture comes back as a DDS file.
    #[test]
    fn textures_and_general_files_are_packed_apart() {
        let dir = TempDir::new("ba2-dx10");
        dir.write("src/Textures/a.DDS", &tiny_dds(0));
        dir.write("src/Interface/x.txt", b"x");
        let (general, textures) = (dir.path().join("g.ba2"), dir.path().join("t.ba2"));
        assert_eq!(pack(&dir.path().join("src"), Some(&general), Some(&textures)).unwrap(), (1, 1));
        assert_eq!(entries(&general).into_keys().collect::<Vec<_>>(), ["interface/x.txt"]);
        let packed = entries(&textures);
        assert_eq!(packed.keys().collect::<Vec<_>>(), ["textures/a.dds"]);
        assert_eq!(&packed["textures/a.dds"].bytes[..4], b"DDS ");
    }

    /// Packing refuses an empty source and an archive kind with no files.
    #[test]
    fn pack_rejects_empty_sources_and_missing_kinds() {
        let dir = TempDir::new("ba2-pack-errors");
        fs::create_dir_all(dir.path().join("empty")).unwrap();
        assert!(pack(&dir.path().join("empty"), Some(&dir.path().join("o.ba2")), None).unwrap_err().to_string().contains("no files"));
        dir.write("gen/x.txt", b"x");
        let err = pack(&dir.path().join("gen"), None, Some(&dir.path().join("t.ba2"))).unwrap_err();
        assert!(err.to_string().contains("no DDS textures"), "{err}");
    }

    /// Paths that differ only in letter case are refused. Linux only, because a Windows folder cannot hold both.
    #[cfg(target_os = "linux")]
    #[test]
    fn pack_rejects_case_collisions() {
        let dir = TempDir::new("ba2-collide");
        dir.write("collide/Dir/A.txt", b"1");
        dir.write("collide/dir/a.txt", b"2");
        let err = pack(&dir.path().join("collide"), Some(&dir.path().join("c.ba2")), None).unwrap_err();
        assert!(err.to_string().contains("collide"), "{err}");
        assert!(!dir.path().join("c.ba2").exists(), "nothing is written when validation fails");
    }

    /// Packing never follows a symbolic link out of the source folder. Unix only, because Windows needs a privilege to make links.
    #[cfg(unix)]
    #[test]
    fn pack_refuses_symlinks() {
        let dir = TempDir::new("ba2-symlink");
        dir.write("src/real.txt", b"x");
        std::os::unix::fs::symlink("/etc/hostname", dir.path().join("src/link.txt")).unwrap();
        assert!(pack(&dir.path().join("src"), Some(&dir.path().join("o.ba2")), None).unwrap_err().to_string().contains("symbolic link"));
    }

    /// Entry paths with traversal, roots or drive letters are refused.
    #[test]
    fn validate_rejects_traversal_absolute_and_drive_paths() {
        assert!(validate(Path::new("Meshes/Armor/a.nif")).is_ok());
        for bad in ["", "../x", "a/../b", "/etc/passwd", "C:/Windows/x", "dir/C:/x", "./x"] {
            assert!(validate(Path::new(bad)).is_err(), "{bad:?} must be rejected");
        }
    }
}
