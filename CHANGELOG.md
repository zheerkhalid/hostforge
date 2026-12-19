# Changelog

All notable changes to HostForge are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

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
