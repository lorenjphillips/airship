# Mac picker regression checks

`LaunchHarness` covers UI15, UI16 and UI34–UI36 with synthetic CLI replies.
Run it through `make check-app` on the app check host.

Project Finder reads up to 200 folders without a prefix. A complete page handles
typing locally. For a truncated page, the picker filters cached rows immediately
and waits 180 ms after the latest edit before requesting a nonempty prefix.
Edits during the initial read share that read. Clearing the prefix restores the
base page. Changing directories or machines, leaving path mode and closing the
picker cancel pending work. A cancelled reply cannot publish rows or errors.

Each picker keeps the 16 most recently requested host and directory pairs.
Each pair holds the base page and one prefix page, at most 6,400 folder entries
at the service limit. The harness substitutes a delay callback and changes the
query before selected replies return, so these checks need no wall-clock sleeps.

The shared finder settles selection when availability changes under stable row
IDs. Tab and Backtab consume a changed completion or a section switch and
otherwise leave focus traversal to AppKit. Both caret placements use UTF-16
offsets. History search accepts a query only while idle and when trimming
whitespace and newlines leaves text. The submitted query keeps its original
spacing.
