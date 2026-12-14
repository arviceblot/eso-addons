# ESO Addon Manager

![Flathub Downloads](https://img.shields.io/flathub/downloads/com.arviceblot.eso-addon-manager)
![Flathub Version](https://img.shields.io/flathub/v/com.arviceblot.eso-addon-manager)
[![dependency status](https://deps.rs/repo/github/arviceblot/eso-addons/status.svg)](https://deps.rs/repo/github/arviceblot/eso-addons)
[![CI](https://github.com/arviceblot/eso-addons/actions/workflows/rust.yml/badge.svg?branch=master)](https://github.com/arviceblot/eso-addons/actions/workflows/rust.yml)

A cross-platform, unofficial addon manager for The Elder Scrolls Online compatible with the Steam Deck.

![Image of main window](/docs/images/main.png)

## Features

- Install, remove, and search addons from [esoui.com](https://www.esoui.com)
- Manage Live and PTS addon folders side by side
- Detect and manage manually installed addons and addons checked out from Git repositories
- Cross-platform support for Linux, macOS, and Windows
- Specific support for ESO on the Steam Deck through Flathub
- Automatically detect already installed addons
- Manage addons from git repositories and manual sources
- Resolve missing dependencies, with per-folder ignore / satisfied-by overrides
- Options to auto update Tamriel Trade Centre prices and HarvestMap data
- Light, dark, and system-matching UI themes
- Configurable UI scaling for high-DPI displays
- Backup and restore your managed addon list to/from a JSON file
- Light and dark UI themes
- Import managed addons from Minion

## Installing

### Linux

The recommended installation method is to use the version from flathub. This has the added benefit of centralized updates.

<a href="https://flathub.org/apps/details/com.arviceblot.eso-addon-manager"><img src="https://flathub.org/assets/badges/flathub-badge-en.png" alt="Flathub" height="50"/></a>

Or using the flatpak CLI:

```shell
flatpak install com.arviceblot.eso-addon-manager
```

### From source

```shell
cargo install --git https://github.com/arviceblot/eso-addons.git
```

### macOS and Windows

Download and run the appropriate file for your OS from the [releases](https://github.com/arviceblot/eso-addons/releases) page.

## Running

### Flatpak

Either run using the desktop file flatpak installs or from the CLI:

```shell
flatpak run com.arviceblot.eso-addon-manager
```

### cargo

```shell
cargo run -p eso-addon-manager
```

## Troubleshooting

- Use **Clear Cache** in Settings to reset the local data cache
- Use **Backup** / **Restore** to export and re-import your managed addon list
- Logs are available in the config directory (linked in Settings)
- Report issues on [GitHub](https://github.com/arviceblot/eso-addons/issues)

## Legacy

This project was originally based on the work by Trojan295 at [Trojan295/eso-addons](https://github.com/Trojan295/eso-addons). It has since devolved into the abyss, but without his work I probably would not have even started on this silliness.
