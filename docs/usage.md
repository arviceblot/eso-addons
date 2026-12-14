# Using ESO Addon Manager

## Addon sources

Installed addons are grouped by where they came from, shown as a badge in the
Installed view (which can also filter by source):

- **ESOUI** — installed and updated through the manager from [esoui.com](https://www.esoui.com).
- **Local** — an addon folder found on disk that is neither ESOUI-managed nor a
  Git checkout. If it matches an ESOUI addon, the details view offers
  **🔗 Link to ESOUI** to promote it to a managed ESOUI addon.
- **Git** — a directory inside the addon folder containing `.git` (or `.jj`).
  Repositories are detected automatically; there is no URL to paste. The
  details view shows the repository URL and offers **Update** (pull) and
  **Remove**. Enable **Pull Git repositories** in Settings to pull them on
  launch; this requires `git` to be available in `PATH`.

## Multiple addon folders

The manager can track several addon folders at once (for example Live, PTS, or
a custom folder):

- **Add**: Settings → *Game AddOn folder* → **➕ Add Folder**. Pick a path and a
  label.
- **Switch**: use the folder selector in the sidebar. Switching changes which
  folder's addons are shown and managed for this session.
- **Default**: the folder marked as default is used when no other folder is
  selected. Use **☆ Set Default** on a non-default folder.
- **Remove**: **🗑 Remove Folder** on a non-default folder. The default folder
  cannot be removed.
- **Change path**: **Browse...** in Settings points the active folder at a
  different directory.

Installed addons, dependency overrides, and backups are scoped per folder.

> **Note:** changing the addon folder path does not move installed addons.
> Previously tracked addons become unmanaged, even if you change the folder
> back. Addons on disk are never moved by the manager.

## Import from Minion

1. Create a new backup in Minion.
2. In the manager, go to Settings → *Import from Minion*.
3. Click the button to auto-detect backups, or select a backup file manually.

Auto-detection looks for `BU-*.zip` files (newest first) under:

- `~/.minion/minion-backups/ESO-1` and `ESO-2`
- `~/.var/app/gg.minion.Minion/.minion/minion-backups/ESO-1` and `ESO-2`
  (Flatpak installs of Minion)
