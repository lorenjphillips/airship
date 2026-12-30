# Mac notifications

The Mac app sorts every service event into one of four classes. The event's `attention` field decides; when an older service omits it, or sends a value the app does not know, `decision`, `blocked` and `restart_giveup` are `needs_you` and everything else is `activity`.

| Class | `attention` | Default | Posts |
|---|---|---|---|
| Needs you | `needs_you` | Banner and sound | At once, marked time-sensitive, and counted on the Dock icon until handled |
| Work finished | `finished` | Banner | When an orchestrator and all its lanes are done, or a lane you started has ended |
| Machine problems | `machine` | Banner | After 5 minutes without a report, or 5 minutes below 15% free memory |
| Lane activity | `activity` | Off | Shown only in the app |

Settings → Notifications sets each class to Off, Banner, or Banner and sound for this Mac, and can pause notifications. While paused, only Needs you gets through, without sound.

## Behaviour

- Every class except Needs you waits 30 seconds, so notices that arrive together become one with a count.
- A notice is withdrawn once its question is answered, its prompt is gone, its unit runs again or is closed, or its machine is back. A grouped machine notice goes when every machine in it is back. Open notices are kept in the app's ledger, so this also works after a restart.
- After launch, wake or an outage over a minute, only open questions, open prompts and ended units are posted. Anything else that happened meanwhile, and anything held back by a pause, is dropped.
- Nothing is posted about the thread open in the focused window.
- Notices are grouped by orchestrator. Titles use the unit name and the machine label, never conversation titles. A generated name such as `lane-0a1b2c3d` becomes "A lane of planner".
- Opening a notice goes to its thread, its question, the closed thread in History, or Settings → Hosts.

## Watched tmux panes

A status request can schedule a background scan of the sockets in `tmux.watch`. Status can return the notifications currently in the store while a scan is in progress. Status and health share one scan per service, with a ten-second cooldown after each scan. Each pass checks up to 16 sockets and inspects up to 40 live unmanaged panes per socket.

The notification writer publishes newly detected prompts to subscribers and advances the revision used by the status memo. The next status read then includes the new notification.

## Decisions

- "Until tomorrow" ends at 8 in the morning, so banners do not return at midnight.
- The offer to evacuate this Mac counts as Needs you, because it is useless after the Mac sleeps.
- A prompt that the service marks `activity` stays off the Dock count until the service raises it to `needs_you`. Turning Needs you off also clears the count.
- The time-sensitive level only breaks through a Focus when the build is signed with Apple's time-sensitive entitlement. Current builds do not have it, so macOS treats these as ordinary notifications.
