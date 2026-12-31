# Quick start

## 1. Install
- **Windows:** run `Janus-Setup-windows-x64.exe`. If Windows says *unknown publisher*, choose *More info → Run anyway*. If your antivirus reports a virus, do not override it; see the README.
- **Linux:** unpack `Janus-linux-x64.tar.gz` and run `./install.sh` (no root needed).
- **macOS:** no ready-made download yet; see [BUILD.md](BUILD.md).

## 2. The window
![Main window](screenshots/01-main.png?v=021)

The first panel is always **this computer**. The second is another folder, or the other
computer, shown by name. **FROM**, **TO** and **BOTH WAYS** show where files will go.

| Mode | What it does |
|---|---|
| Update | copies new and different files one way, deletes nothing |
| Mirror | makes the TO side identical to the FROM side; extras go to the Trash |
| Two-way | copies changes in both directions |

The arrow button swaps FROM and TO. **Exact** also compares file contents.

## 3. Sync two folders
1. **Open** a folder in each panel and choose a mode.
2. Click **Compare**. Nothing is written yet; you see every planned change.
3. Click **Synchronize now**. You can pause or cancel from the bottom bar.

![Preview](screenshots/02-preview.png?v=021)

`[+]` new, `[~]` overwrite, `[-]` delete, `[!]` conflict. For a conflict choose which
version to keep; if you do not, neither file is touched.

## 4. Connect two computers
**On the computer that shares:** click **Host**, then **Start hosting**. Add folders, and tick
*writable* if the other side may change them. Click **Generate pairing code**.

![Host](screenshots/03-host.png?v=021)

**On the other computer:** click **Remote**, type the code, and click **Connect** beside the
computer's name. Then pick a shared folder.

![Remote](screenshots/04-remote.png?v=021)

If it is not listed, type the address from **YOUR IP ADDRESS**, for example `10.51.11.130:9777`:
- *same network*: works at home or in the office.
- *VPN*: works anywhere if both use the same VPN, such as Tailscale. The easiest way over the internet.
- *internet*: works only if the host's router forwards UDP port 9777.

The code is needed once. Keep Janus open on the host while syncing.

## 5. Speed limits
**Speed limits** sets a maximum upload and download speed for syncing with another computer.
Changes apply at once and are remembered.

![Speed limits](screenshots/05-limits.png?v=021)

## 6. Telegram chat
**Chat** creates a private link. Send it to the other person; you both open it and press
*Start*. The link admits two people. Messages pass through Telegram and the Janus bot
and are not end-to-end encrypted. The button says so if the chat service is not running.

![Chat](screenshots/06-chat.png?v=021)

## 7. Updates
Janus looks for a new version at start and every 6 hours. Click **Update**, then **Restart**.

## 8. If something goes wrong
| Problem | Try |
|---|---|
| Other computer not listed | connect by address; allow Janus in the firewall |
| "not paired yet" | generate a new code; it lasts 2 minutes |
| "different Janus versions" | update both computers |
| Some files failed | open **Activity**; deletions are skipped when a copy fails |

File names in all common languages are shown:

![Languages](screenshots/07-languages.png?v=021)
