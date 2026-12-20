<p align="center"><img src="docs/banner.png" alt="B for Bundle: the pink two-headed brahmin badge with a parcel" width="100%"></p>

# B for Bundle

Pack several loose-file Fallout 76 mods into one shared BA2, on Windows and Linux.

Fewer archives keep the game's INI archive lists short, and one archive loads faster than many loose files. B for Bundle is
the bundler that used to live in [B for Brahmin](https://github.com/o1crimsor1o/b_for_brahmin), as an app of its own: it reads
mod folders and writes archives, and never touches the game folder or a mod manager's files.

![B for Bundle with three sample mod folders in load order and one overridden file](docs/screenshot.png)

## Which Brahmin app do I need?

Use **B for Bundle** to pack loose-file mods into one BA2. Use [B for Brahmin Manager](https://github.com/o1crimsor1o/b_for_brahmin)
to choose, arrange and deploy mods, [Item Search](https://github.com/o1crimsor1o/b_for_item_search) to find gear across your
characters, or [Publisher and Pack Installer](https://github.com/o1crimsor1o/b_for_brahmin_downloader) to share or install a mod pack.

## Download

Get the files from the [latest release](https://github.com/o1crimsor1o/b_for_bundle/releases/latest):

| System | File | Install |
| --- | --- | --- |
| Windows | `b-for-bundle-0.1.0-windows-x64.exe` | No installer: save it anywhere and run it |
| Debian, Ubuntu | `b-for-bundle_0.1.0+local1_amd64.deb` | `sudo apt install ./b-for-bundle_*.deb` |
| Fedora | `b-for-bundle-0.1.0-1.fc*.x86_64.rpm` | `sudo dnf install ./b-for-bundle-*.rpm` |
| Arch, CachyOS | `b-for-bundle-git-0.1.0*.pkg.tar.zst` | `sudo pacman -U b-for-bundle-git-*.pkg.tar.zst` |

The Windows program is unsigned, so SmartScreen may warn about an unknown publisher. Choose **More info**, then **Run anyway**.
`SHA256SUMS` lists the checksums.

## Make a bundle

1. Type a **Bundle name**, such as `Scenery`.
2. **Choose…** the output folder the archives go to.
3. **Add folders…** for each mod, or drop the folders onto the window. Order them with the arrows: load order runs top to
   bottom, so a later mod wins a file that an earlier one also has.
4. Check **Contents**: it counts the files and lists every file one mod overrides in another.
5. **Build bundle**.

You get `Scenery - Bundle.ba2` and, when the mods have DDS textures, `Scenery - Bundle - Textures.ba2`. Add both to your mod
manager, or list them in `sResourceArchive2List` in `Fallout76Custom.ini` yourself, and turn the original loose mods off so
their files are not loaded twice.

**Save recipe** keeps the name, the mods and the output folder in a small JSON file. Open it again to rebuild the bundle after
one of the mods changes; tick **Replace** to build over the archives from last time.

### What goes in

- A mod with a `Data` folder at its top is packed from inside it, so `Rocks/Data/Meshes/rock.nif` and `Rocks/Meshes/rock.nif`
  both end up as `meshes/rock.nif`. Files next to that `Data` folder (a readme, say) are left out.
- Paths are compared without letter case and with either slash, as the game does.
- `Thumbs.db`, `desktop.ini` and `.DS_Store` are skipped.
- A mod folder may not contain symbolic links, or two files that differ only in letter case.
- One build can hold up to 1 GiB of files, and one file up to 512 MiB.
- Files are compressed or not as in the game's own archives. Sound, music, voices, menus, string tables and everything under
  `Interface`, `Programs`, `Sound`, `Music`, `Strings`, `Scripts`, `Misc` and `ShadersFX` are stored uncompressed. Meshes, materials,
  animations, textures and the rest are compressed.
- Plugins (`.esm`, `.esp`, `.esl`) and `.ba2` files are packed too, but the window warns about them: the game does not load them
  from inside a bundle. Keep mods that need them out of the bundle.

### Safety

The mod folders are only read. Archives are built in a hidden folder inside the output folder and moved into place only when
they are complete. An archive they replace is set aside first and put back if anything fails. Closing the window during a build
finishes the build first.

## Build from source

You need the Rust toolchain from [rustup](https://rustup.rs/) and, on Linux, a C compiler and linker (`build-essential` on Debian
and Ubuntu, `base-devel` on Arch). No development packages are needed: the app finds the desktop's own libraries when it starts.

```sh
make              # target/release/b-for-bundle (b-for-bundle.exe on Windows)
make check        # what CI runs: Clippy, tests, doc tests, documentation coverage
make install PREFIX="$HOME/.local"   # Linux
```

On Windows without `make`, run `cargo build --release`.

### Windows program from Linux

`make windows` writes `target/x86_64-pc-windows-msvc/release/b-for-bundle.exe`. It needs
[cargo-xwin](https://github.com/rust-cross/cargo-xwin), Clang, LLD and `llvm-rc` (from LLVM), and the Rust target from
`rustup target add x86_64-pc-windows-msvc`.

### Linux packages

Each command builds a package of the last commit into `dist/`; uncommitted changes are left out. The Rust toolchain comes
from rustup in every case.

| Command | Package | Needs |
| --- | --- | --- |
| `make deb` | Debian, Ubuntu | `build-essential`, `debhelper`, `devscripts` |
| `make rpm` | Fedora | `rpm-build`, `gcc`, `make` |
| `make aur` | Arch, CachyOS | `base-devel` |

## License

MIT; see [LICENSE](LICENSE). The BA2 code in `src/ba2.rs` comes from B for Brahmin, under the same license.
