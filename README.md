<div align="center">

<img src="docs/assets/hostforge-icon.png" alt="HostForge logo" width="128" height="128" />

# HostForge

### Your servers, one double-click away.

An SSH and file-transfer client for Windows, written in **Rust**.
Save your servers once with their passwords or keys, open each one in a tab with a double-click, and work in a real terminal where vim, htop and nano behave. Every host keeps its own command history, so the command you ran last week is a click away. Move files over SFTP, FTPS or FTP in two panes with drag and drop, tunnels are one switch, and the keychain is encrypted on your PC.

<p>
  <img alt="Platform" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6?style=for-the-badge&logo=windows11&logoColor=white" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-stable-B7410E?style=for-the-badge&logo=rust&logoColor=white" />
  <img alt="License" src="https://img.shields.io/badge/License-MIT-8B7CFF?style=for-the-badge" />
  <img alt="EXE size" src="https://img.shields.io/badge/EXE-11.9%20MB-5B45E8?style=for-the-badge" />
</p>

<p>
  <img alt="SSH" src="https://img.shields.io/badge/SSH-pure%20Rust%20(russh)-8B7CFF?style=flat-square" />
  <img alt="Terminal" src="https://img.shields.io/badge/terminal-xterm%20256%20%2B%20true%20colour-5B45E8?style=flat-square" />
  <img alt="Keychain" src="https://img.shields.io/badge/keychain-DPAPI%20%2B%20Argon2id-10C98F?style=flat-square" />
  <img alt="Host keys" src="https://img.shields.io/badge/host%20keys-strict-10C98F?style=flat-square" />
  <img alt="No telemetry" src="https://img.shields.io/badge/telemetry-none-10C98F?style=flat-square" />
  <img alt="Tests" src="https://img.shields.io/badge/tests-171%20passing-10C98F?style=flat-square" />
  <img alt="Made by Zheer Khalid" src="https://img.shields.io/badge/made%20by-Zheer%20Khalid-FF5A4E?style=flat-square" />
</p>

[**Features**](#-features) ·
[**File transfer**](#-file-transfer) ·
[**Screenshots**](#%EF%B8%8F-screenshots) ·
[**Download**](#-download) ·
[**Command line**](#%EF%B8%8F-command-line) ·
[**Limits**](#-good-to-know) ·
[**Changelog**](CHANGELOG.md) ·
[**Developer**](#-developer)

<img src="docs/screenshots/terminal.png" alt="HostForge terminal with command history" width="900" />

</div>

---

## ✨ Features

<table>
<tr>
<td width="50%" valign="top">

### 🖥️ Hosts
- Save each server with its address, port, user name and sign-in: **password**, **key** (with or without a passphrase) or **SSH agent** (Pageant or the Windows OpenSSH agent), with a one-time code after it if the server asks for one
- **Groups, tags, colour labels** and search. Recently used hosts on top
- **Double-click to connect.** Type `user@host:port` in the search box to connect without saving
- **Jump hosts** (like `ProxyJump`), chained up to four deep, and keep-alive per host
- A startup command per host, and notes

</td>
<td width="50%" valign="top">

### ⌨️ Terminal
- A real xterm-style terminal: 256 and true colours, bold and underline, the alternate screen, mouse reporting, bracketed paste and resizing. **vim, htop** and **nano** work
- Scrollback with the wheel or Shift+PgUp, selection by drag, double-click word, triple-click line
- Ctrl+C copies when text is selected and interrupts otherwise; Ctrl+V pastes. Pastes that would run a command (a line break) or act as keys ask first
- Copy on select and right-click paste (both optional)
- Wide characters and Arabic or Kurdish text keep the grid straight
- **Find** in the scrollback (Ctrl+Shift+F), with every match marked
- Your choice of font and size, four colour schemes, light and dark

</td>
</tr>
<tr>
<td valign="top">

### 🗂️ Tabs and panes
- One tab per connection, in a colour that matches the host's label
- **Split** a tab to see two servers side by side
- Reconnect, duplicate and rename tabs. A dropped connection says why and offers Reconnect
- Shortcuts: Ctrl+Tab, Ctrl+Shift+T / W / D / R / F / B

</td>
<td valign="top">

### 🕘 History and snippets
- **Command history for each host**, built from the commands you type in HostForge
- Search it; click to paste a command, double-click or ▶ to run it
- Stored **encrypted**, can be turned off per host, and cleared per host or for all
- Lines typed at password prompts, inside full-screen programs and with echo off are never recorded
- **Snippets**: multi-line commands you run in this tab or in every connected tab at once

</td>
</tr>
<tr>
<td valign="top">

### 🔐 Keychain and security
- Passwords, keys, history and snippets are encrypted with **Windows DPAPI**. An optional **master password** adds Argon2id + XChaCha20-Poly1305, with auto-lock
- Generate **Ed25519** or **RSA** keys; import OpenSSH, PEM, PKCS#8 and PuTTY `.ppk` keys; copy the public key or a ready-made install command
- **Strict host keys**: the first connection shows the fingerprint for you to confirm. A changed key stops the connection with a loud warning, and is never accepted by itself
- Passwords are saved only when you ask, and only after they worked
- Secrets never go to logs, files in plain text or crash output

</td>
<td valign="top">

### 📁 Files, tunnels, import
- **Two panes**, this PC and the server, in a tab of their own or beside the terminal, over **SFTP, FTPS** or **FTP**. More [below](#-file-transfer)
- A small **SFTP side panel** next to the terminal, over the same connection
- **Port forwarding**: local (`-L`), remote (`-R`) and dynamic (`-D`, a SOCKS5 proxy), started on their own or together with the host's terminal
- **Import** from an OpenSSH `config` file or from PuTTY saved sessions, only when you click Import
- **Encrypted backup**: everything in one password-protected file, restorable on another PC

</td>
</tr>
</table>

## 📂 File transfer

<div align="center">
<img src="docs/screenshots/files.png" alt="Two panes: this PC and the server, with the transfer queue" width="900" />
</div>

- **One hosts list for everything.** Each host has a protocol: SSH (with SFTP), FTPS or FTP. Passwords stay in the encrypted keychain, and every site reopens in the folders you last used
- **Drag and drop** between the panes, from Explorer onto a server folder, and from the server to Explorer or the desktop. Ctrl+C and Ctrl+V work with Explorer too
- **Transfer queue** with several connections per site, pause, resume, cancel, retry, reorder and speed limits. A broken connection is opened again and the file goes on where it stopped
- **No half files**: transfers use a temporary name until they are complete, and keep the file's date
- **Existing files**: HostForge shows both sizes and dates and asks, once or for all
- **Compare and synchronise** two folders, with a preview where you untick what should not happen. Deleting is off unless you turn it on
- **Edit on the server**: open a file in your editor, save, and it is uploaded. If somebody else changed it meanwhile, you are asked
- New folder and file, rename, move, delete (never through links), permissions, properties, bookmarks, find by name, and a log for each connection
- **FTPS certificates** are checked with Windows. An unknown one is shown with its fingerprint and trusted only by your choice; if it changes later, the connection stops. HostForge never switches to plain FTP by itself, and marks plain FTP as not encrypted

| Key | | Key | |
|---|---|---|---|
| Tab | other pane | F2 | rename |
| Enter, Backspace | open, up one folder | F3 | find by name |
| F6 or Ctrl+Enter | copy to the other side | F4 | edit |
| F5 | refresh | F7 | new folder |
| Ctrl+L | type a path | Ctrl+F, Ctrl+H | filter, hidden files |
| Alt+← → ↑ | back, forward, up | Del | delete |

## 🖼️ Screenshots

<table>
<tr>
<td><img src="docs/screenshots/hosts.png" alt="Hosts" /></td>
<td><img src="docs/screenshots/split.png" alt="Split panes" /></td>
</tr>
<tr>
<td align="center"><b>Hosts</b> with groups, tags and colours</td>
<td align="center"><b>Split panes</b>, with htop on the right</td>
</tr>
<tr>
<td><img src="docs/screenshots/sftp.png" alt="SFTP panel" /></td>
<td><img src="docs/screenshots/hostkey.png" alt="Changed host key warning" /></td>
</tr>
<tr>
<td align="center"><b>Files</b> over SFTP, next to the terminal</td>
<td align="center"><b>A changed server key</b> stops the connection</td>
</tr>
<tr>
<td><img src="docs/screenshots/files-conflict.png" alt="Question about an existing file" /></td>
<td><img src="docs/screenshots/files-sync.png" alt="Preview before synchronising" /></td>
</tr>
<tr>
<td align="center"><b>Existing files</b>: both sides, one question</td>
<td align="center"><b>Synchronise</b> with a preview</td>
</tr>
<tr>
<td><img src="docs/screenshots/files-beside.png" alt="Files beside the terminal" /></td>
<td><img src="docs/screenshots/files-light.png" alt="Files, light theme" /></td>
</tr>
<tr>
<td align="center"><b>Terminal and files</b> side by side</td>
<td align="center"><b>Files</b> in the light theme</td>
</tr>
<tr>
<td><img src="docs/screenshots/editor.png" alt="Host editor" /></td>
<td><img src="docs/screenshots/keychain.png" alt="Keychain" /></td>
</tr>
<tr>
<td align="center"><b>Host editor</b></td>
<td align="center"><b>Keychain</b> with generated and imported keys</td>
</tr>
<tr>
<td><img src="docs/screenshots/find.png" alt="Find in the terminal" /></td>
<td><img src="docs/screenshots/forwarding.png" alt="Port forwarding" /></td>
</tr>
<tr>
<td align="center"><b>Find</b> in the terminal and its scrollback</td>
<td align="center"><b>Port forwarding</b>: local, remote and dynamic (SOCKS5)</td>
</tr>
<tr>
<td><img src="docs/screenshots/hosts-light.png" alt="Hosts, light theme" /></td>
<td><img src="docs/screenshots/terminal-light.png" alt="Terminal, light theme" /></td>
</tr>
<tr>
<td align="center"><b>Light theme</b></td>
<td align="center"><b>Terminal</b> in the light theme</td>
</tr>
</table>

All screenshots are from `--demo` mode: the servers, addresses and keys are invented.

## 📥 Download

| File | What it is |
|---|---|
| [`HostForge-Setup.exe`](https://github.com/zheerkhalid/hostforge/releases/latest/download/HostForge-Setup.exe) | Installer for the current user. No administrator rights needed |
| [`HostForge-1.2.0-portable-x64.zip`](https://github.com/zheerkhalid/hostforge/releases/latest) | Portable: unzip anywhere. Hosts, keychain and settings stay in the `data` folder next to the EXE |
| [`HostForge.exe`](https://github.com/zheerkhalid/hostforge/releases/latest/download/HostForge.exe) | The program on its own; data goes to `%APPDATA%\HostForge` |

Windows 10 or 11, 64-bit. One EXE, nothing else to install.

## ⌨️ Command line

```text
HostForge.exe                       open the window
HostForge.exe --demo                invented servers; nothing is read or saved
HostForge.exe --selftest            check encryption, keys, the terminal, SSH and FTP (against
                                    throwaway servers on 127.0.0.1), then quit
HostForge.exe --home                print the data folder
HostForge.exe --version | --help
HostForge.exe --demo --screenshot shot.png [--view hosts|terminal|split|sftp|editor|
              keychain|snippets|forwarding|known-hosts|settings|hostkey|find|locked|files|…] [--light]
```

The `HOSTFORGE_HOME` variable runs HostForge from another data folder.

## 📌 Good to know

- **The keychain belongs to your Windows account.** DPAPI ties it to the Windows user that made it. To move to another PC or account, use Settings → Encrypted backup → Export, then Restore there.
- **A master password cannot be recovered.** Without it the saved passwords, keys and history are gone. Hosts (`hosts.json`) are not secret and stay readable.
- **History comes from what you type in HostForge.** It does not read `~/.bash_history` on the server. When you edit a line with the arrow keys or Tab completion, HostForge reads the finished command from the screen; commands typed at password prompts, in full-screen programs or with echo off are skipped.
- **HostForge keeps its own known-hosts list** (`known_hosts` in the data folder, OpenSSH format). It never reads or changes `~/.ssh/known_hosts`.
- **Import reads `~/.ssh/config` and PuTTY only when you click Import**, and shows the list before adding anything. Key files named by `IdentityFile` are copied into the encrypted keychain.
- **Agent sign-in** asks Pageant first, then the Windows OpenSSH agent (`\\.\pipe\openssh-ssh-agent`). HostForge never sees those private keys.
- **Algorithms**: Curve25519, ECDH and ML-KEM key exchange; AES-GCM, AES-CTR and ChaCha20-Poly1305 ciphers; Ed25519, ECDSA and RSA keys. Very old servers that offer only legacy algorithms may not connect.
- **One window per data folder.** Starting HostForge again shows the window that is already open.
- **Plain FTP sends the password and the files unencrypted.** Use it only when the server has nothing better.
- **Old FTP servers tell little.** Without `MLSD` the times in a listing have no time zone or seconds, so comparing by time is less exact there. Some servers cannot resume, keep dates or change permissions; HostForge then leaves that out.
- **Links to folders** are shown and can be opened, but folder transfers, synchronising and deleting do not go through them.
- **Not included**: transfers straight from one server to another, FTP through a proxy, WebDAV, cloud storage, X11 forwarding, FIDO/U2F keys and sync between devices.
- **Nothing is sent anywhere.** No telemetry and no update check. HostForge connects only to the servers you open.

## 🏗️ Build from source

```powershell
git clone https://github.com/zheerkhalid/hostforge
cd hostforge
cargo build --release
# -> target\release\HostForge.exe
cargo test
```

`scripts\package.ps1` builds the EXE, the portable ZIP and the installer (with Inno Setup 6). The tests start their own SSH, FTP and FTPS servers on 127.0.0.1 and never touch your real servers, keys or `~/.ssh`. They cover password, keyboard-interactive and key sign-in (Ed25519 and RSA, with and without a passphrase), changed host keys, the shell and the vt100 screen, SFTP, local, remote and dynamic forwarding, one-time codes, jump hosts, transfers over all protocols (broken connections, resume, conflicts, hostile file names, changed certificates), synchronising, data files of earlier versions, and that the keychain and history on disk are encrypted.

The icon is drawn in code at build time. The C runtime is linked statically.

## 👨‍💻 Developer

<table>
<tr>
<td align="center" width="140">
  <a href="https://zheer.dev">
    <img src="docs/assets/zheer-logo.png" alt="Zheer Khalid logo" width="110" />
  </a>
</td>
<td>

**Designed and developed by [Zheer Khalid](https://zheer.dev)**

🌐 Website: **[zheer.dev](https://zheer.dev)**  
🐙 GitHub: **[@zheerkhalid](https://github.com/zheerkhalid)**  
🧩 Also by Zheer: **[ServeForge](https://github.com/zheerkhalid/serveforge)**, **[SnapForge](https://github.com/zheerkhalid/snapforge)**, **[PlayForge](https://github.com/zheerkhalid/playforge)**, **[ReelForge](https://github.com/zheerkhalid/reelforge)**, **[UnForge](https://github.com/zheerkhalid/unforge)**, **[KeepForge](https://github.com/zheerkhalid/keepforge)**, **[ShredForge](https://github.com/zheerkhalid/shredforge)**, **[BootForge](https://github.com/zheerkhalid/bootforge)**, **[WireForge](https://github.com/zheerkhalid/wireforge)**, **[TwinForge](https://github.com/zheerkhalid/twinforge)**, **[SpaceForge](https://github.com/zheerkhalid/spaceforge)**, **[RescueForge](https://github.com/zheerkhalid/rescueforge)**, **[FindForge](https://github.com/zheerkhalid/findforge)**, **[HourForge](https://github.com/zheerkhalid/hourforge)**, **[PulseForge](https://github.com/zheerkhalid/pulseforge)** and **[SocketForge](https://github.com/zheerkhalid/socketforge)**

If HostForge is useful to you, a ⭐ on the repo is appreciated.

</td>
</tr>
</table>

## 📄 License

MIT © 2026 [Zheer Khalid](https://zheer.dev). See [`LICENSE`](LICENSE).

<div align="center">
<sub>Built with 🦀 Rust and ❤️ by <a href="https://zheer.dev">zheer.dev</a></sub>
</div>
