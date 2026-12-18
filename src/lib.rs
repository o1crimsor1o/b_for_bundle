//! B for Bundle: pack several loose-file Fallout 76 mods into one shared BA2.
//!
//! The library holds all the logic and the `b-for-bundle` binary only draws it, so everything here can be tested without a window.
//! [`bundle`] merges the member folders and builds the archives; [`ba2`] reads and writes the BA2 format.
//!
//! The app never touches the game folder or a mod manager's state. It reads the member folders and writes only the bundle's own
//! archives (and a short-lived staging folder) into the output folder the user picks.

pub mod ba2;
pub mod bundle;

/// Test helpers shared by the library's inline test modules.
#[cfg(test)]
pub(crate) mod test_util {
    use std::{fs, path::{Path, PathBuf}, sync::atomic::{AtomicU64, Ordering}};

    /// Scratch directory that is removed on drop, even when an assertion panics.
    pub struct TempDir(PathBuf);
    impl TempDir {
        /// Creates an empty directory under the system temp folder, named after `label`, the process and a counter.
        pub fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!("b-for-bundle-test-{label}-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        /// Returns the directory's path.
        pub fn path(&self) -> &Path { &self.0 }
        /// Writes `contents` to `relative` inside the directory, creating parent folders, and returns the full path.
        pub fn write(&self, relative: &str, contents: &[u8]) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        }
    }
    impl Drop for TempDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    /// Returns the smallest valid DXT1 texture (4x4) filled with `fill`, so tests can pack real DX10 archives.
    pub fn tiny_dds(fill: u8) -> Vec<u8> {
        let mut header = [0u32; 31];
        header[0] = 124; header[1] = 0x1 | 0x2 | 0x4 | 0x1000 | 0x80000; header[2] = 4; header[3] = 4; header[4] = 8; header[6] = 1;
        header[18] = 32; header[19] = 0x4; header[20] = u32::from_le_bytes(*b"DXT1"); header[26] = 0x1000;
        let mut out = b"DDS ".to_vec();
        out.extend(header.iter().flat_map(|word| word.to_le_bytes()));
        out.extend([fill; 8]);
        out
    }
}
