# Changelog

A section here for a version, if there is one, is its release notes;
`scripts/release.sh` posts it verbatim as the release's notes. Without one, the
notes are the commit subjects since the last tag. Write for someone who has the
app and not the source: what changed for them, not which files moved.

## 0.5.1

**Reply from a notification.** The notification of a new message has a Reply button, which
opens the message with an answer begun. It also shows the sender's logo, when PeakMail has
it and logos are switched on.

**What you type stays as you typed it.** Windows was putting other words in place of what it
took for mistakes. Now it only underlines them, and does so in the subject as well. As
before, Vietnamese is left alone.

**Text that is cut off can be read.** Rest the pointer on a name or a subject that ends in
"…" and all of it is shown. On the line under a subject, more of the message is.

**The wheel moves smoothly in a message,** as it did in the list.

**A smaller program.** It is 35 MB instead of 36.5, and does all it did.

## 0.5.0

**Conversations match Gmail's, in mail you already had too.** Some were split in two and
others run together, so the inbox showed more unread than Gmail did. They are sorted out
once, the first time this version checks for mail, which takes a few seconds in a large
mailbox. The list opens faster for it.

**An answer you have not sent stays out of the conversation.** On Gmail, a draft reply was
shown among the messages as if it had gone. It also no longer counts as the answer a
reminder was waiting for.

**An open conversation keeps up.** An answer that is sent, or that arrives, while you are
reading shows up by itself. You had to open the conversation again to see it.

**Reply all to a message of your own** keeps the people you copied under Cc. They
were moved to To.

**`in:sent` finds the Sent folder whatever its name is,** such as Gmail's "Thư đã gửi".
The same goes for the inbox, drafts, archive, trash and spam, in English or Vietnamese.

**Vietnamese is no longer underlined in red** while you write. Windows was checking it as
English. A message in English is still checked.

**Changes to an account show at once.** A new name is in the sidebar as soon as you save,
and a new server, login or address connects again straight away. If the address is of
another mailbox, the mail downloaded from the old one is taken off this computer, after
Save has said how much and you press it again. What is on the server is not touched.

**Smaller things.** In the spam folder the button over a message says Not spam. A sender
has the same letters in the list and beside the message. The offer to load older
mail no longer flashes by when a new message comes in.

## 0.4.5

**New versions are found without starting PeakMail again.** It looked for one once an
hour, and when the network failed at that moment it said nothing and waited another hour.
Now it tries twice more within seconds, and if there is still no answer, again about five
minutes later. A download that breaks off is tried again too. As before, nothing is
installed until you press the button.

**All Mail and unread mail open faster.** With several accounts, the first page of All
Mail takes about a quarter of the time it did, and reading all of it takes much less
memory. In a large inbox with little left unread, showing only the unread mail took up to
two seconds the first time, and is now there at once.

## 0.4.4

**Gmail with an app password.** Pick Gmail when you add an account, press Make an App
Password, and paste the sixteen letters Google shows, with or without the spaces. It
needs 2-Step Verification on your Google account, and the form has a link that turns it
on. Something that cannot be an app password, such as your Google password, is caught
before it is sent anywhere.

**Outlook in one button.** Pick Outlook, press Sign in with Microsoft and approve in your
browser. Outlook.com and Hotmail want IMAP switched on once first, under Settings › Mail
› Forwarding and IMAP. A work or school account may need its administrator to agree.

**New mail shows while an account is still being fetched.** After you added an account,
mail that arrived was not shown until everything older had been downloaded, which for a
large mailbox could take half an hour. It now comes in within seconds. The same goes for an
account you sign in to again after its password was refused, which could take an hour.

**The command list marks what you typed,** with or without Vietnamese accents, and finds
whole words before letters scattered about a name. The chosen command stands out from the
one under the pointer, and the last one is no longer cut off.

## 0.4.3

**Changing tab in a Gmail inbox is lighter.** The tab you press lights up at once, and
opening one takes about a third of the work it did. Only the newest conversations of a tab
are read to begin with; the rest follow when you scroll towards them, select all, go to the
end or turn the order round. Until then the list says how many messages the tab holds.

**The tabs no longer run into each other.** In a narrow list the count of the open tab
was drawn over the tabs beside it. It keeps its place now, and where there is no room for
the other counts, a dot says which tabs have something unread.

**A narrow window is easier to read in.** Letters made for a fixed width, such as
LinkedIn's, are fitted to the window instead of being cut off at both sides. The buttons
over a message stay on one line, and the subject of a conversation has the width to itself
instead of a word to a line.

## 0.4.2

**Your Gmail inbox has Gmail's tabs:** Primary, Promotions, Social, Updates and Forums,
with what is unread in each. The number beside the inbox and on the taskbar is now the
unread conversations in Primary, as in Gmail. If you would rather have one list, turn the
tabs off in Settings.

**Conversations are the ones Gmail has.** PeakMail asks Gmail which messages belong
together. It used to go by the title as well, so that notices arriving under the same one
again and again were put together, and the older ones, unread ones too, were hidden
behind the newest. With other accounts only replies join a conversation now. Mail you
already have is sorted out the first time this version opens: that start takes a few
seconds longer, and the rest is done while you read.

**Rows read as they do in Gmail.** The preview is the opening sentence, where it could be
a bare link or the name of a logo, and the time is when the message reached you, not when
the sender says it was written. In Vietnamese, times are on a 24 hour clock.

**Search by date.** The search field has a button with the usual spans and a calendar to
pick a day from. Typing works as well: `on:23/10`, `after:31/01/2026`, `on:10/2026`.
Days begin at midnight where you are, not at midnight in Greenwich.

**What a search found is marked** in the sender, the subject and the first lines, with or
without accents.

**The number on the taskbar can be read.** "99+" ran over the edge of its mark.

**Fixed:**

- In a narrow window the words of some newsletters stood right against the edge.
- A picture with no name but a `#` had that shown in its place.

## 0.4.1

**Gmail keeps up within seconds.** Mail that arrives, and what you read, archive, move,
star or delete in Gmail or on your phone, shows in PeakMail a few seconds later, in
every folder. It used to take up to half a minute in the inbox and two minutes
elsewhere.

PeakMail now asks Google every two seconds whether anything has changed, and every ten
when no window of it is showing. There is nothing to set up: the sign-in you have is enough. If
Google cannot be asked, or you use an app password, mail arrives the way it did before.
Outlook and other accounts work as they did.

## 0.4.0

**Letters look the way they were sent.** Newsletters, receipts and notices keep their
layout: columns, buttons, tables, pictures in their places, spacing and colours. They
are still drawn by PeakMail itself, without a browser inside it, so they open at once
and nothing in them can run.

**And they follow your theme.** In the dark theme a letter is dark too: white paper
becomes the window's own background and dark words become light, while buttons and
badges keep their colours.

**Senders have their logos,** in the list and above the message, in place of initials.
PeakMail asks for a company's logo once, from the company, and keeps it. Your mail is
not mentioned, and personal addresses are never asked about. Turn it off in Settings →
General → Reading.

**Conversations fold.** Press a message in a conversation to open it, press its header
to fold it, or open and fold all of them with the button beside the subject.

**Notifications show, and open the right message.** They were held back while PeakMail
was the window in front, and now they are not. Pressing one opens the message it is
about, also when that message has moved since, or PeakMail has to start first.

**New mail and changes come sooner.** A message shows in the list as soon as it is
here. What you delete, move, read or flag in Gmail shows in PeakMail within half a
minute for the inbox, and within about two minutes for other folders, instead of four.

**The list reads only what changed.** With a large folder open, a new message or a
deleted one used to have the whole list read again.

**Fixed:**

- The Delete key did nothing after a folder had been pressed.
- With a Vietnamese keyboard program such as VKey or UniKey on, the second of two
  shortcuts in a row, as in `e` `e`, was ignored. Both now count.
- A message could not be dragged to a folder by its avatar.
- After an update PeakMail could write a crash report as the old version closed.
- A new version that was downloaded and not installed was left in the temporary
  folder, sixty megabytes each time. PeakMail clears those away when it starts.
- When an account could not be synced, the log did not say why.

## 0.3.5

**The Delete key deletes.** Only Backspace did.

**A slow server says so.** When Google, or any mail server, takes more than half a
minute to connect or to sign you in, PeakMail stops waiting and says which one did
not answer. It could go on saying "Connecting" for good. And when Gmail slows your
account down on purpose, which it does to one that is asked for too much, the account
is marked in the sidebar and says so.

**Checking for mail asks for what changed, and nothing else.** Every message that came
in, and every one read on another device, had PeakMail compare the whole inbox with
the server's: fifty thousand messages, each time. That is now done once for each
folder, where the server keeps track of changes as Gmail does.

**New mail is at the top, and announced, as soon as it is here,** not after the rest of
the folder has been gone through.

**Fixed:**

- Scrolling fast with a wheel or a touchpad left part of the list empty.
- A message deleted on your phone or in the browser stayed in the list until every
  other folder had been checked too. It now goes as soon as PeakMail knows.
- An empty folder said that its mail was on the way for as long as any other folder
  was being checked.
- A message that came, or was deleted elsewhere, while the connection that waits for
  news was being renewed or was down did not show until the next one.
- A message deleted or moved while its folder was being downloaded came back.
- With a Vietnamese keyboard program such as VKey or UniKey on, two shortcuts in
  a row could delete a message: archiving two with `e` `e` archived one and moved
  the next to Trash. The second key is now ignored, not taken for Backspace.
- Archiving or deleting a conversation held by two of your accounts, from a
  search or the unified inbox, put all of it in one account's folder. Each
  message now goes to its own account's.
- When a message could not be moved or deleted, nothing said so unless the status
  bar was on. It is now said at the bottom of the window.
- A message could not be dragged to a folder: it was let go as soon as the pointer
  left its row.
- After deleting from Trash, the count at the foot of the list still had what was
  deleted in it, as if it were left to download.

## 0.3.4

**Fixed:**

- A message sent to yourself from a Gmail account, and deleted for good soon
  after, stayed in Sent.
- In a narrow window the message was squeezed into a strip, and the bar about
  images that were not loaded had its text cut off. The list and the folders now
  make room, and take their width back when the window is wide again.

## 0.3.3

**Numbers and lists change as you press.** Delete, archive, move, mark as read or
undo, and the message, the numbers beside the folders and the total above the
list all change at once. They used to wait for the work behind them, and
sometimes for the next sync.

**Junk and Trash show how much is in them.** Their number was of unread messages
only, so deleting one you had read left it as it was. Point at the folder to see
how many are unread.

**Less work for your processor.** Dragging the scroll bar of a long list takes
about half of what it did, and typing in the search box takes less as well.
Searches that find little are answered sooner.

**Large folders open sooner.** With messages grouped into conversations, a large
inbox could take a couple of seconds to open the first time after PeakMail
started.

**Fixed:**

- Mail already downloaded whose subject or names showed `��` is put right the
  next time its folder syncs.
- A message moved in a Gmail account could be kept twice, and the folder then
  counted more than Gmail did. The next sync puts that right.
- Messages that were deleted or moved stayed behind in the search index.
- Delete pressed just after another folder was opened could act on the folder
  you had left.

## 0.3.2

**You hear about new versions.** PeakMail looks for one every hour and when you
come back to it, instead of every six hours, and says so in a Windows
notification. The button that installs it stands out at the foot of the folder
list.

**Notifications and Updates in Settings.** Choose whether to be notified of new
mail and of new versions, check for one and install it, and have new versions
downloaded as they are found.

**Less memory.** Pictures in messages you have read no longer pile up. Paging
through 80 newsletters took PeakMail to 400 MB; it is 180 MB now.

**Pictures open in PeakMail.** Press an attached picture, or one in the text, to
see it large, with a button that saves it. On a Mac, Quick Look shows it as
before. Other files are still saved to Downloads.

**Fixed:**

- A picture that is a link, such as the social icons at the foot of a newsletter,
  opens it when pressed, loaded or not.
- The description of a picture that is not loaded ran out of its frame.
- Dragging the scroll bar of a long list quickly left the list blank until you let
  go.
- An account whose settings were lost kept its mail on screen and got no more,
  without a word. PeakMail now says so, and how to sign in again.
- "Load older" did nothing when what was missing was not older. It now says what
  it found, and syncs the folder.
- An inbox that could not be synced is shown as failing rather than up to date.
- Long messages at the foot of the window ran out of their frame, and while one
  was up the buttons in line with it, such as Settings, did nothing.

## 0.3.1

**Drafts follow you.** A draft is kept in your account's Drafts folder as well as
on this computer, so a message begun here can be finished on your phone or in
webmail, and the other way round. The drafts you already have are copied there
the first time PeakMail opens.

**Fixed:**

- While a slow message loaded, the one before it stayed in the reader under the
  new selection. It is taken away after a moment now.
- Some subjects and names showed `��` in the middle of a word, as in "hạn m��c",
  when the sender had cut a letter in two. New mail reads as it was written; mail
  already downloaded keeps the subject it was saved with.

## 0.3.0

**An installer.** Open `PeakMail-Setup.exe` and PeakMail is in the Start menu and
on the desktop. Windows Settings removes it like any other app, and keeps your
mail unless you delete it yourself. The zip is still there for running it without
installing.

**New mail tells you.** A Windows notification says who wrote and about what;
press it to open the message. Unread mail is counted on the taskbar button.

**The app that mail links open in.** Choose PeakMail as the default mail app in
Settings, and a mail address on a web page opens a new message here.

**A drafts list.** Drafts, in the sidebar, holds every message you have not sent
yet. Click one to go on writing it.

**Adding Gmail or Outlook is one step.** Press Sign in, approve in the browser, and
the account is saved under your name there and its mail starts to arrive. The
list says that it is on its way, or why it could not be had.

**A smaller download.** The zip is 14 MB instead of 19, and the program 36 MB
instead of 51.

**Fixed:**

- Signing in to a new account and pressing Save did nothing when the account had no
  name, with only a line at the foot of the form to say so.
- Google signs in even when the box for your mail is not ticked. PeakMail now
  says so instead of failing on every sync.
- An account added while another was syncing waited for the next launch.
- The buttons on a message could stay after the pointer had left it.
- A copy in a folder with other files updates itself too, and leaves them alone.
- A tiling window manager that moves the window as it opens no longer makes it
  forget where you left it.

## 0.2.1

**A roomier, calmer window.** The search shares one row with the window's own
buttons, the message list has more space around it, and the open message is
tinted blue so that it is clear which one you are reading.

**Menus and quick actions on messages.**

- Right-click a message to reply, mark, flag, archive, move, report or delete.
- Point at a message to flag, archive or delete it without opening it.
- Tick messages in the box that takes the place of the sender's badge, or all
  of them with the box over the list.
- Archiving or deleting says so at the bottom of the window, with Undo beside
  it. The message you are reading stays open when another one goes.

**It updates itself.** When there is a newer version, press Update Now at the
foot of the folders: PeakMail downloads it, checks it, and opens again as the new
one. Keep `peakmail.exe` in the folder it came in, with nothing else there. In a
folder with other files it opens the download page instead, so that none of them
are touched. Version 0.2.0 cannot do this yet, so this one is downloaded by hand.

**Pictures at a glance.** Rest the pointer on an attached picture, in a message or
in one you are writing, to see it. A picture still on the server is not
downloaded for this.

**Date groups fold.** Click Today, Yesterday or any other heading to put its
messages away, and again to bring them back.

**Popups made again.** Menus, dialogs, lists of suggestions and the command list
share one look, open softly, and have real buttons. Dialogs have Cancel.
Shortcuts are written as on the keyboard, Ctrl+Shift+N.

**Fixed:**

- The pointer turns into a hand over messages, as it does over buttons.
- Plain-text messages are shown in the window's own font rather than a
  typewriter's, unless they are laid out in columns. So is what you write.

## 0.2.0

**PeakMail.** This is the first version under a new name. It is based on
[wes/spool](https://github.com/wes/spool); everything from 0.1.20 down is
Spool's own history, kept as it was written.

**It runs on Windows.** Passwords and sign-ins are encrypted to your Windows
account, and your mail and settings live in the usual Windows folders.

**A new look.** A command bar across the top, folders on the left, messages
with the sender's badge and a preview, and a reading pane made of cards, in a
light and a dark theme. It is drawn by Longbridge's Native Shell instead of
gpui.

**English and Vietnamese.** Choose in Settings → General → Appearance; the
change shows at once.

**Outlook.** Outlook.com and Microsoft 365 accounts sign in through the browser,
as Gmail does. Outlook.com needs IMAP turned on first, in its own settings.

**Fixed:**

- Folder names with accents, such as Gmail's in Vietnamese, are shown as written
  instead of as `Th&AbA- r&AOE-c`, and a folder can be given one.
- A new account's first sync brings in the newest mail first.
- A Gmail conversation shows each message once, not once for every folder it is
  in.
- Changing a message while a Gmail folder was still downloading could make the
  next sync skip the part not downloaded yet.
- Saving every attachment at once no longer leaves the first one at `Saving…`.
- Saving or previewing attachments works on a conversation whose newest message
  has none, instead of saying there is nothing to save.
- Turning the list's order round opens the message now on top, rather than
  leaving another one beside it.
- The descriptions in the AI settings wrap instead of running off the window.
- Searching looks in every folder, as the search box says, rather than only in
  the one that is open. A message kept in several folders is found once, and
  deleted mail and spam only when their folder is open or named with `in:`.
  A result that is deleted or reported as junk leaves the list at once.
- `in:` takes a folder's name as it is shown, and a search typed without
  accents finds `đ` as well: `dang` finds Đặng.
- Searching a large mailbox is faster and holds less in memory. `from:` and
  `subject:` are answered from the index, by whole words or how they begin, and
  a search brings in the newest 5,000 messages rather than everything that
  matched.
- Replying to or forwarding a message the moment it is selected no longer
  quotes the message that was open before it, or answers that one's people.
- Answering a forwarded message puts `Re:` in front of its `Fwd:`.
- Mail missed because PeakMail was closed half way through a download is
  fetched on the next sync, instead of staying missing.
- A message sent from Gmail, or moved or archived in it, is no longer in the
  folder twice after the next sync.
- Clients finds people and tags typed without accents, and the board searches
  companies and `#tags` as the directory does.
- Undoing an archive, a delete, a move or a junk report undoes it on the server
  too. It only did so here, and the message stayed where it had been sent.
- `Ctrl+Shift+Backspace` discards a draft, and `Ctrl+Shift+C` opens Clients, with
  the caret in a text field too.
- Asking for Cc or Bcc puts the caret in it.
- A reply opens with the caret above the quoted text, not at the end of it.
- Replying to a message you sent is addressed to the people you sent it to, and
  replying to a note to yourself to you; both used to have no recipient.
- Line breaks in a plain-text message are kept: a name under `Regards,` is no
  longer pulled up beside it.
- A first sync that was interrupted carries on in batches rather than asking for
  everything that is left at once.
- Answers written between the quoted lines of an HTML message, and cuts made to
  the quote, now reach everybody. Before, most readers saw the original whole.
- A saved draft that was opened and closed again unchanged is no longer deleted,
  and a message sent as it came, such as a quick reply, is kept if sending fails.
- Undoing a move of a conversation brings all of it back, not only its newest
  message.
- Starring a conversation or marking it read leaves the other flags of its
  messages alone.
- A message to a group is not thrown away without asking when its window or
  PeakMail is closed.
- Saved attachments get names Windows accepts and are marked as coming from the
  internet, so Windows warns before running one.

**Gone:** the web view reader and rich HTML editor on macOS, the animation when
a message is sent, dragging attachments out of the window, and `--bench`.

## 0.1.20

**Clients moves to the foot of the sidebar.** The Clients button now sits next
to the Settings gear at the bottom of the sidebar, the same size and the same
quiet colour, instead of in the toolbar among the buttons that act on mail. It
still appears only once you've added Clients.

## 0.1.19

**HTML signatures arrive formatted.** A signature written in HTML in Settings →
Accounts used to go out as its source code. Now the message carries it as you
wrote it, colours, tables and all, while the text version of the message gets
it as plain lines. That's true even for a message you write in Text mode: it
goes out with an HTML version that is your text exactly as typed, with the
signature formatted in its place. Edit the signature in a message and what you
typed is what goes. The signature box in Settings now scrolls instead of
spilling a long signature over the buttons below it.

**Gmail syncs much faster the first time.** Gmail shows a message in every
folder its labels name, All Mail included, and Spool used to download each of
those copies separately. Now each message is downloaded once and copied into
the other folders it belongs in. Mail you've already synced stays as it is.

**Sync progress you can see.** The message count moves as mail downloads, every
couple of hundred messages, instead of only when a whole folder finishes, so a
large first sync no longer looks stuck.

**A gear for Settings** at the bottom of the sidebar, and the sidebar's folder
icons are drawn by Spool rather than borrowed from your fonts.

**Fixed:** downloading older mail could, in rare cases, fetch the same messages
over and over. Pictures loaded from the web are now kept in memory up to a
limit, instead of for as long as Spool is open.

**Spool for Linux** is in beta. See the
[Linux releases](https://github.com/wes/spool/releases) for the installer.

## 0.1.18

**Use your own Google Cloud client for Gmail.** If signing in with Google
doesn't let you in, or you'd rather your mail went through a Google project you
control, open Settings → Accounts, choose the Gmail account, and click "Use
your own Google Cloud client". Paste the client ID and secret, then press
"Sign in with Google". Each account keeps its own client, and your other
accounts keep using Spool's. [The README](https://github.com/wes/spool#using-your-own-google-cloud-client)
walks through creating a client in the Google Cloud console, which takes
about five minutes.

**Fixed:** if you edited a Gmail account and signed in as a different address,
Save used to bring back the old address's sign-in. It now keeps the new one.

## 0.1.17

**Claude, as well as ChatGPT.** Settings → AI can now use Claude, with an API
key from Anthropic, for everything ChatGPT does in Spool. Use either one, and
choose the model too.

**Priority.** Turn on "Sort new mail by priority" in Settings → AI, and the AI
you chose reads new mail in your inboxes to decide whether it needs you, and
what for. The ★ button above the message list, or `p`, then narrows any
mailbox to that mail; in All Mail, it shows every inbox's. `shift-p` marks a
message as priority or takes it out, and the sort learns to do the same with
that sender's mail. Mail from mailing lists is sorted without being sent to
the AI.

**Quick replies.** With Priority on, mail that wants an answer comes with
three short replies, written ahead of time and shown above the message. Click
one, or press `1`, `2` or `3`, to open it as a reply, ready to change and
send.

**A reminder when nobody replies.** Turn on "Remind me when nobody replies" in
Settings → AI, and Spool watches the mail you send for an answer. If none comes
in 3 days, the AI checks whether you were expecting one. If you were, the
message waits in a strip above the list with a follow-up already written:
Nudge opens it, and Done lets it go. A chip beside Send changes the wait for
one message to 1 day, 3 days, a week, or no reminder.

All three are off until you turn them on, and nothing is ever sent without
you.

**Fixed:** a long message in the composer ran past the bottom of the window
instead of scrolling. Now it scrolls, and keeps the cursor in view as you type.

**Smaller things:**

- The arrows that fold and unfold folders in the sidebar are bigger and
  clearer.
- The ★ and flag buttons above the list no longer move when the message count
  beside them changes.
- The Clients row at the foot of the sidebar is gone; the person button at the
  end of the toolbar opens Clients.
- The + at the end of each account is gone too. To make a folder, right-click
  the account, or choose File → New Folder.

## 0.1.16

Spool is open source, at https://github.com/wes/spool. Releases come from
there now too, and so do updates.

**If you have 0.1.15 or earlier, install this one by hand.** Spool is now
signed by JOE DESIGNS LLC, and older copies only accept updates signed the old
way, so they will not offer it: download it below and drag it over the copy
in Applications. Your accounts, mail and settings stay where they are. Updates
after this one arrive as usual.

**Try it without an account.** A new install opens on a welcome screen that
offers a demo mailbox: 50,000 made-up messages, kept apart from your own mail.
Nothing in it syncs or sends. Use My Own Mail, at the foot of the sidebar,
takes you back out and deletes it.

**A new account syncs straight away.** Saving one in Settings → Accounts now
starts fetching its mail, rather than waiting for the next launch.

**Fixed:** the corner of the message list showed past the rounded edge of the
pane it sits in ([#1](https://github.com/wes/spool/issues/1)).

**Fixed:** the signature box in Settings → Accounts drew its text in black,
unreadable on the dark theme.

## 0.1.15

Spool can be the app that opens email links. Click an address in a browser,
a PDF or another app and a new message opens in Spool, with the address,
subject and anything else the link carried already filled in.

**Making it the default.** A card at the foot of the sidebar offers to
switch, once: Make Default hands email links to Spool, and No Thanks puts the
card away for good. Settings → Accounts → Email links shows which app opens
them now and has the same button, and so does the command palette ("Make
Spool the default email app"). macOS may ask you to confirm the change.

## 0.1.14

Clients: a client book and sales board built from your mail. It is off unless
you add it, and until then nothing about Spool changes.

**Adding it.** Settings → Extensions → Clients → Add. It opens in a window of
its own from the person button at the end of the toolbar, the Clients row at
the foot of the sidebar, or Window → Clients. ⌘⇧C, or the person mark on any
message, opens it on whoever sent that message, or for mail you sent, whoever
it went to.

**Everyone you write to.** Clients lists the people in your mail across every
account, with the whole history of each, and nothing has to be typed in
first. It starts with the people you have written to, which leaves out
newsletters and receipts. Sign-up and contact-form notices your own site sends
you count as mail from the person who filled in the form.

**Notes, tags and a board.** Give someone a stage, a tag or a note and they
become a client. The board shows your clients in columns by stage: drag a card,
or press [ and ], and ⌘Z puts it back. Edit stages… adds, renames, reorders
and deletes columns. Every account shares one set of stages until you give it
its own. ⌘-click and ⇧-click in the list pick several people to move at once.

**Writing to a group.** Email… writes to everyone the list is showing, in the
usual compose window. Each person gets a message of their own, addressed to
them alone, with {first_name}, {name}, {company} or {email} filled in for
them. You can see each person's copy and leave anyone out, and Send asks to be
pressed twice.

**Bringing people in.** Import a CSV file (Google and Outlook exports
included), a vCard or JSON file into an account's book, or give Clients an
https address that lists your sign-ups and it checks it on a schedule.

Your notes, tags and board are kept in a file of their own beside your mail,
so resyncing or rebuilding your mail never touches them.

## 0.1.13

A fix for anyone with several accounts.

**New mail on every account.** With many accounts, some could stop getting new
mail without saying so. New mail in any one account made Spool check every
account at once, and mail that arrived during that check could be left
waiting. Now only the account with new mail is checked, and anything that
arrives mid-check is fetched as soon as it ends.

**Accounts that can't connect.** When Spool can't reach an account's server or
log in to it, the account's inbox shows a red dot where the syncing dot usually
appears. Point at it for the reason. Before, the error showed only briefly at
the foot of the sidebar, if at all.

**Fewer failed logins.** If a server refuses the password, Spool now waits an
hour before trying again on its own, instead of retrying every few minutes.
Repeated failed logins are what get a mail server to block your address. Get
New Mail still tries straight away.

## 0.1.12

Two fixes.

**Writing in HTML.** After a while of typing or moving with the arrow keys,
the editor could start showing odd characters where the caret was, then stop
taking keys properly — selecting or moving could delete text. The arrows,
Home and End, Page Up and Down and ⌘-shortcuts now go straight to the message
being written. ⌘⇧⌫ discards the draft from the HTML editor too.

**Attachments.** Photos sent from Gmail showed a paperclip in the list but
appeared nowhere when the message was opened. They are listed as files again,
as is any image too large to show in the message itself. They are also
included again in a forward and in Save Attachments.

## 0.1.11

A release about speed, measured against Apple Mail and MailMate on the same
mailbox.

**Opening mail.** Clicking a message opens it in about a third of the time it
used to — the same speed as the arrow keys. Long conversations open as fast as
short ones: only the messages you can see are laid out.

**Search.** Results keep up with typing: each keystroke cancels the search for
the one before it, and searching no longer waits behind mail being saved by a
sync. Nearly twice as fast on a large mailbox.

**Launch.** The window and your inbox appear sooner, and a large inbox shows
its first screen before the rest has loaded.

**First sync.** A new account syncs at the same steady rate from start to
finish. Before, it slowed down as the mailbox grew: 250,000 messages took more
than ten minutes, and now take under a minute.

**Memory.** About 40% less, and on a large mailbox it no longer grows as you
search. Spool also sits quieter when idle.

## 0.1.0

The first build anyone else can run.

**Reading.** Three panes, driven from the keyboard: `j`/`k` through the list,
and the arrows through the sidebar — `→` opens a folder, `←` folds it,
`←` from the list jumps back to the mailboxes. Multiple accounts, with an
optional unified view. Full-text search across a quarter-million messages,
conversation threading, and HTML mail shown as the sender laid it out, with
remote images blocked until you allow them. Flags, archive, delete, move and
undo; attachments you can preview, save and download on demand; one-click
unsubscribe where a list offers it.

**Writing.** Compose, reply, reply all and forward, with address pills,
attachments, signatures and drafts that survive a restart. Send as text or
HTML — a reply to an HTML message goes back as HTML, with the original shown
and kept exactly as it was formatted.

**Writing tools.** Sign in with your ChatGPT account (Settings → Writing) to
rewrite, proofread, shorten or change the tone of a draft, or to have one
written from a line like "a welcome email for Sam" — with suggested directions
when you reply. This uses the sign-in OpenAI's Codex app uses; OpenAI does not
offer one for other apps, so it is unofficial and may stop working.

**Extensions.** Spool runs extensions in a sandbox, installed by copying one
into `~/.local/share/spool/extensions` — none come with the app yet. They can
badge and filter the list, add a switch per mailbox, and have their own
settings in Settings → Extensions.

**Updates.** Spool checks for new releases and installs them when you say so,
refusing anything not signed and notarized by its developer.

Requires macOS 13 or later. Universal — Apple silicon and Intel.
