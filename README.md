# Pact

A shared, opt-in screen-time tool. On Windows it currently has:

- **Night mode:** at the agreed hours the PC warns, then locks, and keeps
  locking until morning.
- **Daily budgets:** groups of apps share a daily allowance, with warnings, a
  grace period, and then the apps are closed for the rest of the day.

It's meant to make impulsive bypassing hard, not to be tamper-proof.

## Parts

| Part | Runs on | Role |
|---|---|---|
| `pact-core` | everywhere | Schedule rules and signature checks |
| `pact-agent` | every device | The shared agent: rules from the server or a file, counting, warnings, closing apps, night locks, reports |
| `pact-linux` | a Linux desktop, as the user | `pact-agent` for X11: window in front, idle time, closing, notifications, locking |
| `pact-admin` | the approver's machine | Holds the private key, signs configs and removal tokens |
| `pact-service.exe` | the PC, as SYSTEM | Keeps helpers alive, guards the config, carries out removal |
| `pact-helper.exe` | the PC, in each logged-in session | Warns and locks |
| `pact-setup.exe` | the PC, as administrator | Installs, applies configs, removes, shows status |
| `pact-server` | the VPS | Accounts, rules, requests, device reports; signs configs |
| `pact-web` | the browser | The dashboard, in Rust (Dioxus), served by `pact-server` |

The PC only has the public key, so it can check a config but can't create one.

## Build

Needs the Windows linker once: `sudo apt install gcc-mingw-w64-x86-64`.

```sh
cargo test --workspace
cargo run -p pact-admin -- keygen keys   # once; back up keys/pact.key
scripts/build-windows.sh                 # writes dist/
```

The public key is built into the programs, so **losing `keys/pact.key` means you
can't sign changes for installed PCs**, and using a new key means rebuilding and
reinstalling. Never copy `pact.key` to the PC.

## Use

A night window can name the devices it applies to, such as
`"devices": ["Gaming PC"]` (the names on the dashboard's Devices page).
Without that list it applies to every device. A device takes its name from the
server; until it knows it, it applies every window. The Windows programs
currently in `dist/` refuse configs with a device list, and keep the last one
they accepted.

Set the agreed hours in a copy of `examples/night.json`, then on your machine:

```sh
cargo run -p pact-admin -- sign keys/pact.key night.json night.signed.json
```

Copy `dist/` and the signed file to the PC. In a terminal opened as administrator:

```bat
pact-setup install night.signed.json
pact-setup status
```

**To change the schedule,** increase `version`, sign again, and run
`pact-setup apply night.signed.json`. An older or unsigned config is refused.

## Daily budgets

`examples/budgets.json` shows a config with groups. Each group has:

| Field | Meaning | Default |
|---|---|---|
| `name` | Shown in messages and totals | required |
| `apps` | Program file names, as Task Manager's Details tab shows them | required |
| `daily_minutes` | The allowance; `0` blocks the group | required |
| `counting` | `foreground`: while on screen and someone is active. `running`: whenever open, for things watched without touching the keyboard | `foreground` |
| `warn_minutes` | Warnings before the allowance runs out | `[15, 5]` |
| `grace_minutes` | Extra minutes after the limit before closing, such as to finish a match | `0` |

And for all groups:

| Field | Meaning | Default |
|---|---|---|
| `day_starts` | When the daily allowance resets | `04:00` |
| `idle_minutes` | For `foreground`, stop counting after this long without input | `5` |

How it behaves:

- Time counts once per group, however many of its apps are open.
- Budgets are shared between devices: with a server, each device counts the
  others' time for the day too (it hears about it every minute, so the total
  can run over by about a minute per device in use).
- Nothing counts during night mode.
- Time is also kept per program, for the dashboard: the program in use
  (while someone is active), and programs of groups counted whenever open.
  Programs merely running in the background aren't recorded.
- Once the limit plus grace is used, the group's apps are closed, and closed
  again whenever they're relaunched that day.
- Today's totals are in `C:\ProgramData\Pact\usage.json`, and each finished day
  is added to `history.jsonl` in the same folder. `pact-setup status` shows them.
- Windows and Pact programs, such as `explorer.exe`, can't be put in a group.

Check the program names in Task Manager before relying on them. The ones in the
example for League of Legends and Magic Online are my best guess.

**To remove it,** sign a token and use it on the PC:

```sh
cargo run -p pact-admin -- removal keys/pact.key 24 removal.token   # valid 24 hours
```

```bat
pact-setup remove removal.token
```

**To remove it without a token** (the deliberate way out), as administrator:

```bat
sc sdset PactService D:(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)
sc stop PactService
sc delete PactService
rmdir /s /q "C:\Program Files\Pact"
rmdir /s /q "C:\ProgramData\Pact"
```

## Server

`pact-server` holds the accounts, the config and what devices report. It signs
configs itself, so **only you should have access to the VPS**: anyone with a
shell there can read the key and the database. Dashboard accounts are separate.

| Role | Can |
|---|---|
| `approver` | Change the config (the server signs it), approve or reject requests, add users, enrol and revoke devices |
| `member` | See usage, events, devices, configs and requests; propose changes; change their own password |

Set it up on the VPS:

```sh
# The config key: the existing one, so installed PCs keep accepting configs.
scp keys/pact.key vps:/var/lib/pact/config.key
echo 'a long password' | pact-server add-user /var/lib/pact/pact.db you approver
echo 'another long one' | pact-server add-user /var/lib/pact/pact.db him member
pact-server serve /var/lib/pact/pact.db /var/lib/pact/config.key 127.0.0.1:8080 /var/lib/pact/web
```

Put it behind a reverse proxy that provides HTTPS, such as Caddy
(`reverse_proxy 127.0.0.1:8080`). Session cookies are marked `Secure`, so
logging in only works over HTTPS (browsers make an exception for
`127.0.0.1`, so local tests work). Back up `pact.db` and the key.

### Dashboard

The dashboard is a Rust app compiled to WebAssembly with
[Dioxus](https://dioxuslabs.com) 0.7. It needs the `dx` tool, once:
`cargo install dioxus-cli --version 0.7.10 --locked`, and
`rustup target add wasm32-unknown-unknown`.

```sh
# From the workspace root (dx crashes when run from the crate's folder):
dx build --release --platform web -p pact-web
# The files to serve, the last argument of `pact-server serve`:
ls target/dx/pact-web/release/web/public
```

Copy that folder to the VPS (for example to `/var/lib/pact/web`). While
working on the dashboard, `dx serve --platform web -p pact-web` rebuilds on
save and forwards `/api` to a server on `127.0.0.1:8080`.

| Page | Shows |
|---|---|
| Today | Minutes per group against its limit, whether each device reports and is up to date, recent events |
| History | 30 days per group, days over the limit in orange |
| Rules | Night windows and budget groups. The approver saves (signs a new version); a member sends the change as a request with a note |
| Requests | Each proposal as a list of what it changes, with Approve and Reject for the approver |
| Devices | Status, adding a device (the token is shown once) and revoking one |
| Account | Notifications for this browser, password change; for the approver, people and adding someone |

Pages work on a phone and follow the system's light or dark setting.

### Notifications

Each person turns notifications on per browser or phone, on the Account page
(Web Push: no app or account needed). Each place picks what it gets:

| Topic | Sent to | When |
|---|---|---|
| Device problems | whoever ticked it (approvers by default) | Pact stopped by someone, killed (it wasn't running and didn't stop normally), rules refused, a file tampered with, apps it couldn't close, clock off by over 5 minutes, usage gone down |
| Limit warnings | whoever ticked it (off by default) | Minutes left and limit reached, as the device showed them; skipped when they arrive more than 10 minutes late |
| Change requests | approvers: new requests; members: answers to theirs | Never for changes you made yourself |

A normal shutdown or logout isn't a problem. On Linux, Pact tells them apart
from `systemctl stop` by asking systemd whether the system or the session is
stopping.

The server makes its push key on first start and keeps it in the database;
messages are encrypted for each browser, so the push services (Google's,
Apple's, Mozilla's) only pass them on. On iPhone and iPad, notifications only
work once Pact is on the Home Screen (Share, Add to Home Screen), iOS 16.4 or
later. A browser whose subscription ends is dropped at the next notification.

The API, all under `/api`:

| Endpoint | Who | Does |
|---|---|---|
| `POST login`, `POST logout`, `GET me`, `POST me/password` | anyone / logged in | Sessions |
| `GET users`, `POST users` | approver | Accounts |
| `GET config`, `PUT config` | logged in / approver | Current rules; saving signs a new version |
| `GET configs` | logged in | Every version, who made it, and from which request |
| `GET requests`, `POST requests` | logged in | Proposed changes |
| `POST requests/{id}/approve`, `…/reject` | approver | Decide; approving signs a new version |
| `GET devices`, `POST devices`, `POST devices/{id}/revoke` | logged in / approver | Enrolling shows the device token once |
| `GET usage?from=&to=`, `GET events?limit=` | logged in | Totals per device, day and group; device events |
| `GET apps?from=&to=` | logged in | Time per device, day and program |
| `GET push`, `POST push`, `PUT push/{id}`, `DELETE push/{id}`, `POST push/{id}/test` | logged in, own only | Notification subscriptions and their topics |
| `GET device/config?have=N`, `POST device/report` | device token | Newer signed config; report usage, events and the clock |

The server keeps the highest usage it has seen for each day, and records a
problem when a device reports less (its count was reset) or when its clock is
more than 5 minutes off. Events are `info`, `problem` or `limit`; problems are
highlighted on Today.

## Deploying

GitHub Actions (`.github/workflows/ci.yml`) checks formatting, runs clippy
and every test on each push and pull request, then builds:

- `pact-server`, a static Linux binary, packed with the dashboard;
- the Windows programs and `pact-linux`, once `PACT_PUBLIC_KEY` is set.

They're attached to each run for 30 days. On a push to `main` it also deploys
the server to the VPS, once `DEPLOY_HOST` is set.

### Setting up the VPS (once)

Debian 12+ or Ubuntu 24.04+, x86_64, with a domain pointing at it.

```sh
# A key just for CI, kept outside this folder:
ssh-keygen -t ed25519 -N '' -C pact-deploy -f ~/.ssh/pact-deploy

scp -r deploy root@VPS:
ssh root@VPS bash deploy/setup-vps.sh pact.example.org "$(cat ~/.ssh/pact-deploy.pub)"
scp keys/pact.key root@VPS:/var/lib/pact/config.key
ssh root@VPS 'chown pact:pact /var/lib/pact/config.key && chmod 0600 /var/lib/pact/config.key'

# What CI needs:
gh variable set PACT_PUBLIC_KEY < keys/pact.pub
gh variable set DEPLOY_HOST --body pact.example.org
ssh-keyscan pact.example.org | gh variable set DEPLOY_KNOWN_HOSTS
gh secret set DEPLOY_SSH_KEY < ~/.ssh/pact-deploy
```

The next push to `main` deploys. Then create the first account:

```sh
ssh root@VPS 'sudo -u pact /opt/pact/current/pact-server add-user /var/lib/pact/pact.db NAME approver'
```

On the VPS:

| What | Where |
|---|---|
| Data, including the signing key | `/var/lib/pact`, readable only by the `pact` user, which runs the server |
| Releases | `/opt/pact/releases/<commit>`, the live one linked from `/opt/pact/current` |
| Service | `pact-server.service`, restricted to its data folder and the network |
| HTTPS | Caddy, with a certificate it gets itself |
| CI's login | the `deploy` user: uploads releases and may only restart the server |

A deploy unpacks the release, switches to it, restarts the server and waits for
`/api/health` to answer with the new commit. If it doesn't within 30 seconds,
it switches back to the previous release. The last five releases are kept.

Who can deploy can change the server, and so could get at the signing key:
only give yourself write access to the repository, and keep the
`production` environment's secrets to yourself. Back up `/var/lib/pact`.

## Linux

`pact-linux` runs the shared agent on an X11 desktop (i3, Xfce, Cinnamon on
X11…). It's the quickest way to try rules, budgets and the server: everything
except the Windows-only parts goes through the same code.

```sh
cargo build --release -p pact-linux     # keys/pact.pub is built in
target/release/pact-linux sample        # names of the programs you put in front
target/release/pact-linux enroll https://pact.example.org <token from Devices>
target/release/pact-linux run           # in this terminal, Ctrl+C to stop
target/release/pact-linux install       # or: at every login, as a systemd user service
target/release/pact-linux status        # rules, today's usage, last report
```

For a server on this machine, `http://127.0.0.1:8080` works too. Any other
address must use `https://`, so the token never travels in the clear.

| What | How |
|---|---|
| Program in front | The X server's active window and its process |
| Idle time | The X screen saver extension |
| Counting "whenever open" | Your processes in `/proc`. Windows games under Wine count by their `.exe` name, so a group can be shared with Windows |
| Closing | Asked to stop, then killed if still there 3 seconds later |
| Messages | `notify-send` |
| Locking | `loginctl lock-session`, which needs a locker listening (light-locker, xss-lock…). Or set your own in `agent.json`: `"lock_command": ["i3lock", "-n"]` |

Files are in `~/.local/state/pact` (or `$PACT_DIR`). `apply <file>` takes a
config signed with `pact-admin`, as on Windows.

It runs as you, so stopping it is easy (`systemctl --user stop pact`). That's
not hidden: the dashboard gets "Pact stopped: asked to stop", then the device
goes silent, and the next start reports "Pact wasn't running from … to …".
Wayland isn't supported: only programs running through XWayland would be seen.

## Test plan

**None of the Windows behaviour has been run yet.** Only the core logic has
automated tests, so use a test PC rather than his, and work through this list.

Prepare first, because night mode can get in your way:

- Sign a removal token and keep it on the test PC.
- Use a config whose `start` is about 20 minutes away, with `warn_minutes` of
  `[15, 5, 1]` and `relock_seconds` of `60`.
- During night mode you get up to 60 seconds after each unlock, which is enough
  to run a prepared `pact-setup remove` command in an open admin terminal.

| # | Do this | Expect |
|---|---|---|
| 1 | `pact-setup install` then `status` | Service running, config loaded, log shows "started helper" |
| 2 | Look at Settings > Apps | No Pact entry |
| 3 | End `pact-helper.exe` in Task Manager | Comes back within seconds |
| 4 | End `pact-service.exe` from an elevated Task Manager | Comes back within about 5 seconds, and exactly one helper is acting |
| 5 | `sc stop PactService` as administrator | Access denied |
| 6 | Log in as a second Windows user | That session gets its own helper |
| 7 | Wait for the warnings | Sound and dialog at 15, 5 and 1 minutes, also while a full-screen game runs |
| 8 | Reach the start time | PC locks |
| 9 | Unlock during night mode | Locks again within 60 seconds |
| 10 | Leave it locked for a few minutes, then read `%LOCALAPPDATA%\Pact\helper.log` | Check whether locking while already locked logs errors |
| 11 | Restart during night mode and log in | Locks shortly after login |
| 12 | Log out and back in | New helper starts (a known risk: exit code `0xc0000142` in the log) |
| 13 | Sleep, then wake after the start time | Locks within about a minute |
| 14 | Pass the end time | Stops locking |
| 15 | Edit `active.signed.json` by hand | Service log says it was restored |
| 16 | `apply` a config signed by a different key, then an older version | Both refused |
| 17 | Non-English Windows, if relevant: repeat 1 | Install succeeds |
| 18 | `pact-setup remove` with an expired token, then a valid one | First refused; second removes the service and both folders |
| 19 | Reinstall, then use the manual removal steps above | All commands succeed |

### Budget tests

Apply a config based on `examples/budgets.json`, with a higher `version` than
the installed one and night mode set well away from now. The `Test` group gives
Notepad 3 minutes, warnings at 2 and 1 minutes left, and 1 minute of grace.

| # | Do this | Expect |
|---|---|---|
| B1 | Keep Notepad in front and type now and then | `status` shows the Test minutes going up (saved every 30 seconds) |
| B2 | Leave Notepad in front without touching anything for over 5 minutes | Counting stops |
| B3 | Put another window in front | Counting stops |
| B4 | Keep using Notepad | Messages at 2 and 1 minutes left, then "limit is reached… 1 more minute" |
| B5 | Use it for one more minute | Notepad closes, with a message |
| B6 | Open Notepad again | Closes within a few seconds; at most one message a minute |
| B7 | Restart the PC and open Notepad | Still closes: totals survive a restart |
| B8 | Use the real game for its group | Counted, and check it can be closed: anti-cheat software may block it, which shows as "could not close" in the service log |
| B9 | Wait past `day_starts`, or set it to a few minutes from now in a new version | Notepad works again, and `history.jsonl` has the previous day |
| B10 | Change the clock to tomorrow | Budget resets (a known limit until the server exists) |

## Known limits

- The Windows programs in `dist/` don't talk to the server yet. They move
  onto `pact-agent` next, after the first Windows test.

- **Clock:** the schedule follows the PC's clock, so changing the time avoids it.
  Checking against the server comes with the server milestone.
- **Reporting:** events only go to `service.log` for now. Nothing is sent anywhere,
  so tampering isn't visible remotely until the server exists.
- **Old configs:** an administrator can restore an older signed config while the
  service is stopped, because the highest version isn't stored separately yet.
- **Removal tokens:** expiry uses the PC's clock, so a saved token could be reused
  by turning the clock back. Keep tokens short-lived and delete them after use.
- **Overrides:** there are none yet. The gap after each unlock is the only margin.
- **Websites:** budgets only see programs, so YouTube or Crunchyroll in a browser
  count as the browser. That needs the browser extension.
- **Usage file:** an administrator can reset today's totals by editing
  `usage.json` while the service is stopped. While it runs, the service's own
  count wins.
- **Reporting from helpers:** any program in his session could send false
  "on screen" reports to the service. It takes deliberate effort, and the
  `running` counting mode doesn't depend on reports at all.
- **Administrator rights:** an administrator can remove all of this, by design.
