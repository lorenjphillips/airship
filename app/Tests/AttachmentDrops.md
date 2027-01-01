# Screenshot drops on macOS

Issue #550 affects the lifetime of the dropped file. Previously the composer
kept the path after releasing scoped access. Send and the upload CLI could
then reopen a missing or inaccessible screenshot. The decoder also skipped
file promises.

The app opens the source during the drop and keeps a descriptor and scoped
access through preparation. The worker checks the size and draft limits
before reading bytes. Ordinary files stay in place when an independent open
identifies the same file. Temporary and item-replacement files get private
copies. Name conflicts preserve the extension and add a unique suffix.

AppKit writes promises into a fresh directory inside ComposerAttachments.
Only the promised file count is available before receipt. The same byte
limits apply before copying from the received descriptor. The staging
directory is discarded even when preparation fails.

Drafts retain private copies, including pasted images, while a send is
pending, uncertain or recoverable. Removing the attachment, expiring the draft
or confirming a send releases the copy. Terminal paths must remain usable
after insertion because the user decides when to run the command.

Run `make check-app` for the non-GUI `AttachmentPreparationHarness`. It
removes a temporary source before the worker runs, changes the selected
thread, and verifies that the original draft still owns the captured bytes.
