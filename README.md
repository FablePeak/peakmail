# PeakMail: a fast, native email client for Windows

[![CI](https://github.com/FablePeak/peakmail/actions/workflows/ci.yml/badge.svg)](https://github.com/FablePeak/peakmail/actions/workflows/ci.yml)

PeakMail is a free, open source desktop email client for Windows, for Gmail,
Outlook and any IMAP account. It is written in Rust with native controls, not
Electron, so it opens at once, searches a large mailbox as you type, and works
offline.

**[Download for Windows](https://github.com/FablePeak/peakmail/releases/latest/download/PeakMail-Setup.exe)** ·
[What is new](CHANGELOG.md) · [Using PeakMail](docs/guide.md)

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshot-light.png">
  <img alt="PeakMail's window: accounts and folders on the left, the message list with sender badges and previews, and a conversation open in the reading pane" src="docs/screenshot.png">
</picture>

## What it does

- **All your accounts in one window.** Gmail, Outlook and any IMAP server, with
  one inbox for all of them if you like.
- **Search as you type** through everything, with words such as `from:` and
  `is:unread`.
- **Conversations, drafts, signatures and attachments**, with Undo after you
  archive or delete.
- **Mouse or keyboard.** Every command has a key, and `Ctrl+K` finds the rest.
- **At home on Windows.** New mail notifies you, unread mail is counted on the
  taskbar, and PeakMail can be the app that mail links open in.
- **Your mail stays on your computer.** Passwords are encrypted to your Windows
  account, and pictures from the web are not loaded until you say so.
- **Optional extras:** a client book built from your mail, writing help from
  ChatGPT or Claude, and extensions.
- **English and Vietnamese**, light and dark.

## Install

Download [PeakMail-Setup.exe](https://github.com/FablePeak/peakmail/releases/latest/download/PeakMail-Setup.exe)
and open it. It is not signed yet, so Windows may say "Windows protected your PC"
the first time: choose **More info**, then **Run anyway**.

It updates itself when you press **Update Now**, and Windows Settings removes it
like any other app. To look around without an account, choose the demo mailbox on
the first screen. There is also a
[zip](https://github.com/FablePeak/peakmail/releases/latest/download/peakmail-windows-x86_64.zip)
that runs without installing.

## More

- [Using PeakMail](docs/guide.md): every feature, and the keys
- [Accounts and signing in](docs/accounts.md): Gmail, Outlook and other servers
- [How it is built](docs/development.md): the code, building it, writing extensions
- [What is new](CHANGELOG.md) in each version

## License

MIT, see [LICENSE](LICENSE). PeakMail is based on [wes/spool](https://github.com/wes/spool) by Wes Edling,
used under the same license, and drawn with Longbridge's
[Native Shell](https://github.com/longbridge/nsh).
