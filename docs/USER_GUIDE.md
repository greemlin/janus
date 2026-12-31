# User guide

1. **Open** a folder in the first panel. In the second open a folder, or use **Remote**.
2. Choose a mode and, for Update and Mirror, a direction.
3. **Compare** rescans both sides and shows every planned change. Nothing is
   written yet.
4. **Synchronize**. Speed, progress, remaining time and problems are at the bottom,
   with Pause and Cancel.

| Mode | Copies | Deletes |
|---|---|---|
| Update | new and different files, one way | never |
| Mirror | new and different files, one way | extras on the destination, to the Trash |
| Two-way | changes in both directions | files deleted on the other side since the last two-way sync, to the Trash |

**Conflicts.** If both sides changed, or one changed what the other deleted, choose
which version to keep in the preview. Unresolved conflicts are left alone.

**Exact** also compares contents with BLAKE3. Without it, size and modified time
(2 seconds tolerance) decide. Update and Mirror treat any difference as a change, so
an older source file does replace a newer destination file: check the preview.

**Safety.** If a side cannot be read completely, Mirror and Two-way refuse to run. If
any copy fails, no deletions are carried out. **Activity** lists all problems.

**Hosting.** Janus must stay open with hosting on. Shared folders are remembered, but
hosting starts only when you click it.

## Settings folder
| System | Location |
|---|---|
| Windows | `%APPDATA%\Janus` |
| macOS | `~/Library/Application Support/Janus` |
| Linux | `~/.config/Janus` |
