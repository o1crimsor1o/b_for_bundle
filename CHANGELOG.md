# Changelog

Newest version first. The version number in Cargo.toml is bumped together with every entry here.

## 0.1.0

- First version: pack several loose-file mod folders into `<name> - Bundle.ba2` and, when there are DDS textures,
  `<name> - Bundle - Textures.ba2`. Members merge in load order (a later one wins a shared file), a member's top-level
  `Data` folder is its root, and the window shows which files each member overrides before you build.
- Bundle recipes (name, members, output folder) are saved and opened as JSON, so a bundle can be rebuilt after a member changes.
- Builds run in the background and never leave half-written archives: archives they replace are put back if anything fails.
- Runs on Windows and Linux; CI checks both.
- Sound, interface, strings, script and misc files are stored uncompressed, as in the game's own archives.
- The window reads the mod folders in the background, and shows size limits, clashing paths and files the game will not load from
  a bundle before you build.
- Only real recipes open as recipes, Replace never removes a folder, and an earlier archive is never deleted when it cannot be put
  back. Closing the window waits for a running build.
- `make windows` cross-compiles the Windows program from Linux, and `make deb`, `make rpm` and `make aur` build Linux packages
  into `dist/`. `make install` and the packages add a menu entry with an icon.
- The Windows program needs no Visual C++ Redistributable.
- The window, the menu entry and the Windows program file show the Brahmin badge with a parcel.
