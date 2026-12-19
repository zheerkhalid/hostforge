# Changelog

All notable changes to HostForge are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [1.0.1] - 2026-12-19

Security and correctness fixes from an independent review.

### Security

- **Paste**: a bracketed paste can no longer end bracketed mode early. 1.0.0 removed the
  end-of-paste marker only once, so a nested marker (`ESC[20ESC[201~1~`) was re-formed and the
  rest of the clipboard ran as typed commands. All ESC characters are now dropped inside a
  bracketed paste.
- **Paste**: pastes that would run a command or act as keys are confirmed first. 1.0.0 asked only
  for a line feed, so a paste with a carriage return alone, Ctrl+C or an escape sequence was sent
  at once. The context-menu Paste follows the same rule, and the preview shows control characters
  as `^X`.
- **Command history**: input counts as echoed (and is recorded) only if it appears right before
  the cursor. 1.0.0 accepted it anywhere on the line, so a hidden answer (`read -s`, a prompt
  without the word "password") that matched a word of the prompt was saved. Long commands that
  wrap onto a second row are now recorded correctly.
- **Command history**: snippets and history entries sent to a tab are recorded only for saved
  hosts with history turned on, as typed commands already were. In 1.0.0 they were also recorded
  for quick-connect hosts.
- **Auto-lock**: the idle time is now checked before the frame's input is counted. In 1.0.0,
  after the window was minimized or in the background, the first focus or mouse event on return
  reset the timer, so the keychain never locked. Locking now also closes open dialogs and the
  host editor, which can hold a password or key being typed.
- **SFTP download**: names that Windows would treat as another name are refused: trailing dots or
  spaces (`a. ` would overwrite `a`), device names (`CON`, `nul.txt`, `COM1`), the characters
  `<>"|?*` and control characters. They were already refused if they held `..`, `\` or `:`. Inside a
  downloaded folder, unsafe names and links are skipped and counted, and the rest of the folder still
  downloads. In 1.0.0 the first unsafe name stopped the whole download.
- **SFTP**: downloads and uploads ask before they replace an existing file or folder.
- **Known hosts**: host names that could be read back as a different host or port (commas,
  brackets, spaces, wildcards) are refused before connecting and are never stored.
- **Host key prompt**: the dialog names the server whose key it shows. Behind a jump host, 1.0.0
  showed the target's name next to the jump host's address.
- **Import**: key files on network paths (`\\server\share\key`) named in an OpenSSH config or a PuTTY
  session are not opened. Reading one would make Windows send the user's sign-in hash to that
  server.
- **Secrets in memory**: copies of keychain keys handed to connections, and the keychain copy
  used for a backup, are wiped when they are dropped. Imported key files are read into wiped memory.
- **Backups**: a backup file can ask for at most 1 GiB and 16 passes of Argon2id (4 GiB and 64
  before), so a crafted file cannot hang the window.
- **Terminal titles**: bidirectional override characters are removed from titles set by the server.
- `--selftest` trusts only the host key of the test server it starts itself.

### Fixed

- A tab closed while still connecting or signing in now drops its connection at once. Before,
  a server that stalled kept the connection open in the background.
- A damaged `hosts.json` or `settings.json` is kept as `*.damaged`, and a notice is shown. Before,
  the next save replaced it with an empty list.
- Scrollback is limited to 50,000 lines per tab (200,000 before, about 1 GB for a busy tab), and
  values edited by hand in `settings.json` are pulled back into range.
- Downloading a symbolic link that you picked downloads its target. In 1.0.0 it did nothing.
- Exporting a private key writes the public key to `<file>.pub`. Before, it replaced the file's
  extension and could overwrite another file, such as `deploy.pub` for `deploy.key`.
- Quick connect accepts `ssh user@host`.

## [1.0.0] - 2026-12-19

First release.

### Added

- **Hosts**: save servers with an address, port, user name and sign-in method (password, key, or
  SSH agent: Pageant or the Windows OpenSSH agent). Organise them with groups, tags and colour
  labels, and find them with search. Double-click a host to connect. Type `user@host:port` in the
  search box to connect without saving.
- **Jump hosts** (like ProxyJump), chained up to four deep, and a keep-alive setting for each host.
- **Terminal**: a full vt100/xterm terminal with 256 and true colours, the alternate screen,
  mouse reporting, bracketed paste, scrollback, resizing, selection, copy and paste, and wide
  characters, so programs such as vim, htop and nano work. Copy on select and right-click paste are
  options. Choice of font and size, and four colour schemes.
- **Tabs and split panes**: many connections side by side, with reconnect, duplicate, rename,
  and a colour stripe that matches the host's label.
- **Command history** for each host, kept from the commands you type in HostForge. Search it,
  click to paste a command, double-click to run it. It is stored encrypted, can be turned off
  per host, and can be cleared. Lines typed at password prompts are never recorded.
- **Snippets**: multi-line commands that run in the current tab or in every connected tab.
- **Keychain**: passwords, keys, history and snippets are encrypted with Windows DPAPI, with
  an optional master password (Argon2id and XChaCha20-Poly1305) and auto-lock. Generate
  Ed25519 or RSA keys, import OpenSSH and PuTTY keys, and copy the public key or a ready-made
  install command.
- **Known hosts**: strict host key checking with HostForge's own list. The first connection
  shows the fingerprint for you to confirm. A changed key stops the connection with a clear
  warning, and HostForge never accepts a changed key by itself.
- **SFTP file panel** next to the terminal: browse, upload (including by dragging files from
  Explorer), download, rename, delete and create folders, with progress and cancel.
- **Port forwarding**: local (-L) and remote (-R) rules that start on their own or together
  with a host's terminal.
- **Import** from an OpenSSH config file and from PuTTY saved sessions, only when you click
  Import.
- **Encrypted backup**: export everything to one password-protected file and restore it on
  another PC.
- `--demo` mode with invented servers, `--selftest`, portable mode, and an installer that
  needs no administrator rights.
