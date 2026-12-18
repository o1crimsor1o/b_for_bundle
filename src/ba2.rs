//! List, read, extract, and build Fallout 76 BA2 archives.
//!
//! Copied from B for Brahmin's `src/ba2.rs` (same author, MIT) so this app does not depend on the manager's crate. Keep fixes in
//! step by hand while both copies exist. Browsing uses an index, while extraction and packing apply separate size limits. The
//! bundler packs with [`pack`] and checks its inputs with [`source_kinds`]; [`list`] and [`extract`] let tests and the app read the
//! result back.

use anyhow::{Context, Result};
use btdx::{Archive, Entries, Dx10Writer, GnrlWriter};
use std::{collections::HashSet, fs, io::Write, path::{Component, Path, PathBuf}};

/// Largest archive read into memory whole, in bytes (4 GiB).
const MAX_ARCHIVE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Largest single entry read, extracted or packed, in bytes (512 MiB).
const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
/// Largest total expanded size one extraction may write, in bytes (4 GiB).
const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Largest total input one [`pack`] call holds in memory, in bytes (1 GiB).
const MAX_PACK_BYTES: u64 = 1024 * 1024 * 1024;
/// Most entries an archive may have for extraction or packing.
const MAX_ENTRIES: usize = 100_000;
/// DDS magic + header + DX10 extension that `extract_texture` prepends to the chunk data.
const DDS_HEADER_BYTES: u64 = 148;

/// Reads a whole archive into memory after checking it is within [`MAX_ARCHIVE_BYTES`].
///
/// # Errors
/// Returns an error when the file cannot be read or is too large.
fn read_archive(path: &Path) -> Result<Vec<u8>> {
    // BA2 parsing is zero-copy over the source buffer. Bound input before allocation.
    let size = fs::metadata(path)?.len();
    anyhow::ensure!(size <= MAX_ARCHIVE_BYTES, "BA2 is larger than the 4 GiB in-memory safety limit");
    Ok(fs::read(path)?)
}

/// The archive's kind (`GNRL` or `DX10`) and entry names. Only the header, record table and name table are read (see [`index`]), so
/// this is quick even for the game's largest archives, and archives with more entries than [`extract`] handles can still be listed.
pub fn list(path: &Path) -> Result<(String, Vec<String>)> {
    let index = index(path)?;
    Ok((if index.is_general() { "GNRL" } else { "DX10" }.into(), index.names().to_vec()))
}

/// Read one entry of an archive. `name` is matched without letter case and with either slash. A texture (DX10) entry comes back as a
/// complete DDS file. Only the entry's own data is read (see [`index`]), so this is quick even for the game's 4 GiB archives.
pub fn read_entry(path: &Path, name: &str) -> Result<Vec<u8>> {
    let index = index(path)?;
    let record = index.find(name).with_context(|| format!("{name} is not in {}", path.display()))?;
    index.read(path, record).with_context(|| format!("extracting {name}"))
}

/// Where one entry's data lives.
#[derive(Clone, Debug)]
enum Record {
    /// A general (GNRL) file stored as one block.
    General {
        /// Byte offset of the stored data in the archive.
        offset: u64,
        /// Compressed size in bytes; 0 means the data is stored uncompressed.
        packed: u32,
        /// Size in bytes after decompression.
        unpacked: u32,
    },
    /// A texture (DX10) stored as mip chunks, rebuilt into a DDS file when read.
    Texture {
        /// Width in pixels.
        width: u16,
        /// Height in pixels.
        height: u16,
        /// Number of mip levels.
        mips: u8,
        /// DXGI format code.
        format: u8,
        /// Texture flags; bit 0 marks a cube map.
        flags: u8,
        /// Tile layout; 8 is the PC layout, anything else is a console layout this reader refuses.
        tile_mode: u8,
        /// Each chunk's offset, compressed size (0 = uncompressed) and decompressed size, in mip order.
        chunks: Vec<(u64, u32, u32)>,
    },
}

/// An archive's names and records, read without its data: the header, the record table and the name table.
#[derive(Debug)]
pub struct Index {
    /// Whether the archive is GNRL (general files) rather than DX10 (textures).
    general: bool,
    /// Whether compressed data is LZ4 (BA2 version 3) rather than zlib.
    lz4: bool,
    /// Entry names as stored, in record order.
    names: Vec<String>,
    /// Where each entry's data lives, parallel to `names`.
    records: Vec<Record>,
    /// Position of each entry by its [`entry_key`].
    by_key: std::collections::HashMap<String, usize>,
}

/// Returns the key entry names are looked up by: lowercase, with forward slashes.
fn entry_key(name: &str) -> String { name.replace('\\', "/").to_lowercase() }

impl Index {
    /// The entry names as stored.
    pub fn names(&self) -> &[String] { &self.names }
    /// Whether the archive stores general files (`GNRL`). Otherwise it stores textures (`DX10`).
    pub fn is_general(&self) -> bool { self.general }
    /// Check for an entry by name, ignoring case and slash direction.
    pub fn contains(&self, name: &str) -> bool { self.by_key.contains_key(&entry_key(name)) }
    /// Returns the record of the entry named `name`, ignoring case and slash direction.
    fn find(&self, name: &str) -> Option<&Record> { self.by_key.get(&entry_key(name)).map(|at| &self.records[*at]) }

    /// Reads and decompresses one record's data from the archive at `path`; a texture comes back as a complete DDS file.
    ///
    /// # Errors
    /// Returns an error when the data is too large, cut short, damaged, or a texture uses a console tile layout.
    fn read(&self, path: &Path, record: &Record) -> Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = fs::File::open(path)?;
        let mut chunk = |offset: u64, packed: u32, unpacked: u32| -> Result<Vec<u8>> {
            anyhow::ensure!(u64::from(unpacked) <= MAX_ENTRY_BYTES && u64::from(packed) <= MAX_ENTRY_BYTES, "the entry is too big to read");
            file.seek(SeekFrom::Start(offset))?;
            let mut stored = vec![0u8; if packed == 0 { unpacked } else { packed } as usize];
            file.read_exact(&mut stored).context("the entry runs past the end of the archive")?;
            if packed == 0 { return Ok(stored); }
            let out = if self.lz4 {
                let mut out = vec![0u8; unpacked as usize];
                let written = lz4_flex::block::decompress_into(&stored, &mut out).map_err(|_| anyhow::anyhow!("the entry's LZ4 data is damaged"))?;
                out.truncate(written);
                out
            } else {
                let mut out = Vec::with_capacity(unpacked as usize);
                flate2::read::ZlibDecoder::new(&stored[..]).take(u64::from(unpacked) + 1).read_to_end(&mut out).context("the entry's zlib data is damaged")?;
                out
            };
            anyhow::ensure!(out.len() == unpacked as usize, "the entry decompressed to the wrong size");
            Ok(out)
        };
        match record {
            Record::General { offset, packed, unpacked } => chunk(*offset, *packed, *unpacked),
            Record::Texture { width, height, mips, format, flags, tile_mode, chunks } => {
                anyhow::ensure!(*tile_mode == 8, "the texture uses a console tile layout");
                anyhow::ensure!(*width > 0 && *height > 0 && !chunks.is_empty(), "the texture record is empty");
                let total: u64 = chunks.iter().map(|(_, _, unpacked)| u64::from(*unpacked)).sum();
                anyhow::ensure!(total + DDS_HEADER_BYTES <= MAX_ENTRY_BYTES, "the texture is too big to read");
                let mut out = dds_header(u32::from(*width), u32::from(*height), u32::from(*mips), u32::from(*format), flags & 1 != 0);
                for (offset, packed, unpacked) in chunks { out.extend(chunk(*offset, *packed, *unpacked)?); }
                Ok(out)
            }
        }
    }
}

/// A DDS header with the DX10 extension for a texture stored in a DX10 archive (the layout DDS readers expect).
fn dds_header(width: u32, height: u32, mips: u32, dxgi: u32, cubemap: bool) -> Vec<u8> {
    let mut out = vec![0u8; DDS_HEADER_BYTES as usize];
    let mut put = |at: usize, value: u32| out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    put(0, 0x2053_4444); put(4, 124); put(8, 0x1 | 0x2 | 0x4 | 0x1000 | 0x2_0000); put(12, height); put(16, width); put(28, mips.max(1));
    put(76, 32); put(80, 0x4); put(84, 0x3031_5844); put(108, 0x1000 | if mips > 1 { 0x40_0008 } else { 0 }); put(112, if cubemap { 0xfe00 } else { 0 });
    put(128, dxgi); put(132, 3); put(136, if cubemap { 0x4 } else { 0 }); put(140, 1);
    out
}

/// The archive's [`Index`], cached for as long as the file's size and modification time stay the same.
pub fn index(path: &Path) -> Result<std::sync::Arc<Index>> {
    use std::{collections::HashMap, sync::{Arc, Mutex, OnceLock}, time::SystemTime};
    // Size and time alone cannot tell a rewritten archive from the old one when both fall in one timestamp tick (a repack that keeps
    // the size does), so the inode and change time are part of the key: a repack is renamed into place as a new file.
    type Stamp = (u64, Option<SystemTime>, u64, i64, i64);
    type Cache = Mutex<HashMap<PathBuf, (Stamp, Arc<Index>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let meta = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    #[cfg(unix)] let (inode, changed, changed_ns) = { use std::os::unix::fs::MetadataExt; (meta.ino(), meta.ctime(), meta.ctime_nsec()) };
    #[cfg(not(unix))] let (inode, changed, changed_ns) = (0, 0, 0);
    let stamp: Stamp = (meta.len(), meta.modified().ok(), inode, changed, changed_ns);
    if let Some((_, index)) = CACHE.get_or_init(Default::default).lock().ok().and_then(|cache| cache.get(path).filter(|(known, _)| *known == stamp).cloned()) { return Ok(index); }
    let index = Arc::new(read_index(path, meta.len()).with_context(|| format!("{} is an invalid or unsupported BA2 archive", path.display()))?);
    if let Ok(mut cache) = CACHE.get_or_init(Default::default).lock() { cache.insert(path.to_path_buf(), (stamp, index.clone())); }
    Ok(index)
}

/// Reads an archive's header, record table and name table, but none of its data. `size` is the file's length in bytes.
///
/// # Errors
/// Returns an error when the file is not a BA2 archive of a supported version or its tables are cut short.
fn read_index(path: &Path, size: u64) -> Result<Index> {
    use std::io::{BufReader, Read, Seek, SeekFrom};
    let mut file = BufReader::new(fs::File::open(path)?);
    let mut head = [0u8; 36];
    let got = file.read(&mut head)?;
    anyhow::ensure!(got >= 24 && &head[..4] == b"BTDX", "bad header");
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let version = u32_at(&head, 4);
    let (header_size, lz4) = match version { 1 | 7 | 8 => (24, false), 2 => (32, false), 3 => (36, u32_at(&head, 32) == 3), other => anyhow::bail!("BA2 version {other} is not supported") };
    let general = match &head[8..12] { b"GNRL" => true, b"DX10" => false, _ => anyhow::bail!("unknown archive type") };
    let count = u32_at(&head, 12) as usize;
    anyhow::ensure!(count <= 1_000_000, "implausible entry count");
    let names_at = u64::from_le_bytes(head[16..24].try_into()?);
    file.seek(SeekFrom::Start(header_size))?;
    let mut records = Vec::with_capacity(count);
    let mut buf = [0u8; 36];
    for _ in 0..count {
        if general {
            file.read_exact(&mut buf)?;
            records.push(Record::General { offset: u64::from_le_bytes(buf[16..24].try_into()?), packed: u32_at(&buf, 24), unpacked: u32_at(&buf, 28) });
        } else {
            file.read_exact(&mut buf[..24])?;
            let chunk_count = usize::from(buf[13]);
            let (height, width) = (u16::from_le_bytes([buf[16], buf[17]]), u16::from_le_bytes([buf[18], buf[19]]));
            let (mips, format, flags, tile_mode) = (buf[20], buf[21], buf[22], buf[23]);
            let mut chunks = Vec::with_capacity(chunk_count);
            for _ in 0..chunk_count {
                let mut c = [0u8; 24];
                file.read_exact(&mut c)?;
                chunks.push((u64::from_le_bytes(c[..8].try_into()?), u32_at(&c, 8), u32_at(&c, 12)));
            }
            records.push(Record::Texture { width, height, mips, format, flags, tile_mode, chunks });
        }
    }
    anyhow::ensure!(names_at > 0 && names_at <= size, "the archive has no name table");
    file.seek(SeekFrom::Start(names_at))?;
    let mut table = Vec::new();
    file.read_to_end(&mut table)?;
    let (mut names, mut at) = (Vec::with_capacity(count), 0usize);
    for _ in 0..count {
        let length = usize::from(u16::from_le_bytes([*table.get(at).context("name table cut short")?, *table.get(at + 1).context("name table cut short")?]));
        names.push(String::from_utf8_lossy(table.get(at + 2..at + 2 + length).context("name table cut short")?).into_owned());
        at += 2 + length;
    }
    let by_key = names.iter().enumerate().map(|(at, name)| (entry_key(name), at)).collect();
    Ok(Index { general, lz4, names, records, by_key })
}

/// Extract into a staging directory with the default size limits. Return the archive kind and file count.
pub fn extract(path: &Path, target: &Path) -> Result<(String, usize)> { extract_with_limits(path, target, &ExtractLimits::default()) }

/// Extract with caller-supplied limits on decompressed data.
/// Extraction writes entries in sequence, so callers should discard the staging directory on error.
pub fn extract_with_limits(path: &Path, target: &Path, limits: &ExtractLimits) -> Result<(String, usize)> {
    let bytes = read_archive(path)?;
    let archive = Archive::read(&bytes).context("invalid or unsupported BA2 archive")?;
    // `declared_total` is charged from the entry headers *before* a payload is decompressed (decompression allocates the whole
    // payload up front); `total` re-checks the real payload afterwards as defense in depth.
    let mut declared_total = 0_u64;
    let mut total = 0_u64;
    let mut count = 0_usize;
    let mut seen = HashSet::new();
    match archive.entries() {
        Entries::General(entries) => {
            anyhow::ensure!(entries.len() <= MAX_ENTRIES, "BA2 has too many entries");
            for entry in entries {
                let name = entry.path.as_deref().context("BA2 entry has no path")?;
                let relative = safe_path(name)?;
                anyhow::ensure!(seen.insert(relative.to_string_lossy().to_lowercase()), "BA2 has duplicate paths differing only by case: {name}");
                check_size(u64::from(entry.unpacked_size), &mut declared_total, limits)?;
                let payload = archive.extract(entry).with_context(|| format!("extracting {name}"))?;
                check_size(payload.len() as u64, &mut total, limits)?;
                write_entry(target, &relative, &payload)?;
                count += 1;
            }
            Ok(("GNRL".into(), count))
        }
        Entries::Texture(entries) => {
            anyhow::ensure!(entries.len() <= MAX_ENTRIES, "BA2 has too many entries");
            for entry in entries {
                let name = entry.path.as_deref().context("BA2 texture entry has no path")?;
                let relative = safe_path(name)?;
                anyhow::ensure!(seen.insert(relative.to_string_lossy().to_lowercase()), "BA2 has duplicate paths differing only by case: {name}");
                let declared = entry.chunks.iter().map(|chunk| u64::from(chunk.unpacked_size)).sum::<u64>() + DDS_HEADER_BYTES;
                check_size(declared, &mut declared_total, limits)?;
                let payload = archive.extract_texture(entry).with_context(|| format!("extracting texture {name}"))?;
                check_size(payload.len() as u64, &mut total, limits)?;
                write_entry(target, &relative, &payload)?;
                count += 1;
            }
            Ok(("DX10".into(), count))
        }
    }
}

/// Pack loose files into the requested general and texture archives. Return their entry counts in that order.
/// Outputs are written in sequence. Use staging paths if both archives must be published together.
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
        validate(&PathBuf::from(&archive_name))?;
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
            general.add_file(&archive_name, bytes).with_context(|| format!("adding {}", relative.display()))?;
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

/// Report whether the tree contains general files and DDS textures, in that order.
/// Return an error for unreadable paths or symbolic links.
pub fn source_kinds(source: &Path) -> Result<(bool, bool)> {
    let mut has_general = false;
    let mut has_textures = false;
    for result in walkdir::WalkDir::new(source).follow_links(false) {
        let entry = result?;
        if entry.file_type().is_symlink() { anyhow::bail!("source contains a symbolic link: {}", entry.path().display()); }
        if !entry.file_type().is_file() { continue; }
        if entry.path().extension().is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("dds")) { has_textures = true; }
        else { has_general = true; }
    }
    anyhow::ensure!(has_general || has_textures, "source folder contains no files");
    Ok((has_general, has_textures))
}

/// Writes one extracted entry to `relative` under `target`, creating folders. Never overwrites an existing file.
///
/// # Errors
/// Returns an error when the file exists already or cannot be written.
fn write_entry(target: &Path, relative: &Path, bytes: &[u8]) -> Result<()> {
    let output = target.join(relative);
    if let Some(parent) = output.parent() { fs::create_dir_all(parent)?; }
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(output)?;
    file.write_all(bytes)?;
    Ok(())
}

/// Turns an archive entry name into a relative path with forward slashes, after [`validate`] accepts it.
///
/// # Errors
/// Returns an error for names [`validate`] refuses.
fn safe_path(name: &str) -> Result<PathBuf> {
    let normalized = name.replace('\\', "/");
    let path = Path::new(&normalized);
    validate(path)?;
    Ok(path.to_path_buf())
}

/// Checks that an entry path is non-empty, relative, has no `..` or root parts and no drive separator.
///
/// # Errors
/// Returns an error describing the first rule the path breaks.
fn validate(path: &Path) -> Result<()> {
    anyhow::ensure!(!path.as_os_str().is_empty(), "empty BA2 entry path");
    anyhow::ensure!(path.components().all(|c| matches!(c, Component::Normal(_))), "unsafe BA2 path: {}", path.display());
    anyhow::ensure!(!path.components().any(|c| c.as_os_str().to_string_lossy().contains(':')), "BA2 path contains a drive separator");
    Ok(())
}

/// Extraction limits; the defaults are what the frontends use, tests inject small values.
#[derive(Clone, Copy, Debug)]
pub struct ExtractLimits {
    /// Maximum expanded size in bytes for one entry.
    pub max_entry: u64,
    /// Maximum cumulative expanded size in bytes for the archive.
    pub max_total: u64,
}
impl Default for ExtractLimits { fn default() -> Self { Self { max_entry: MAX_ENTRY_BYTES, max_total: MAX_TOTAL_BYTES } } }

/// Charges `size` against the per-entry and cumulative limits, adding it to `total`.
///
/// # Errors
/// Returns an error when either limit is exceeded or the total overflows.
fn check_size(size: u64, total: &mut u64, limits: &ExtractLimits) -> Result<()> {
    anyhow::ensure!(size <= limits.max_entry, "BA2 entry exceeds the {} MiB extraction limit", limits.max_entry / (1024 * 1024));
    *total = total.checked_add(size).context("BA2 expanded size overflow")?;
    anyhow::ensure!(*total <= limits.max_total, "BA2 expanded content exceeds the {} MiB extraction limit", limits.max_total / (1024 * 1024));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{tiny_dds, TempDir};

    /// Returns archive paths lowercase with forward slashes, sorted, for order- and case-free comparison.
    fn folded(paths: Vec<String>) -> Vec<String> {
        let mut paths = paths.into_iter().map(|p| p.replace('\\', "/").to_lowercase()).collect::<Vec<_>>();
        paths.sort();
        paths
    }

    /// A general archive keeps every file and byte through pack, list and extract.
    #[test]
    fn general_archive_round_trips_through_pack_list_and_extract() {
        let dir = TempDir::new("ba2-gnrl");
        dir.write("src/Interface/menu.txt", b"hello");
        dir.write("src/Sound/fx/boom.bin", &[0u8, 1, 2, 3, 255]);
        dir.write("src/Strings/empty.txt", b"");
        let archive = dir.path().join("out.ba2");
        assert_eq!(pack(&dir.path().join("src"), Some(&archive), None).unwrap(), (3, 0));

        let (kind, paths) = list(&archive).unwrap();
        assert_eq!(kind, "GNRL");
        assert_eq!(folded(paths), vec!["interface/menu.txt", "sound/fx/boom.bin", "strings/empty.txt"]);

        let target = dir.path().join("extracted");
        assert_eq!(extract(&archive, &target).unwrap(), ("GNRL".to_string(), 3));
        // BA2 stores lowercase names, so extraction on a case-sensitive FS does not restore the original casing.
        assert_eq!(fs::read(target.join("interface/menu.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(target.join("sound/fx/boom.bin")).unwrap(), [0u8, 1, 2, 3, 255]);
        assert_eq!(fs::read(target.join("strings/empty.txt")).unwrap(), b"");
        assert!(!target.join("Interface").exists());
    }

    /// The index cache notices an archive replaced by one of the same size within one timestamp tick.
    #[test]
    fn a_same_size_archive_renamed_into_place_within_one_timestamp_tick_is_read_afresh() {
        let dir = TempDir::new("ba2-index-cache");
        let archive = dir.path().join("Pack.ba2");
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        fs::create_dir_all(one.join("Interface")).unwrap();
        fs::create_dir_all(two.join("Interface")).unwrap();
        // two archives of the same size whose entries have other names and sit at other offsets
        fs::write(one.join("Interface/a.txt"), "x=1").unwrap();
        fs::write(one.join("Interface/bb.txt"), "y").unwrap();
        pack(&one, Some(&archive), None).unwrap();
        assert_eq!(read_entry(&archive, "interface/a.txt").unwrap(), b"x=1");
        fs::write(two.join("Interface/aa.txt"), "x").unwrap();
        fs::write(two.join("Interface/b.txt"), "y=9").unwrap();
        let next = dir.path().join("next.ba2");
        pack(&two, Some(&next), None).unwrap();
        assert_eq!(fs::metadata(&next).unwrap().len(), fs::metadata(&archive).unwrap().len());
        let stamp = fs::metadata(&archive).unwrap().modified().unwrap();
        fs::File::options().write(true).open(&next).unwrap().set_modified(stamp).unwrap();
        fs::rename(&next, &archive).unwrap();
        assert_eq!(read_entry(&archive, "interface/b.txt").unwrap(), b"y=9", "the cached index of the old file is not reused");
    }

    /// A texture archive round-trips, and source_kinds tells general files from DDS textures.
    #[test]
    fn texture_archive_round_trips_and_source_kinds_reports_both_kinds() {
        let dir = TempDir::new("ba2-dx10");
        dir.write("src/Textures/a.DDS", &tiny_dds(0));
        assert_eq!(source_kinds(&dir.path().join("src")).unwrap(), (false, true));
        dir.write("src/Interface/x.txt", b"x");
        assert_eq!(source_kinds(&dir.path().join("src")).unwrap(), (true, true));

        let (general, textures) = (dir.path().join("g.ba2"), dir.path().join("t.ba2"));
        assert_eq!(pack(&dir.path().join("src"), Some(&general), Some(&textures)).unwrap(), (1, 1));
        let (kind, paths) = list(&textures).unwrap();
        assert_eq!((kind.as_str(), folded(paths)), ("DX10", vec!["textures/a.dds".to_string()]));
        let target = dir.path().join("out");
        assert_eq!(extract(&textures, &target).unwrap(), ("DX10".to_string(), 1));
        let rebuilt = fs::read(target.join("textures/a.dds")).unwrap();
        assert_eq!(&rebuilt[..4], b"DDS ");
    }

    /// Packing refuses an empty source, an archive kind with no files, and paths that collide without letter case.
    #[test]
    fn pack_rejects_empty_sources_missing_kinds_and_case_collisions() {
        let dir = TempDir::new("ba2-pack-errors");
        fs::create_dir_all(dir.path().join("empty")).unwrap();
        assert!(pack(&dir.path().join("empty"), Some(&dir.path().join("o.ba2")), None).unwrap_err().to_string().contains("no files"));
        assert!(source_kinds(&dir.path().join("empty")).is_err());

        dir.write("gen/x.txt", b"x");
        let err = pack(&dir.path().join("gen"), None, Some(&dir.path().join("t.ba2"))).unwrap_err();
        assert!(err.to_string().contains("no DDS textures"), "{err}");

        dir.write("collide/Dir/A.txt", b"1");
        dir.write("collide/dir/a.txt", b"2");
        let err = pack(&dir.path().join("collide"), Some(&dir.path().join("c.ba2")), None).unwrap_err();
        assert!(err.to_string().contains("collide"), "{err}");
        assert!(!dir.path().join("c.ba2").exists(), "nothing is written when validation fails");
    }

    /// Packing never follows a symbolic link out of the source folder.
    #[cfg(unix)]
    #[test]
    fn pack_and_source_kinds_refuse_symlinks() {
        let dir = TempDir::new("ba2-symlink");
        dir.write("src/real.txt", b"x");
        std::os::unix::fs::symlink("/etc/hostname", dir.path().join("src/link.txt")).unwrap();
        assert!(pack(&dir.path().join("src"), Some(&dir.path().join("o.ba2")), None).unwrap_err().to_string().contains("symbolic link"));
        assert!(source_kinds(&dir.path().join("src")).unwrap_err().to_string().contains("symbolic link"));
    }

    /// Non-BA2 input is refused, and extraction never overwrites an existing file.
    #[test]
    fn list_and_extract_reject_non_ba2_input_and_extract_never_overwrites() {
        let dir = TempDir::new("ba2-bad");
        let junk = dir.write("junk.ba2", b"this is not a BA2 archive at all");
        assert!(list(&junk).unwrap_err().to_string().contains("invalid or unsupported"));
        assert!(extract(&junk, &dir.path().join("o")).is_err());
        assert!(list(&dir.path().join("missing.ba2")).is_err());

        dir.write("src/a.txt", b"new");
        let archive = dir.path().join("ok.ba2");
        pack(&dir.path().join("src"), Some(&archive), None).unwrap();
        let target = dir.path().join("target");
        dir.write("target/a.txt", b"precious");
        assert!(extract(&archive, &target).is_err(), "create_new must refuse to clobber existing files");
        assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"precious");
    }

    /// Entry paths with traversal, roots or drive letters cannot escape the extraction folder.
    #[test]
    fn safe_path_normalizes_backslashes_and_rejects_traversal_absolute_and_drive_paths() {
        assert_eq!(safe_path("Meshes\\Armor\\a.nif").unwrap(), PathBuf::from("Meshes/Armor/a.nif"));
        for bad in ["", "../x", "a/../b", "..\\x", "/etc/passwd", "\\abs", "C:\\Windows\\x", "dir/C:/x", "./x"] {
            assert!(safe_path(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    /// Size accounting enforces both limits and cannot overflow.
    #[test]
    fn check_size_enforces_per_entry_and_cumulative_limits_without_overflow() {
        let limits = ExtractLimits::default();
        let mut total = 0;
        check_size(MAX_ENTRY_BYTES, &mut total, &limits).unwrap();
        assert!(check_size(MAX_ENTRY_BYTES + 1, &mut total, &limits).is_err());
        let mut near_limit = MAX_TOTAL_BYTES - 10;
        assert!(check_size(11, &mut near_limit, &limits).is_err());
        let mut exact = MAX_TOTAL_BYTES - 10;
        check_size(10, &mut exact, &limits).unwrap();
        let mut overflow = u64::MAX;
        assert!(check_size(1, &mut overflow, &limits).is_err());
    }

    /// Packs a small general archive with two files and returns its path.
    fn two_file_archive(dir: &TempDir) -> PathBuf {
        dir.write("src/a.bin", &[7u8; 600]);
        dir.write("src/b.bin", &[9u8; 600]);
        let archive = dir.path().join("two.ba2");
        pack(&dir.path().join("src"), Some(&archive), None).unwrap();
        archive
    }
    /// Counts the files under `dir`, recursively.
    fn files_in(dir: &Path) -> usize { walkdir::WalkDir::new(dir).into_iter().flatten().filter(|e| e.file_type().is_file()).count() }

    /// An entry over the limit stops extraction before any file is written.
    #[test]
    fn extract_rejects_an_oversized_entry_before_writing_anything() {
        let dir = TempDir::new("ba2-limit-entry");
        let archive = two_file_archive(&dir);
        let target = dir.path().join("out");
        let err = extract_with_limits(&archive, &target, &ExtractLimits { max_entry: 500, max_total: 10_000 }).unwrap_err();
        assert!(err.to_string().contains("extraction limit"), "{err}");
        assert_eq!(files_in(&target), 0);
        // the same archive is fine under roomier limits
        assert_eq!(extract_with_limits(&archive, &target, &ExtractLimits { max_entry: 600, max_total: 1200 }).unwrap().1, 2);
    }

    /// The cumulative limit stops extraction even when each entry is small.
    #[test]
    fn extract_enforces_the_cumulative_limit_across_entries() {
        let dir = TempDir::new("ba2-limit-total");
        let archive = two_file_archive(&dir);
        let target = dir.path().join("out");
        let err = extract_with_limits(&archive, &target, &ExtractLimits { max_entry: 600, max_total: 1199 }).unwrap_err();
        assert!(err.to_string().contains("expanded content exceeds"), "{err}");
        assert_eq!(files_in(&target), 1, "the second entry is refused before it is decompressed or written");
    }

    /// Texture entries are charged with the DDS header extraction adds.
    #[test]
    fn extract_counts_the_dds_header_when_charging_texture_entries() {
        let dir = TempDir::new("ba2-limit-dds");
        dir.write("src/t.dds", &tiny_dds(0));
        let archive = dir.path().join("t.ba2");
        pack(&dir.path().join("src"), None, Some(&archive)).unwrap();
        let tight = ExtractLimits { max_entry: DDS_HEADER_BYTES + 7, max_total: 10_000 };
        assert!(extract_with_limits(&archive, &dir.path().join("o1"), &tight).is_err(), "8 data bytes + 148 header bytes must not fit in 155");
        let roomy = ExtractLimits { max_entry: DDS_HEADER_BYTES + 8, max_total: 10_000 };
        assert_eq!(extract_with_limits(&archive, &dir.path().join("o2"), &roomy).unwrap().1, 1);
    }
}
