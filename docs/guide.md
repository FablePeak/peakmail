# Using PeakMail

What each part of the window does. Accounts and signing in are in
[accounts.md](accounts.md).

## The message list

Two shapes, switched in Settings → General → Message list or with
`ctrl-shift-l`.

**Detail** is the default: the sender's logo, or a badge with their initials,
then the sender, the subject with its time, and a preview of the body. Unread
mail has a bar at its left edge and its subject in the accent colour. Logos are
the companies' own, asked for once and kept; turn them off in Settings → General
→ Reading.

**Slim** is one line per message, laid out in columns — unread indicator,
sender, subject, attachment, date. Each column can be turned off except the
last one, because a row with no columns is a row with nothing in it.

Rows are grouped by day: today, yesterday, this week, and so on back.

**Selecting and filing.** `ctrl`-click adds a row to the selection, shift-click
and `shift-↑`/`shift-↓` extend a range, `ctrl-a` takes the lot, and every filing
action — archive, trash, read, flag — works on the set. Dragging any of it onto
a folder in the sidebar moves it there; mail cannot cross accounts, because
IMAP has no move between servers and a copy uploaded under a different identity
is not what dragging a row looks like it does. `ctrl-z` puts the last move back.

Row height is arithmetic on the density and the preview rather than a stored
number, because the list needs a fixed height to decide which rows are on
screen, and a second copy of that number is a second thing to keep in step.

### Composing

**A composer is a window of its own.** Writing a message is not a mode the
mailbox enters — it is a second thing you are doing, usually while looking at
the first. A panel over the list means you cannot read the message you are
answering, cannot start a second reply, and cannot put the draft on another
display, and people do all three constantly.

So each draft gets a real window with the system's own title bar, titled with
its subject as you type it.
Answering the same message twice brings the window that is already open forward
rather than opening a rival draft. Escape and `ctrl-w` save and close, and
quitting saves every open one.

The body is set in **monospace**, because this *is* plain text: what is typed
is what arrives, and a proportional face hides the alignment, the quote markers
and the wrapping the recipient will actually see. Plain-text mail is rendered
the same way in the reader, for the same reason — a message laid out by hand
with dashes and spaces has no other layout to lose.

**The page follows the theme.** Only the text is sent, so writing in the dark
theme does not send pale letters to somebody reading on white.

**`ctrl-n` is always a blank message.** A draft closed mid-session is handed back
to the mailbox, as is one left over from a previous session and one whose send
failed — announced in the status bar rather than thrown on screen at launch —
and `ctrl-shift-d` is what picks it back up. That separation matters: New Message
used to hand back whatever was waiting, which meant it could open holding a
half-written reply to a message selected an hour ago, recipients and quote
included. The one command that has to be predictable is the one called New.

**Drafts** in the sidebar lists every message you have not sent yet, newest
first, and is there whenever there is one. Click a draft, or press `enter` on it,
to go on writing. Press **Discard** on it, or `backspace` or `delete`, to delete it: twice, since a deleted draft
does not come back.

A draft is copied to your account's own Drafts folder when you close it, so a
message begun here can be finished on your phone or in webmail. One begun or
changed there is listed here after the next full sync. Discarding or sending
it removes the copy as well.

**Attachments** go on with **Attach** at the top, by dropping files
anywhere on the composer window, or by pasting an image straight from the
clipboard — a screenshot arrives as `Pasted 1.png` rather than as a part the
recipient cannot name. A forward carries the original's files with it, fetching
any the sync was too large to keep from the server first; inline images are left
out, since they belong to the quoted body and are already in it.

The **bytes are read at the moment a file is attached**, not the path
remembered. A draft outlives the state of the filesystem around it: saved on
Monday and sent on Friday, by which time the file may have moved, been deleted,
or been edited into something the sender never meant to send. It is also the
only representation that suits both sources, so a file picked from disk and a
part carried along from a forward stop being distinguishable the moment they
are attached.

The composer shows the **encoded** total, which is about a third
larger than the size on disk — base64 is four characters for every three bytes,
and quoting the smaller number would tell you a 24MB message is fine when it is
32MB on the wire. Past 25MB it says so and nothing else: PeakMail does not know
what the server at the other end accepts, and refusing to send something it
would have taken is worse than letting you find out.

A message with no attachments is rendered exactly as it always was —
`text/plain`, not a multipart envelope wrapped around one part for no reason.

### Signatures

One per account, edited in Settings → Accounts and stored in `accounts.toml`
next to the server details — two accounts are two different people, which is
the whole point of having two. It goes in under a `-- ` line (the trailing
space is load-bearing; without it, other clients see a row of hyphens rather
than a signature) and **above** the quoted text on a reply, because a reply is
read from the top and a signature under the entire history of a thread is one
nobody ever sees.

A composer that opens with a signature, recipients and a quote in it has still
not been written in, so autosave compares the draft against what the composer
opened with rather than against empty.

### Folders

New Folder, from right-clicking an account in the sidebar or with
`ctrl-shift-m`, creates a folder on the server; Rename and Delete are in a
folder's own right-click menu and in the command palette. Nesting is the
account's own delimiter, typed — `/` on Gmail, `.` on a stock Dovecot — read
off the paths sync already brought back rather than assumed.

Each one runs on the server first and only then touches the local store: a
client that writes locally and hopes the server agrees is a client that shows
folders which do not exist. Renaming carries the folders nested inside it, the
way the server's own `RENAME` does. Deleting destroys server-side mail, so it
names the folder, says how many messages go with it, and refuses outright for
the special-use folders (Inbox, Sent, Drafts, Trash, Junk, Archive) that sync
files mail into by role.

### Search

A search covers every folder but Trash and Junk, whichever one is open; open one
of those two to search it, or name any folder with `in:`. The usual ones go by
what they are for as well, whatever the server calls them: `in:sent` finds
Gmail's "Thư đã gửi".
Words match subject, sender and body, quoted and prefix-wildcarded so results
narrow as you type. Accents do not matter: `dang` finds Đặng. The newest 5,000
messages are shown when more than that match. Operators narrow further:

| | | | |
|---|---|---|---|
| `from:ana` | sender name or address | `is:unread` | also `is:read` |
| `to:bo` | recipient, including Cc | `is:flagged` | also `is:unflagged` |
| `subject:"the roof"` | words in the subject | `has:attachment` | carries a file |
| `in:archive` | folder name | `on:23/10/2026` | also `today`, `10/2026`, `2026` |
| | | `after:31/01/2026` | also `after:7d`, `yesterday` |
| | | `before:31/01/2026` | |

A date is a day, a month or a year, day first (`23/10/2026`, `10/2026`) or year
first (`2026-10-23`). `23/10` is the last one there was. Days begin at midnight
where you are. The button in the search field has the usual spans and a calendar;
what it does is write one of these.

The words that were found are marked in the list, in the sender, the subject and
the first lines.

The rule the parser is built around is that **nothing typed into the box is an
error**. An unbalanced quote, a stray colon, a date that is not a date — all of
it comes back as a search that runs. An operator it does not recognise is not
rejected; it falls through and becomes ordinary search text, so `10:30` and a
pasted URL search for what you typed. A mail client that refuses to search
while you are still typing is one you stop typing into.

### Gmail's tabs

An inbox that Gmail sorts is shown in Gmail's tabs: Primary, Promotions, Social,
Updates and Forums. Gmail does the sorting; PeakMail asks it which tab each message
is in as mail arrives, and looks again when you move something there. A message is
in the tab Gmail put it in, so one conversation can have mail in two of them. What has
a star is in Primary as well, wherever else it is, which is how Gmail is set unless you
changed it there.

The number beside the inbox, and on the taskbar, is then the unread conversations in
Primary, as it is in Gmail. **Mark mailbox read** marks the open tab. A search and the Priority
list cover all of them, and so do notifications. To have one list again, turn off
**Show Gmail's tabs** in Settings.

### Around the list

A narrow rail at the left edge holds Mail, Clients once you have added it, and
Settings. The command bar runs across the top of the panes with the buttons
that act on mail; when the window is narrow they shrink to their icons. Every
button dispatches the same action its keystroke does. The flag also *reports*:
it is lit when the selected message is flagged.

### Conversations

In a Gmail account the conversations are Gmail's own. Elsewhere a message joins the one
it is a reply to; the same subject is not enough.

A conversation opens with its older messages folded to a line each and the
newest open. Press a line to open that message, and its header to fold it again.
The button beside the subject opens all of them, or folds all.

## Themes

`ctrl-,` opens Settings. **Notifications** chooses whether new mail and new
versions of PeakMail are announced by the system, and **Updates** checks for a
version, installs it, and says how much of that happens by itself. General → Appearance has three choices: **Light**,
**Dark** and **Use system setting**. A choice applies at once and is written to
`settings.toml`. Surfaces are neutral greys, so the only saturated things on
screen are the ones carrying meaning.

No call site writes a color literal: everything reads the active theme, which
is why adding a theme is one function returning a struct.

## The window

PeakMail opens where you left it. Position, size and whether it was maximized
are written to `settings.toml` when you quit, and restored next launch.

Remembered geometry has to earn its restoration: if it is absurdly small, or
sits on a display that is no longer attached, it is discarded in favour of a
centred default. Restoring a window onto coordinates that no longer exist
leaves you with an app you can hear but cannot see.

If a tiling window manager moves the window as it opens, PeakMail puts it back,
once. When the manager insists, it wins; set PeakMail to float in it.

Geometry is read once at quit rather than tracked per frame — polling the
platform for a window rectangle at 120Hz to catch a value that changes when
you drag would be wasteful. The cost is that a force-kill loses the last move.

## Priority

Off until it is turned on: **Settings → AI → Sort new mail by priority**. The
AI chosen there — ChatGPT or Claude — reads new inbox mail as it syncs and
decides whether it needs you, and what for. Mail somebody is waiting on an
answer to, and mail that wants something done or known soon, gets a line above
the message saying why in a dozen words. Newsletters, receipts and
notifications stay where they were.

Mail that wants an answer comes with three replies already written: a yes, a
no or not yet, and one asking for what you would need to decide. Click one, or
press `1`, `2` or `3`, and it opens in an ordinary composer, addressed and
quoted, to change and send. The model writes; Send is still a key you press.
Where a reply would need a time or a price it was never told, it leaves a
placeholder like `[time]` rather than inventing one.

`p`, or the ★ above the list, narrows any mailbox to what needs you; `shift-p`
puts a message in or takes it out, and the sort is told about that decision
from then on. **Follow-up reminders** are a switch of their own in the same
pane: sent mail that expected an answer and got none comes back above the list
— after three days, unless the chip beside Send said otherwise — with a nudge
written.

What leaves the machine is said exactly: each new inbox message's sender,
whether you were on To or Cc, its subject and its first 1,500 characters,
twelve to a request. Mail from a mailing list, and your own, is sorted by rule
and never sent. The first run reaches back three days, not through the archive.

## Clients

Built in, and off until it is added: **Settings → Extensions → Clients → Add**.
Until then none of it exists — no menu item, no shortcut, no mark in the reader,
and no index kept as mail arrives — so a mail client is all anybody who never
wanted a CRM gets. Removing it puts it away again and keeps the book.

Once added, `ctrl-shift-c` opens a second window: everyone you correspond with,
across every account, with the whole history of each — and, for the ones you
sell to, notes, tags and a place on a board. It opens on whoever the message
you were reading is about, and every message header carries a mark that does
the same: the person, scrolled to and chosen, with a client's stage beside it.
The people button in the rail at the left edge opens it as it was left.

A window rather than a tab, for the reason Settings is one: what you know
about a client is something you check *because of* a message, and a pane over
the mailbox is a pane you cannot check it against.

**Nothing has to be typed in first.** The store keeps a people index — one
row per person per message, written in the same transaction as the message —
so a profile's history is a seek, not a search, and the directory is there the
first time it opens. An existing mailbox fills its index once, in the
background, newest first, in small batches so the rest of the app stays
responsive. Mail that arrives while Clients is not added is caught up on the
next time it is.

**Most people in your mail are not people.** The directory starts with the
ones you have written to, which leaves out newsletters, receipts and
`noreply@` without a rule for any of them. Mail you send only to yourself — a
sign-up or contact form on your own site — is from whoever it is about: the
`Reply-To` address, or the address written in it. Somebody becomes a *client* the
moment you give them a stage, a tag or a note; until then they are only in
your mail. A client can be several addresses, or a whole domain — everyone at
a company.

**The board** is the sale as columns, and a client is on it only once they
have a stage. Cards say what the mail says: *needs reply* when their message
came last, *quiet* when an open sale has gone a fortnight with nothing either
way. Drag a card, or press `[` and `]`; `ctrl-z` puts it back. Edit stages…
adds, renames, reorders and deletes columns. Every book shares one set of
stages until it is given its own — a sign-up list and a design studio do not
sell the same way — and on all books each set is a board of its own, one under
the other. Pick several people in the directory (`ctrl`-click, `shift`-click or
`shift`-arrows) to move them all at once. A book you do not keep clients in can
be hidden; its people leave the lists, and anyone already a client stays.

**People who have never written** come in by import — CSV (Google and Outlook
exports included), vCard, or JSON — each into an account's book, with the
columns guessed and shown for correcting before anything is written.
**Sources** do the same on a schedule: any https address that answers with a
list of people. Point one at an admin route that lists your signups and they
arrive on their own; put `{since}` in the address and only the new ones are
asked for. Tokens are encrypted the way passwords are.

**Writing to a group.** Email… over the directory writes to whoever the list
is showing — a tag, a book, a search, the people picked — and the envelope on a
board column to everyone in that stage. It opens the composer: the same window
as any message, text or HTML, signed, from the book being looked at, with the
To line naming the group and everyone in it listed down the right, a box to
leave each out and their own copy shown on choosing them. Each person gets a
message of their own, addressed to them alone, with `{first_name}`, `{name}`,
`{company}` and `{email}` filled in; `{first_name|there}` says what to write
for somebody whose mail never gave a name. Send asks to be pressed twice. They
go one at a time on one login, a little apart, and stop at the first sign the
server wants them to slow down. The copies are filed in Sent, which is also
what puts each one in that client's history.

Notes, tags and the board live in `clients.db`, beside the mail store and
deliberately not in it. The mail store is a cache of your servers; this is the
only copy of what you wrote, so resyncing or rebuilding mail can never take it
with it. Nothing in it refers to the mail store's row ids — people are named by
address and companies by domain.

## Keys

Modal-ish and vim-flavored, in the sense that your hands stay put.

| | | | |
|---|---|---|---|
| `j` `k` `↑` `↓` | move | `ctrl-k` | command palette |
| `g g` / `shift-g` | newest / oldest | `ctrl-f` `/` | search |
| `enter` | open | `tab` | all / unread / flagged |
| `u` | toggle read | `t` | whole conversation |
| `f` | toggle flag | `ctrl-b` | toggle sidebar |
| `e` | archive | `alt-↓` `alt-↑` | next / prev mailbox |
| `backspace` `delete` | move to trash; in Trash, delete for good | `ctrl-r` | sync |
| `shift-c` | copy sender | `ctrl-,` | settings |
| `ctrl-a` | select all | `shift-↑` `shift-↓` | extend selection |
| `ctrl-z` | undo the last move | `p` | priority mail only |
| `shift-p` | mark priority, or not | `ctrl-alt-p` | formatted / plain body |
| `1` `2` `3` | quick reply | `ctrl-shift-l` | slim / detail list |
| | | `escape` | back out one layer |

In the sidebar — click in it, or press `←` from the list:

| | |
|---|---|
| `↑` `↓` `j` `k` | move between accounts and folders, opening each |
| `→` | unfold, or step into an open folder; on a folder with nothing under it, go to its messages |
| `←` | fold, or step out to the folder or account above |
| `enter` `escape` | back to the message list |

These are the keys on Windows and Linux; on a Mac, `ctrl` is `ctrl`. Every one
of them is an action. That is why the command palette is a
list and not a second implementation of the menu: keystrokes, palette entries
and click handlers all dispatch the same action. Adding a command to
`actions::commands()` makes it reachable three ways with no further wiring.

## The status bar

The app can show its own timings in a status bar while you use it —
`ctrl-alt-b`, remembered between launches. It is off by default,
because a readout nobody asked for is a strip of numbers along the bottom of
every window forever; a client that claims to be fast should be willing to be
measured, not insistent about it.

The **sync progress bar lives there too** — a three-segment bar of what is
queued, what four connections are fetching right now, and what just finished.
It used to sit at the foot of the sidebar, which is always on screen, so every
arrival of mail put a band of chrome under the folder list whether or not
anybody wanted to watch it. In the status bar it costs nothing when the bar is
off, and is there when it is on. What the sidebar still says about a sync is
the pulsing dot on the folder being fetched, which takes exactly the space the
folder's count did.
