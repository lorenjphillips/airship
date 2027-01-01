# Mac feed and Chat read checks

These are command and tree construction counts expected by the synthetic harnesses.
They exclude sidebar rendering and independent timer ticks.

| Scenario | Previous work by source inspection | Regression check |
| --- | --- | --- |
| P11 · 20 batches of two heartbeats after both hosts report | 40 health passes and 80 completion trees | 20 health passes and zero additional trees |
| P12 · Launch while two hosts report their first framework identities | Three local describes | One local describe |
| P13 · Open a blocked Chat and receive a new fingerprint | Two entry reads could race, followed by one change read | One entry read and one change read |

## Feed health

Each line keeps its position and reconnect checks. The store records beats as they
arrive and checks freshness after the batch. A final snapshot counts as one delivery
even when it contains several hosts. Health ticks reuse the orchestrators and their
running lane counts until units or the lane roll change. They resolve machine labels
at notification time. `AppDataHarness` moves a remote lane out of an orchestrator,
renames the machine and advances the clock through staleness, completion and delivery.

## Framework

`framework describe` reads the local framework. The launch read covers initial host
reports. A first local report that disagrees with an already loaded identity triggers
a refresh. Later changes during a read share one pending refresh. Only the final
response can update the displayed framework. `AppDataHarness` holds replies across
a reconnect and a new launch to check command counts and reject obsolete results.

## Chat

The visible live Chat owns the dialog read independently of transcript startup.
Leaving Chat cancels the read and clears its output. Returning or reconnecting can
read the same fingerprint again. A retry after a choice can also read it again.
`DialogHarness` holds the first reply through transcript startup and another through
a thread switch. It also checks mode, visibility, history and conversation changes.

## Accounts across machines

`AccountMachinesHarness` drives the same sign-in models as Settings with synthetic
replies. The sheet orders machines by inventory with the local machine first. It
opens the browser and copies a device code only for the current machine. Closing
the sheet leaves polling with the active models. A different email blocks completion.
The comparison uses the first known signed-in identity before starting, or the first
reported identity in machine order if none was known.

The fixtures use host-tagged rows in `data.hosts` and per-host failures in
`error.details.hosts`. Older services can refuse fan-out, locally or for one remote
machine. Its status is then read alone, and a sign-in starts only after it reports
signed out. Independent reads publish as each machine responds, and each write still
passes that machine’s readiness check. Fan-out calls wait longer than the service’s own
deadline. A missing named account is added before starting its attempt.
A failed background check stays on its machine row and never looks like a failed
sign-in. After an unconfirmed sign-out the login is unknown until the next check.
A partial or uncertain sign-out never triggers another write. Only the operator’s
choice on a busy machine sends `--force`, to that machine alone.
