# Screenshot drops on macOS

The app opens the source during the drop and keeps a descriptor and scoped
access through preparation. Item providers also start loading during the
drop, and their results are awaited afterwards. The worker checks the size
and draft limits before reading bytes. Ordinary files stay in place when an
independent open identifies the same file. Temporary and item-replacement
files get private copies, and so does any source already inside
ComposerAttachments. Name conflicts preserve the extension and add a unique
suffix.

Apps built with different bundle identifiers share ComposerAttachments but
not their drafts. Each build writes its copies and staging folders to its own
subfolder, `<bundle identifier>.copies`. Older versions saved copies directly
in ComposerAttachments; drafts keep using and releasing those paths.

AppKit writes promises into a fresh directory inside the build's subfolder.
Only the promised file count is available before receipt. The same byte
limits apply before copying from the received descriptor. The staging
directory is discarded even when preparation fails.

Drafts retain private copies, including pasted images, while a send is
pending, queued, uncertain or recoverable. The service reads a local file
only when it delivers the message, so a queued message keeps its copy. The
copy is released when the input is delivered, placed as a draft, cancelled,
or missing from a complete queue snapshot. Removing the attachment or
expiring the draft also releases it.

A launch in flight, the new-thread draft and a chat draft can refer to the
same copy. A file is unlinked only when none of them still refers to it.

In a terminal, only files that need copying count towards the limits. A
temporary file that is readable but over a limit keeps its original path.
Terminal copies must remain usable after insertion because the user decides
when to run the command.

Files can be removed from a new-thread or chat draft while a drop is
preparing. The new files join the list that remains, and files first refused
by a limit are tried again when a removal made room. A file that was attached
at the drop and removed since stays removed, even when the drop included it
again. An attachment warning clears on removal and on launch, and ranks below
every note that explains why Send is unavailable.

`AttachmentSweep` removes copies and staging folders older than 30 days, the
same period as an idle draft. It runs once after launch and after a terminal
drop that needed preparation, at most once an hour even when it refuses to
run, and never on a timer. One sweep looks at up to 10,000 entries and
removes up to 200. It skips every path held by a saved or open draft, a
pending launch or a queued send, and it does nothing when a saved draft
cannot be read. Only regular files and UUID-named
folders directly inside the build's own subfolder qualify, and both that
subfolder and ComposerAttachments must be real directories, so symbolic links
are never followed. Files directly in ComposerAttachments and in another
build's subfolder are never swept, because this build cannot see every draft
that may refer to them.

Run `make check-app` for the non-GUI `AttachmentPreparationHarness`. It
covers capture after the source is gone, queued and delivered sends, shared
ownership during a launch, terminal limits and provider loading.
`AttachmentHarness` covers removal during preparation, the warning, the sweep
and two builds that share the folder; it runs with `./app/Tests/check.sh full`.
