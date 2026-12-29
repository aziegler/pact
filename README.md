# Pact

A shared, opt-in screen-time tool, for Windows and Linux PCs:

- **Night mode:** at the agreed hours the PC warns, then locks, and keeps
  locking until morning.
- **Daily budgets:** groups of apps share a daily allowance across devices,
  with warnings, a grace period, and then the apps are closed for the rest of
  the day.
- **Rules per person:** each person has their own night windows and
  budgets, and each device follows its owner's rules.
- **A shared dashboard:** everyone sees everyone's rules and usage. Rules
  are changed there (he proposes, you approve), approvers can give
  **more time** for a day, and every device reports its usage and anything
  unusual.

It's meant to make impulsive bypassing hard, not to be tamper-proof.

## Parts

| Part | Runs on | Role |
|---|---|---|
| `pact-core` | everywhere | Schedule rules and signature checks |
| `pact-agent` | every device | The shared agent: rules from the server or a file, counting, warnings, closing apps, night locks, reports |
| `pact-linux` | a Linux desktop, as the user | `pact-agent` for X11: window in front, idle time, closing, notifications, locking |
| `pact-admin` | the approver's machine | Holds the private key, signs configs and removal tokens |
| `pact-service.exe` | the PC, as SYSTEM | Runs `pact-agent`; keeps helpers alive, carries out removal |
| `pact-helper.exe` | the PC, in each logged-in session | Says what's on screen; warns and locks at night |
| `pact-setup.exe` | the PC | Installs and enrolls, applies configs, removes, shows status |
| `pact-user.exe` | the PC, as the user, without administrator rights | `pact-agent` for one Windows account, when no administrator is at hand |
| `pact-android` | an Android phone, in the Pact app | `pact-agent` for Android, called from the app's Kotlin code (`android/`) |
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
server; until it knows it, it applies every window.

### Windows

Add the PC on the dashboard's Devices page: it shows a pairing code, valid
for 15 minutes, and a link to download the programs. On the PC, unzip them,
double-click `pact-setup.exe`, accept the administrator prompt, and type the
code. The server's address is built in by CI; press Enter to keep it.

Setup trades the code for the device's token, installs the service, and waits
for the rules from the server. From then on, rules change on the dashboard.
Double-clicking `pact-setup.exe` on a PC where Pact is installed moves it to
the server and code you type, such as after "New code" on the Devices page.

Setup also asks Microsoft Defender to leave `C:\Program Files\Pact` and
`C:\ProgramData\Pact` alone: its machine-learning detection has taken
`pact-helper.exe` for a trojan and deleted it, since it watches the window in
front and closes programs. Only SYSTEM and administrators can write there. The
service adds the same exclusions each time it starts. With another antivirus,
add them by hand.

If the service isn't running, such as after an antivirus deleted its
programs, double-clicking `pact-setup.exe` offers to repair it: it puts the
programs next to it back and starts the service, keeping the settings, rules
and usage. `pact-setup update` does the same.

The same from a terminal opened as administrator (a device token works in
place of the code):

```bat
pact-setup install https://pact.example.org K7M4-QX2P
pact-setup enroll https://pact.example.org K7M4-QX2P
pact-setup status
```

A device moving to another server takes that server's first rules even if
their version is lower, since each server counts from 1; the move is reported.

**Without administrator rights**, such as on a school or work PC, setup offers
"this Windows account only": it copies `pact-user.exe` to
`%LOCALAPPDATA%\Programs\Pact` and starts it at every login of that account.
It does everything the full install does (rules, counting, warnings, closing
his own apps, night locks, reports) but, like the Linux version, can be ended
from Task Manager or removed from startup. That shows on the dashboard: ending
it as a task is reported as a problem, killing it shows as a gap, and logging
out or shutting down is normal. While running, it checks every minute that it
still starts at login: if it was removed or turned off in Task Manager's
"Startup apps" or in Settings, it puts itself back and reports a problem. Its
data is in `%LOCALAPPDATA%\Pact`.

```bat
pact-setup install --user https://pact.example.org K7M4-QX2P
pact-setup enroll --user https://pact.example.org K7M4-QX2P
pact-setup uninstall --user
```

Programs run as administrator can't be closed from this account; that shows
as "could not close".

**Without a server**, sign rules on your machine from a copy of
`examples/night.json`:

```sh
cargo run -p pact-admin -- sign keys/pact.key night.json night.signed.json
```

then `pact-setup install night.signed.json`. To change them, increase
`version`, sign again, and run `pact-setup apply night.signed.json`. An older
or unsigned config is refused.

### Updating

Each program knows the commit it was built from and tells the server, so the
Devices page shows "update available" when the server offers a newer build,
with the download and these steps:

- **Windows:** unzip the new download, double-click `pact-setup.exe` and answer
  Y to "Update to it?". From a terminal: `pact-setup update` as administrator,
  or `pact-setup update --user` for the account-only install.
  - **Whole PC:** setup puts the programs in `C:\Program Files\Pact\update`,
    which only administrators can write to. The service can't be stopped from
    outside, so it swaps them in itself: it stops normally, renames its own
    files aside, moves the new ones in, and Windows starts it again 5 seconds
    later. If the swap fails, it keeps its version and setup shows why.
  - **Account only:** the program stops normally and setup replaces and
    starts it.
- **Linux:** `./pact-linux install` with the new file replaces the installed
  one and restarts it.

Settings, rules and usage stay. The dashboard's events show "program updated
from … to …".

#### Automatic updates

Windows (both installs), Linux and Android update themselves. About a minute after
starting, then every 5 minutes, they fetch `/downloads/release.signed.json`
from the server: the list of the newest build's programs, with each file's
size and SHA-256. A device takes a build only if:

- the list is signed with the **release key** built into it
  (`keys/release/pact.key`, held as a CI secret, never on the server)
- its build number (CI's run number) is higher than its own
- every file matches the list

So whoever controls the server alone can't push a program, nor an older
build. Then:

- **Windows, whole PC:** the service stages the files and swaps them in as
  for `pact-setup update`.
- **Windows, account only:** `pact-user.exe` renames itself aside, puts the
  new one in place, starts it and ends.
- **Linux:** `pact-linux` replaces its own file in `~/.local/lib/pact` and
  ends; systemd starts the new one within seconds.
- **Android:** a notification says a new version is ready; tapping it, or
  Install update in the app, asks to confirm. Android also refuses an APK not
  signed with the app's key. The app needs "Install unknown apps" once
  (step 4 in the app).

Untick **update automatically** for a device on the Devices page to hold it
at its build, such as while trying one. Programs built without the release
key (local builds) don't update themselves, nor does a `pact-linux` run by
hand rather than by its service.

On the PC, `C:\ProgramData\Pact` holds the rules (`active.signed.json`), the
server settings (`agent.json`, readable only by administrators: it holds the
device token), today's usage and unsent reports (`state.json`), and the log
(`agent.log`).

## Daily budgets

`examples/budgets.json` shows a config with groups. Each group has:

| Field | Meaning | Default |
|---|---|---|
| `name` | Shown in messages and totals | required |
| `apps` | Program file names, as Task Manager's Details tab shows them | required |
| `daily_minutes` | The allowance; `0` blocks the group, `1440` (a whole day) only counts it: "No limit" on the dashboard | required |
| `counting` | `foreground`: while on screen and someone is active, or while playing sound (a video behind another window, on a second screen, or watched without touching anything). `running`: whenever open | `foreground` |
| `warn_minutes` | Warnings before the allowance runs out | `[15, 5]` |
| `grace_minutes` | Extra minutes after the limit before closing, such as to finish a match | `0` |
| `sessions` | Use in sessions with forced breaks instead of `daily_minutes` (see below) | none |
| `break_closes` | With sessions: other groups closed too during this group's breaks, by name; `"Other programs"` when that budget is on | none |
| `by_days` | Other limits on some days of the week, such as more on weekends (see below) | none |

`by_days` is a list like `[{"days": ["Sat", "Sun"], "daily_minutes": 120}]`.
On those days, its `daily_minutes` (and `sessions`, if given) replace the
group's; other days use the group's own. A day can be in only one of a
group's rules. The day is the budget day, so a Saturday runs until
`day_starts` on Sunday morning.

`sessions` is `{"per_day": 3, "minutes": 30, "break_minutes": 60}`: three
sessions of 30 minutes, each followed by the group's `grace_minutes` to finish,
then at least an hour with its apps closed. A session starts at the first use
and only ends once its time is used up: stopping early keeps it going, so time
isn't lost. Warnings come before each session's end. More time given during a
session lengthens it (as with daily limits, the time to finish counts toward
it). Given while the apps are closed, during a break or after the last
session, it opens an extra session of just that time, straight away and with
no time to finish, followed by a new break; extra sessions don't count among
the day's sessions. Given during a break but used only once it's over, it
makes the next session that much longer. Time a member takes from their own
allowance is different during a break: in its first 5 minutes it goes on
with the session that just ended, the apps opening again at once; later in
the break it's added to the next session, and the apps stay closed until
then (after the last session, it opens them at once). Time taken away shortens the
running session or, during a break, the next one. Sessions are shared
by the person's devices, through the server: a break on the PC holds on the
phone. Devices from before sessions refuse rules that use them, until they
update.

And for all groups:

| Field | Meaning | Default |
|---|---|---|
| `day_starts` | When the daily allowance resets | `04:00` |
| `idle_minutes` | For `foreground`, stop counting after this long without input | `5` |
| `others` | A budget for programs in no group (see below) | none |

`others` has `daily_minutes`, `warn_minutes`, `grace_minutes` like a group,
and `allowed`: programs that never count, such as a terminal. Time counts
while any program in no group is on screen and in use, under the name
"Other programs". Once it's used up, whichever of them comes to the front is
closed. Programs Windows, the Linux desktop or Pact need (`explorer.exe`,
`dwm.exe`, `i3`, `Xorg`…) never count, are never closed, and can't be put in
a group. Rules that use `others` are refused by device programs older than
this feature, which keep their last rules; update them first.

How it behaves:

- Time counts once per group, however many of its apps are open.
- Budgets are shared between one person's devices: with a server, each
  device counts that person's other devices' time for the day too (it hears
  about it every minute, so the total can run over by about a minute per
  device in use).
- **More time:** an approver can add minutes to a group for one day, for
  anyone including themselves (Today page, "More time…"). Each of that
  person's devices takes it at its next report, within a minute, and a group
  that was closed reopens. It's capped at 12 hours per grant.
- **His own more time:** an approver sets a daily allowance for a member
  (their Rules page, "More time"). The member then gives themselves time
  from it on Today, for the current day only, and approvers get a
  notification each time. Time an approver gives doesn't use the
  allowance. When time taken for a group would run into night mode, if used
  straight away (or when its next session opens), night mode moves back by
  that overlap, at most the time taken, without using the allowance twice:
  it's listed as "along with the Games time".
- Limit notifications have a **More time…** button (on browsers that show
  buttons; elsewhere tapping the notification does the same): it opens
  Today for that person with the group's choices ready.
- Nothing counts during night mode.
- Time is also kept per program, for the dashboard: the program in use
  (while someone is active), and programs of groups counted whenever open.
  Programs merely running in the background aren't recorded.
- Once the limit plus grace is used, the group's apps are closed, and closed
  again whenever they're relaunched that day.
- Today's totals are in `state.json` in Pact's folder, until the server has
  them; the server keeps the history. `pact-setup status` (Windows) and
  `pact-linux status` show them.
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
| `approver` | Change anyone's rules (the server signs them), give more time, approve or reject requests, add users, enrol, reassign and revoke devices |
| `member` | See everyone's usage, events, devices, rules and requests; propose changes to their own rules; change their own password |

Rules, devices and requests belong to a person. Rule versions count across
everyone, so a device given to someone else always gets a newer version and
takes their rules. A database from before rules were per person gives
everything to the first approver on its first start.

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
| (top) | With more than one person, a row of names chooses whose rules and usage the pages show |
| Today | Minutes per group against its limit (with a Device menu, as on History, to see one device; the choice carries over between the two pages), with more time given today; for approvers, "More time…" (+15, +30 or +60 minutes, with a note); that person's devices and events |
| History | 30 days per group, days over the limit in orange; programs sorted into their groups, then those in no group (on Today too, each with an icon and color for a website, phone app or computer program), each with a menu to add it to a group, move it, take it out, or make a new group, on Today and in History (saved as soon as it's chosen by an approver, sent as a request by a member for their own rules) |
| Rules | That person's night windows, budget groups and the budget for programs in no group. Groups are shared: their names and programs are the same for everyone, and each person has their own limits for them, or "No limit". A new group comes without a limit for the others. "Add a program seen on a device" picks one by its readable name. Removing a group removes it for everyone, asks for confirmation, and saving it is recorded in the events. The approver saves (signs a new version); a member sends changes to their own rules as a request with a note, and sees others' read-only |
| Requests | Each proposal as a list of what it changes, compared with its author's rules, with Approve and Reject for the approver |
| Devices | Everyone's devices and whose rules each follows (approvers can change it); adding a device for someone, or making a new code for one (a pairing code valid 15 minutes, with how to use it); revoking one; the device programs to download |
| Account | Notifications for this browser, password change; for the approver, people and adding someone; the time zone; and program names: the readable name shown for each program, phone app or website recorded (built-in ones for common names, such as WhatsApp for `com.whatsapp`; devices and rules keep the raw name) |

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
| `POST login`, `POST logout`, `GET me`, `POST me/password` | anyone / logged in | Sessions. Wrong passwords are limited (see below) |
| `GET users`, `POST users` | logged in / approver | Accounts |
| `GET config?user=`, `PUT config?user=&base=` | logged in / approver | Someone's rules in force (your own without `user`); saving signs a new version, and one for everyone whose groups change with it. `base` is the version the change started from, so groups changed since are kept |
| `GET configs?user=` | logged in | Every version, whose, who made it, and from which request |
| `GET requests`, `POST requests` | logged in | Proposed changes, each to its author's own rules |
| `POST requests/{id}/approve`, `…/reject` | approver | Decide; approving signs a new version |
| `GET devices`, `POST devices`, `PUT devices/{id}`, `POST devices/{id}/pair`, `POST devices/{id}/revoke` | logged in / approver | Adding (for a `user`) shows the device token and a pairing code once; `PUT` gives it to another person; `pair` makes a new code |
| `GET usage?from=&to=&user=`, `GET events?limit=&user=` | logged in | Totals per device, day and group; device events |
| `GET apps?from=&to=&user=` | logged in | Time per device, day and program |
| `GET extensions?from=&to=&user=`, `POST extensions` | logged in | More time per person, day and group. Approvers give anyone time and the person is notified; members take their own, today only, within their allowance, and approvers are notified |
| `GET allowance?user=&day=`, `PUT users/{id}/allowance` | logged in / approver | A member's daily more-time allowance and what they took that day |
| `GET push`, `POST push`, `PUT push/{id}`, `DELETE push/{id}`, `POST push/{id}/test` | logged in, own only | Notification subscriptions and their topics |
| `POST device/pair` | anyone with a code | Trades a pairing code for a new device token, once; at most 10 wrong codes a minute in all |
| `GET device/config?have=N`, `POST device/report` | device token | Newer signed config; report usage, events and the clock |

**Password guessing** is slowed down. Past 5 wrong passwords in 15 minutes
from one address for one account, 20 in an hour for one account from
anywhere, or 50 in an hour from one address, logins there are refused until
the window passes, even with the right password. Approvers get a "device
problems" notification when an account hits its limit. The counts live in
memory, so a restart clears them. Behind Caddy, the address is the one Caddy
forwards; Caddy ignores the header when a client sends it.

The server keeps the highest usage it has seen for each day, and records a
problem when a device reports less (its count was reset) or when its clock is
more than 5 minutes off. Events are `info`, `problem` or `limit`; problems are
highlighted on Today.

## Deploying

GitHub Actions (`.github/workflows/ci.yml`) checks formatting, runs clippy
and every test on each push and pull request, then builds:

- `pact-server`, a static Linux binary, packed with the dashboard;
- the Windows programs and `pact-linux`, once `PACT_PUBLIC_KEY` is set, with
  `https://<DEPLOY_HOST>` built in as their server. They're also put in the
  server's release, for the Devices page to offer.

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
target/release/pact-linux install https://pact.example.org K7M4-QX2P   # enroll, run at every login
target/release/pact-linux status        # rules, today's usage, last report
```

The code comes from the dashboard's Devices page, which also offers
`pact-linux` to download, with the server's address built in (then
`pact-linux install K7M4-QX2P` is enough). `enroll` alone changes the server
or token; `run` runs in the terminal instead of as a service.

For a server on this machine, `http://127.0.0.1:8080` works too. Any other
address must use `https://`, so the token never travels in the clear.

| What | How |
|---|---|
| Program in front | The X server's active window and its process |
| Idle time | The X screen saver extension |
| Counting "whenever open" | Your processes in `/proc`. Windows games under Wine count by their `.exe` name, so a group can be shared with Windows |
| Closing | Asked to stop, then killed if still there 3 seconds later |
| Messages | `notify-send`. Limit messages get a "More time…" button that opens the dashboard, if the notification daemon shows buttons (dunst: its context menu) |
| Locking | `loginctl lock-session`, which needs a locker listening (light-locker, xss-lock…). Or set your own in `agent.json`: `"lock_command": ["i3lock", "-n"]` |

Files are in `~/.local/state/pact` (or `$PACT_DIR`). `apply <file>` takes a
config signed with `pact-admin`, as on Windows.

It runs as you, so stopping it is easy (`systemctl --user stop pact`). That's
not hidden: the dashboard gets "Pact stopped: asked to stop", then the device
goes silent, and the next start reports "Pact wasn't running from … to …".
Wayland isn't supported: only programs running through XWayland would be seen.

## Android

The Pact app runs the same shared agent as the PCs: the Rust crate
`pact-android`, built into the app, with a small Kotlin part in `android/`
for what only Android can do. It runs as an **accessibility service**, which
Android keeps running from boot while it's on. That lets it:

- see which app is in front (by package name, such as
  `com.google.android.youtube`: that's what goes in a group's apps)
- in Chrome and Firefox, see which site is open, from the address bar: only
  the site's domain is kept, such as `youtube.com` for
  `music.youtube.com/watch?v=…` (or `bbc.co.uk` for `www.bbc.co.uk/news`),
  never the rest of the address. It counts in place of the browser, so a
  group can list sites next to programs. Pact's own site is recorded, to
  show in History, but never counts toward a group and is never closed
- count apps in picture-in-picture, and, with notification access (it
  doesn't read notifications), apps playing video or sound in the
  background; over the limit, their playback is paused
- go back to the home screen when a group's limit is reached
- lock the phone at night
- show warnings as notifications, with "More time…" and "Later tonight…"

The home screen, system UI, settings and installers are never counted. Calls
and messages can be counted but are never closed. Turning the service off is
reported as a problem, as is turning notifications off.

**Install:** add the phone on the Devices page, download `pact-android.apk`
on the phone, open it and install (allow installing from the browser). In
Pact, keep the server address, type the code and tap Pair; allow
notifications; then turn on Pact in Settings › Accessibility. On Android 13
and later the switch is greyed out at first for an app installed from a
file: App info › ⋮ › **Allow restricted settings**, then try again.

**Update:** download the new APK and install it over the old one. Pairing,
rules and usage stay. Every build is signed with the same key
(`keys/pact-android.jks`, kept out of git): an APK signed with another key
can't update it.

**Build** (Android SDK with NDK, `cargo install cargo-ndk`):

```sh
PACT_SERVER=https://pact.example.org bash scripts/build-android.sh   # → dist/pact-android.apk
PACT_ANDROID_ABIS=arm64-v8a,x86_64 bash scripts/build-android.sh      # also for the emulator
```

CI builds it when the secrets `PACT_ANDROID_KEYSTORE` (the keystore, in
base64) and `PACT_ANDROID_KEYSTORE_PASSWORD` are set, and offers it on the
Devices page.

## Test plan

**None of the Windows behaviour has been run yet.** The shared agent has
automated tests, including against a real server, but the Windows parts
(service, helpers, pipe, locking, protections) can only be tried on Windows.
Use a test PC rather than his, and work through this list.

Prepare first, because night mode can get in your way:

- Sign a removal token and keep it on the test PC.
- Use a config whose `start` is about 20 minutes away, with `warn_minutes` of
  `[15, 5, 1]` and `relock_seconds` of `60`.
- During night mode you get up to 60 seconds after each unlock, which is enough
  to run a prepared `pact-setup remove` command in an open admin terminal.

| # | Do this | Expect |
|---|---|---|
| 1 | Download from the Devices page, double-click `pact-setup.exe`, type the code; then `pact-setup status` | Service running, rules from the server, "started helper" in the log; the dashboard shows the PC reporting within a minute |
| 2 | Look at Settings > Apps | No Pact entry |
| 3 | End `pact-helper.exe` in Task Manager | Comes back within seconds |
| 4 | End `pact-service.exe` from an elevated Task Manager | Comes back within about 5 seconds, and exactly one helper is acting |
| 5 | `sc stop PactService` as administrator | Access denied |
| 6 | Log in as a second Windows user | That session gets its own helper |
| 7 | Wait for the warnings, with a video playing full screen | A beep and an amber banner at the top at 15, 5 and 1 minutes, above the video, which keeps playing; clicking the banner closes it |
| 8 | Reach the start time | PC locks |
| 9 | Unlock during night mode | Locks again within 60 seconds |
| 10 | Leave it locked for a few minutes, then read `%LOCALAPPDATA%\Pact\helper.log` | Check whether locking while already locked logs errors |
| 11 | Restart during night mode and log in | Locks shortly after login |
| 12 | Log out and back in | New helper starts (a known risk: exit code `0xc0000142` in the log) |
| 13 | Sleep, then wake after the start time | Locks within about a minute |
| 14 | Pass the end time | Stops locking |
| 15 | Edit `active.signed.json` by hand | `agent.log` says it was restored; a problem on the dashboard |
| 16 | `apply` a config signed by a different key, then an older version | Both refused |
| 17 | Non-English Windows, if relevant: repeat 1 | Install succeeds |
| 18 | `pact-setup remove` with an expired token, then a valid one | First refused; second removes the service and both folders |
| 19 | Reinstall, then use the manual removal steps above | All commands succeed; the dashboard shows "Pact stopped: the service was stopped" as a problem |

### Budget tests

Apply a config based on `examples/budgets.json`, with a higher `version` than
the installed one and night mode set well away from now. The `Test` group gives
Notepad 3 minutes, warnings at 2 and 1 minutes left, and 1 minute of grace.

Save these rules on the dashboard; the PC takes them within a minute.

| # | Do this | Expect |
|---|---|---|
| B1 | Keep Notepad in front and type now and then | `status` shows the Test minutes going up (saved every 30 seconds) |
| B2 | Leave Notepad in front without touching anything for over 5 minutes | Counting stops |
| B3 | Put another window in front | Counting stops |
| B4 | Keep using Notepad | Messages at 2 and 1 minutes left, then "limit is reached… 1 more minute" |
| B5 | Use it for one more minute | Notepad closes, with a message |
| B6 | Open Notepad again | Closes within a few seconds; at most one message a minute |
| B7 | Restart the PC and open Notepad | Still closes: totals survive a restart |
| B8 | Use the real game for its group | Counted, and check it can be closed: anti-cheat software may block it, which shows as "could not close" on the dashboard |
| B9 | Wait past `day_starts`, or set it to a few minutes from now in a new version | Notepad works again, and History on the dashboard has the previous day |
| B10 | Change the clock to tomorrow | Budget resets, and the dashboard shows "clock off" as a problem |

### Server tests

| # | Do this | Expect |
|---|---|---|
| S1 | Change a limit on the dashboard | `status` shows the new version within a minute |
| S2 | Give the PC to yourself on the Devices page, then use the Test group's app on it and on your Linux PC | Both count against your one budget. Give it back to him: it takes his rules within a minute |
| S2b | On Today, give him "More time…" +15 for the Test group after it closed | The group reopens within a minute, `status` shows "+ 15 more today" |
| S2c | Give him 30 minutes a day on his Rules page; log in as him and take 15 | It applies within a minute, you get a notification, Today shows 15 of 30 left |
| S2e | In History, put a program in no group in the Test group with its menu; then remove the group on the Rules page | It's counted with the group within a minute; removing asks first, and Today's events say who removed it |
| S2f | Limit other programs to 2 minutes, with your terminal as never counted; use a browser | Warnings, then the browser closes when it's in front; the terminal and the taskbar keep working |
| S2d | Turn on limit warnings on your phone, then let his Test group run out | The notification has "More time…", which opens his Today with the choices ready |
| S3 | Add a night window for this PC only, a few minutes from now | Only this PC warns and locks |
| S4 | Shut the PC down and start it again | Today shows "Pact stopped: Windows is shutting down" as info, not a problem |
| S5 | Unplug the network for a few minutes of use, then plug it back | The usage and events arrive afterwards |

### Account-only tests

On a standard Windows account, or by choosing 2 when setup asks:

| # | Do this | Expect |
|---|---|---|
| U1 | Double-click `pact-setup.exe`, choose 2, type a code | Installed and running without any administrator prompt; the dashboard shows the PC reporting |
| U2 | Use a group's app until its limit, with a video full screen in front | Warnings on the amber banner above the video, then the app closes |
| U2c | Play a game in exclusive full screen (League: Fullscreen, not Borderless) until a warning | No banner and the game stays in front; the banner shows once the game leaves full screen. Warnings also reach a phone with limit notifications on |
| U2b | On a limit banner, click "More time…" | The browser opens Today for this person with that group's choices showing; the banner closes. Clicking elsewhere on it only closes it |
| U3 | A night window a few minutes away | Warnings, then the session locks, and locks again after unlocking |
| U4 | Log out and back in, then shut down and start again | Pact starts by itself; both stops show as info, not problems |
| U5 | End `pact-user.exe` in Task Manager's Details tab | A problem on the dashboard when it next starts: it wasn't running "without stopping normally" |
| U5b | Task Manager › Startup apps › Pact › Disable, wait a minute, log out and in | A problem "turned off in startup apps… turned back on"; Pact is running after the login |
| U6 | `pact-setup uninstall --user` | "Pact stopped: uninstalled with pact-setup" as a problem; gone from startup |

### Update tests

After a push that changes the device programs, once it's deployed:

| # | Do this | Expect |
|---|---|---|
| D1 | Devices page | Each PC on the old build shows "update available"; "How to update" offers the right download |
| D2 | Whole PC: double-click the new `pact-setup.exe`, answer Y | "Pact is updated and running again"; the event "program updated from … to …", stops shown as info; the Devices page shows the new build within a minute |
| D3 | Run it again | "Pact already runs these programs." |
| D4 | Account only: the same, without an administrator prompt | As D2 |
| D5 | Linux: `./pact-linux install` with the new file | As D2 |

## Known limits

- **Release key:** whoever holds `keys/release/pact.key` (you, and CI through
  its secret) can update every device. Keep it off the VPS.

- **Clock:** the schedule follows the PC's clock, so changing the time avoids it.
  The server notices a clock more than 5 minutes off and shows it as a problem.
- **Going quiet:** a device that stops reporting isn't flagged yet, because a
  switched-off PC looks the same.
- **Old configs:** an administrator can restore an older signed config while the
  service is stopped, because the highest version isn't stored separately yet.
- **Removal tokens:** expiry uses the PC's clock, so a saved token could be reused
  by turning the clock back. Keep tokens short-lived and delete them after use.
- **Overrides:** there are none yet. The gap after each unlock is the only margin.
- **Android:** Pact can't list other apps' processes, so "counted whenever
  open" groups count only while the app is in front. It can be uninstalled or
  switched off in Accessibility like any app; both show on the dashboard (a
  stop, then silence).
- **Websites:** only Chrome and Firefox on Android report sites. Other phone
  browsers, and every browser on PCs, count as the browser. On the phone,
  browsing a site counts as that site, not the browser: a group listing only
  `com.android.chrome` no longer counts time spent on sites. If a browser
  update moves the address bar, that browser counts as itself again until
  Pact is updated. When a site's limit is used up, the browser opens a
  "Limit reached" page from the server (`/limit`, no sign-in needed) in place
  of the site, with "More time…" if he has allowance left; other sites keep
  working. The site's tab stays open behind it, and going back to it opens
  the page again. If the browser doesn't show the page within 3 seconds,
  the phone goes back to the home screen instead.
- **Usage file:** an administrator can reset today's totals by editing
  `state.json` while the service is stopped. The server keeps the highest count
  it has seen and shows the drop as a problem, but the PC goes on from the
  reset count, so that day's time is regained on that PC.
- **Reporting from helpers:** any program in his session could send false
  "on screen" reports to the service. It takes deliberate effort, and the
  `running` counting mode doesn't depend on reports at all.
- **Administrator rights:** an administrator can remove all of this, by design.
