# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.24] - Unreleased

### Added

- Multiple addon sources (ESOUI, local, and Git) with a tabbed details view (#528)
- Git repository pulling, including an optional pull-on-launch setting (#527)
- Minion backup import (#531)
- Multiple addon folders (Live, PTS, or custom) with a sidebar folder selector and per-folder data (#538)
- UI scaling setting for high-DPI displays (#490)

### Changed

- Installed addons table now shows a Date column instead of Version (#530)
- Performance and memory optimizations across core operations (#525)
- Zero-copy promise value extraction (#524)
- Upgraded egui/eframe to 0.36.2 and SeaORM to 2.0.4 (#522, #520)
- Routine dependency updates, including zip 9 security fixes and walkdir 3 (#550, #532, #500, #507, #498, #492, #493, #499, #510, #523, #521, #502)

### Fixed

- ZIP extraction now detects directories with `is_dir()` and treats extraction errors as non-fatal (#529)
- Backup/restore test coverage (#519)

Earlier releases are documented in the [GitHub releases](https://github.com/arviceblot/eso-addons/releases) and git tags.

[0.4.24]: https://github.com/arviceblot/eso-addons/compare/v0.4.23...HEAD
