# Screenshot drops on macOS

The app opens the source during the drop and keeps a descriptor and scoped
access through preparation. Item providers also start loading during the
drop, and their results are awaited afterwards. The worker checks the size
and draft limits before reading bytes. Ordinary files stay in place when an
independent open identifies the same file. Temporary and item-replacement
files get private copies, and so does any source already inside
ComposerAttachments. Name conflicts preserve the extension and add a unique
suffix.

AppKit writes promises into a fresh directory inside ComposerAttachments.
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

Run `make check-app` for the non-GUI `AttachmentPreparationHarness`. It
covers capture after the source is gone, queued and delivered sends, shared
ownership during a launch, terminal limits and provider loading.
