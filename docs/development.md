# How PeakMail is built

For working on the code: how it is laid out, why it is fast, and how to build and
test it. Releases are in [RELEASING.md](../RELEASING.md).

## Building

### On Windows

You need:

- [Rust](https://rustup.rs). The version the project uses is in
  `rust-toolchain.toml` and is installed by itself on the first build.
- [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/)
  with **Desktop development with C++**, which brings the linker and the
  Windows SDK.

```
git clone https://github.com/FablePeak/peakmail
cd peakmail
cargo build --release
target\release\peakmail.exe
```

The result is one file you can put anywhere. Built and tested on Windows 10,
64-bit.

If a build stops with `LNK1104` or `os error 32`, another program is holding
the files, often an antivirus or a sync client. Build in a folder it leaves
alone, such as `C:\dev`.

### Tests

```
cargo test --workspace
```

The extension tests build real WebAssembly components first, so they take
longer than the rest. GitHub runs the same tests, and `cargo clippy`, on every
push to `master` and every pull request.

### Stress testing the message list

The in-memory test checks row identities and selection order through 200,000
rows. It times index construction, 100 key snapshots, sorting and bulk removal.

```
cargo test -p peakmail stress_message_rows -- --ignored --nocapture
```

On Windows with PowerShell 7.4 or later, the following run samples process
CPU (as a percentage of all logical processors), working set and private
memory every 200 ms. It writes a CSV, NSH frame statistics and the synthetic
database to a fresh temporary directory. Short actions can fall between
samples. Use the app's own timings for those.

```powershell
cargo build --locked -p peakmail
./scripts/measure-scroll.ps1 -Messages 100000
```

To exercise the native window without the sampler, run this in PowerShell.
Use a fresh directory because `--demo` replaces its database and companion
address book. Keep the window visible until it closes automatically.

```powershell
$dir = New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid().ToString()))
$env:PEAKMAIL_STRESS_SCROLL = '1'
try {
    cargo run --locked -p peakmail -- --demo 100000 --db (Join-Path $dir.FullName 'demo.db')
} finally {
    Remove-Item Env:PEAKMAIL_STRESS_SCROLL
}
```

This run places all the messages in one inbox with conversation grouping
off. The first line reports the actual list length, capped at 200,000. A
seven-second scroll measures frame cadence. The following phases exercise
large jumps, header redraws, selection, sorting, and searches typed a letter
at a time. For those the log says how long after the last letter the answer was
on screen, and how long emptying the box took. The log also includes row
builds, header builds, mean header construction time and intervals between
NSH frame callbacks. `over25` counts intervals of at least 25 ms. The
Select All line separates the action time from the next frame callback.
Frame intervals include scheduling and display pacing.
They do not measure GPU presentation. Compare runs on the same display and
build profile. The last check issues two conflicting scrolls in a single turn
and verifies that the final request wins.

### macOS and Linux

The code for both is still here, but the interface has not been built or tried
on either since it moved to nsh. The scripts in `scripts/` and
[RELEASING.md](../RELEASING.md) describe how Spool packaged them and have not been
used for PeakMail.

## Layout

```
crates/core     types, threading, HTML→blocks   — no DB, no UI, no I/O
crates/store    SQLite + FTS5, demo mailbox     — the source of truth
crates/net      IMAP, config, MIME parsing      — everything that can hang
crates/ext      the extension host              — wasmtime, no UI
crates/app      the application; src/ui is the layer over nsh, src/i18n the
                Vietnamese wording
extensions/     the SDK, and extensions written with it — built for wasm
```

The split is not ceremony. `core` has no dependency on a database or a UI
framework, so threading and content parsing are testable as pure functions. `net` is quarantined because DNS, TLS and a
server that stops responding mid-FETCH are the things that hang a mail client.

Threading is a cut-down JWZ: messages link by `Message-ID` / `In-Reply-To` /
`References`, with union-find so a parent arriving *after* its children (which
is the normal case over IMAP, since mail arrives newest-first) merges the
conversations rather than splitting them. Subject matching is a fallback used
only when a message carries no reply headers at all — applying it more eagerly
is how clients end up merging every message titled "hello" into one thread.

## How the speed is actually achieved

Three decisions do nearly all of the work. None of them is exotic; the
discipline is in not breaking them.

**1. The list is virtualized.** nsh's `list` knows the row height, so it
builds elements only for the rows on screen. Forty messages and four
hundred thousand cost the same per frame. The rule this imposes on
`message_list.rs` is that a row may not do anything expensive — no scans, no
allocation of the full list, no database access. Everything a row draws is
already in the `Envelope` struct.

[![Scrolling through a PeakMail inbox with 100,000 demo messages](scroll-100k.webp)](scroll-100k.mp4)

[Watch the 60 fps recording](scroll-100k.mp4) · [Run the scroll test](#stress-testing-the-message-list)

The query worker builds the ID index and selection totals once. Select All
shares that snapshot, so mail arriving later stays outside the selection.
The header and footer update separately from the recycled rows.

**2. `render` never touches the database.** Every query runs on a background
thread and writes its result back into the workspace. A slow query can delay a
sync; it cannot drop a frame. Each reload carries a generation number, so a
slow query that finishes after a newer one discards its own result instead of
overwriting fresher data.

**3. Work happens once, at the right time.** Snippets are computed at ingest,
not at paint. Message bodies are parsed into blocks when opened, not per
frame. Flag changes update the in-memory envelope first so the row repaints
immediately, and persist in the background.

The store is SQLite with an FTS5 index over subject, sender and body. The
index is *contentless* — it stores postings, not a second copy of every
message — which keeps a six-figure mailbox's index small enough to stay in the
page cache.

## Rendering HTML mail

There is no embedded browser. `crates/core/src/page` reads a letter the way a
browser would, as far as mail uses one: `dom.rs` makes the tree, `css.rs` reads
its style sheets, `style.rs` works out what each element looks like, and
`build.rs` turns that into boxes, texts, pictures, lines and grids for one
width. The app's `page_view.rs` makes those with the same native views and the
same text system as the rest of the window. A paragraph is one piece of text
with styled runs, which is what makes wrapping work and long messages cheap to
scroll. Nothing in a letter can run.

Widths, columns, tables, padding, borders, rounded corners, backgrounds,
buttons and media queries for narrow screens are kept. What is not: positioned
layers, animations, forms, fonts to download, and SVG inside the letter.

What is quoted, written as plain text, or taken apart for search and replies
goes through the older reader in `html.rs`, which gives a flat list of blocks.

The HTML part is what you see. Mail carries both bodies and the plain one is a
lossy transcription of the other, usually automated, with the links torn out.
`ctrl-alt-p` switches to it for the senders whose HTML is a mess, and the reader
says which one it is showing when there was a choice.

**What the sender hid stays hidden.** Marketing mail opens with a preheader —
the teaser the inbox list shows — in a `display:none` container, followed by
hundreds of `&shy;` and `&zwnj;` entities padding the preview out so the client
does not show the body instead. Both are handled: elements marked
`display:none`, `visibility:hidden`, `mso-hide:all` or `hidden` are skipped
with their subtrees, and the invisible padding characters are decoded and then
dropped, so a newsletter does not open by saying the same sentence twice.

The hidden check is deliberately narrow. `font-size:0`, `max-height:0` and
`opacity:0` also appear on ordinary wrapper elements where they control
whitespace rather than visibility; treating those as hidden blanks the whole
message, which is exactly what a broader first attempt did to a real
newsletter.

A joiner is dropped only where it is padding, never between two visible
characters — `👨‍👩‍👧` stays one emoji and Persian and Indic words keep the
ZWNJ inside them.

The hidden check reads *attributes*, not the text of the tag. `hidden` is a
word that turns up in CSS — `overflow: hidden` is on the rounded-corner card in
most transactional mail — and finding it inside a `style` value once hid entire
messages.

**Tables are the reason mail looks the way it does.** Almost every newsletter
and receipt is built out of nested layout tables, so rendering all of them as
grids turns mail into a spreadsheet, and rendering none of them loses every
receipt. The parser decides per table: an explicit `<th>` is the sender saying
"this is a table" and settles it; without one, it takes at least two consistent
rows two columns wide with a single block per cell. Anything else is
scaffolding, unwrapped so its contents flow normally. A one-cell wrapper
disappears; the receipt nested three levels inside it does not.

Rows whose cells are all empty are dropped before any of that — mail draws bar
charts as table cells with a height and a background and no content, and
rendering those as blank grid lines claims the sender mailed an empty row. And
a layout row of short cells reads as one line, because those cells sat side by
side: stacking them turns a band of stats into a column and a chart's day axis
into seven paragraphs each saying one letter.

**The sender's colours are kept, and turned over in a dark theme.** In the light
theme a letter is on white, in the colours it was sent in. In a dark one what
is white or nearly so becomes the window's own background, dark words become
light, and a colour that says something keeps its hue: a green `RESOLVED` badge
stays green, a brand's blue button stays blue. Every pair is then judged by its
contrast, which must not be less than the sender's readers had, up to the WCAG
AA ratio. A dark logo with nothing behind it is put on a light plate.

**Images arrive two ways, and the difference is the whole design.** An image
attached to the message is already on disk, so it is decoded when the message
opens and drawn like any other content — `cid:` references are resolved against
the parts stored during sync, capped at 2 MB each, and only kept when the HTML
actually points at them.

An image the message *points at* costs a request to a server the sender chose,
and that request is the tracking: a unique URL per recipient is how open
detection works. So remote images are blocked, and the reader gets a bar
saying how many were withheld and what loading them would tell the sender.
Consent is per message and never inferred. Nothing fetches from a render pass —
only a click starts a request. Images declared at a couple of pixels are
dropped outright rather than drawn as boxes, which is what a tracking pixel and
a table spacer both are.

A blocked image draws a compact placeholder when it has alt text worth reading,
and nothing at all when it does not — a sliced banner is forty unnamed images,
and forty identical boxes are worse than the gap they would leave.

SVG in a letter is deliberately not rendered: it is a document format with
scripting and remote references, and displaying one from a stranger is a
different decision than displaying a bitmap.

The trade is that a letter made for one particular browser can differ in small
things. In exchange, opening a message is instant, nothing in it phones home
unasked, and there is no engine that can execute what a stranger sent you.

**Senders' logos** are the one thing asked for without a click, and never from
the letter. `crates/net/src/logo.rs` looks up the logo a company publishes for
mail (BIMI, a DNS record) and, failing that, its website's icon, and only for a
domain whose own policy (DMARC) has mail in its name that is not from it
quarantined or refused. It asks once for a company, not for a message, says nothing about the
reader, and keeps the answer beside the mailbox for weeks. Freemail addresses and
Junk are never asked about. **Settings → General → Reading → Sender logos** turns
it off. A published logo is an SVG: it is drawn to a bitmap once, by a renderer
that runs no scripts and loads nothing.

## Extensions

Extensions are WebAssembly components. `crates/ext` loads them, calls them off
the UI thread, and hands the app plain data; `extensions/sdk` is what one is
written against in Rust.

**Where it stands.** End to end, in the window. An installed extension's
commands are in the palette and take the keystroke their manifest asks for
where the app has not already claimed it; its badges are on list rows and its
banners above the open message; its panel is a section of the sidebar; and it
is called with new mail as each sync commits it. `cargo test -p peakmail-ext`
builds `extensions/inbox-stats` into a real component and drives all four
surfaces; `cargo test -p peakmail` loads the real `extensions/spam-scorer` through
the app's own store and draws the panel it describes.

What is not there yet: the settings pane shows every declared setting and
whether it has a value, but you edit `config.toml` to change one; switching an
extension off is written immediately and applied at the next launch; and there
is no effect for "ask me about this message again", so a decoration computed
before a verdict existed is refreshed on the changes the window can see rather
than when the extension knows something new.

**Two rules shape the whole design.**

*The host renders; the extension describes.* Nothing in the API hands an
extension a drawing surface. The interface stays
responsive by never letting arbitrary code run while it is being drawn — so an
extension returns a description of what it wants shown and the host draws it,
on its own schedule, from data already in memory. Decorations are computed in
the background and cached, so a list row drawing a badge is a map lookup.

*Reads are imports; writes are effects.* An extension calls the host to find
things out, but changes come back as a list of values the host applies itself.
That is what makes a change auditable, orderable, refusable and — eventually —
undoable, none of which survive letting an extension reach into the store.

**What it can do.** Contribute commands to the palette and the keymap; run rules
over new mail; put banners on a message and badges on a list row; contribute a
panel, described as a tree the host draws.

**What it is told.** An extension declares its settings in the manifest and the
host carries the values to it — from `config.toml` beside the manifest, into the
extension's own key/value store, under keys it may read and may not write. There
is no other way an API key could get in: WASI is linked empty, so there is no
environment and no filesystem, and nothing in the UI vocabulary accepts typing.
A required setting with no value stops the extension loading and says which key
and which file, rather than failing on the first request.

One honest gap: `config.toml` is plain text, unlike the account passwords above,
which go to the keychain. Routing a setting marked `secret` through the same
keychain is the obvious next step and is not done yet — an extension that can
read its own key can send it anywhere its manifest lets it reach, so this buys
less than it looks like it does, but "less" is not "nothing".

**What holds it.** Every call runs under a deadline enforced by wasmtime's epoch
interruption, so an extension in an infinite loop is stopped rather than waited
for — there is a test that does exactly that. Linear memory is capped. WASI is
linked and linked *empty*: no preopened directories, no environment, no sockets.

**Capabilities** are declared in `peakmail.toml` and enforced before the extension
starts: the host reads the component's imports and refuses to instantiate one
that reaches for something its manifest never asked for. The set is small
enough to show someone — read mail, file mail, draw, notify, keep settings, talk
to one named host over https.

```toml
[extension]
id = "inbox-stats"
api = "0.1"
capabilities = ["read-mail", "ui", "notify"]
hooks = ["messages", "decorate"]

[[commands]]
id = "summarise"
title = "Summarise unread mail"
```

The API is versioned as a WIT package — `crates/ext/wit/peakmail.wit` is the whole
contract, and it is the file to read. A component built against 0.1 keeps
working against every 0.1.x host; anything else is refused by name rather than
trapped halfway through a call.

To build the example and copy it where the app will look:

```
scripts/build-extension.sh
cp -r target/extensions/inbox-stats ~/.local/share/peakmail/extensions/
```

Then open the settings window (⌘,) and look at **Extensions**: what is
installed, what each one is allowed to do, what it still needs, and anything
that would not load.

There are two of them. `inbox-stats` is the small one that touches every
surface. [`spam-scorer`](../extensions/spam-scorer/README.md) is a real one: it
scores and classifies mail with [Jev](https://docs.typesafe.ai), TypeSafe's
System One model, which answers typed questions — a level on a scale, an option
from a set, a probability — rather than returning text to be parsed. Three
questions go out per message in one request: how unwanted it is on a five-level
scale, what kind of message it is, and whether the sender is pretending to be
someone else. It badges rows and banners the reader and never moves your mail;
filing is a command you run by name.

[extensions/README.md](../extensions/README.md) is how to write one.

## Where agents plug in

This was designed with the agent layer in mind, and the seams are already
there — but no agent code is written yet, and none is stubbed. What exists:

- `Flags::TRIAGED` — a flag bit reserved for "an agent has looked at this".
- `Store` is `Clone` and thread-safe; an agent runs on the background executor
  exactly as sync does, with no new plumbing.
- `Store::envelopes` with `Scope` and `Query` is already the retrieval API an
  agent would use to select what to act on.
- Actions are the natural tool surface. An agent that can dispatch `Archive`
  or `ToggleFlag` gets the same code path a keystroke does — including the
  optimistic UI update — rather than a parallel mutation path.

Composing and sending, which this section used to name as the honest next
step — an agent that can triage but not reply is half a feature — are built
now, so nothing stands in front of it but the agent itself.

## What changed from Spool

- **Windows.** Passwords and sign-ins are encrypted to your Windows account
  (DPAPI). Settings live in `%APPDATA%\peakmail`, mail in
  `%LOCALAPPDATA%\peakmail`.
- **The interface.** Rewritten from gpui to nsh with a new layout: a command
  bar, folders on the left, three-line messages with sender badges, and a
  reading pane made of cards.
- **Two languages.** English and Vietnamese, switched in Settings → General →
  Appearance without a restart. It follows Windows until you choose.
- **Not carried over.** The macOS web view reader and rich HTML editor, the
  send animation, dragging attachments out of the window, and the benchmark
  harness.

## Caveats

- **An HTML message is written as text**, with the same marks for bold, lists
  and links.
- **Gmail is asked, not only waited for.** `IDLE` on Gmail speaks twenty to
  thirty seconds late, and only of the inbox. So `crates/net/src/gmail.rs` also
  asks the Gmail API what has changed since a point it remembers: every 2
  seconds while a window is showing, every 10 while none is, over one
  connection that stays open. That is only the signal; the watcher in `idle.rs`
  fetches over IMAP as before. An account that signed in with an app password,
  or whose Google Cloud project has the Gmail API off, is left with `IDLE` and
  a look at the other folders every two minutes, as is any other server.
- **Changes made elsewhere arrive with a sync.** Each sync of a folder asks for
  the flags of the messages already here, so one read, archived or deleted on
  your phone is marked or removed here too. A change made here that has not
  reached the server yet wins over the server's answer.
- **Drafts are kept in the account's Drafts folder too.** The one on this
  computer counts; each changed version of it is filed on the server, and the
  copy it replaces is removed once the new one is there. A draft rewritten,
  sent or discarded elsewhere is replaced or removed here by the next sync of
  that folder, unless it was changed here as well: then both are kept. One
  written elsewhere is edited as text with marks, so formatting the marks
  cannot say is lost if it is changed here.
  `cargo run -p peakmail-net --example draft_probe` tries all of it against
  the real server, with one draft of its own.
- **A permanent delete cannot be undone.** Deleting out of the Trash removes
  the row, its body and its attachments; everywhere else delete means move to
  Trash, which undo covers.
- **A tiling window manager has the last word.** If one moves the window as it
  opens, PeakMail puts it back where it was saved, once. A manager that moves it
  again keeps it; set PeakMail to float there.
- The demo mailbox is deterministic: the same size always gives the same mail.
