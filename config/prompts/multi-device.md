---
name: multi-device
description: "Work across machines as one: the tailnet and tunnel mesh, which machines are up, agents that survive dropped connections, upgrades, and dev tunnels or SSH forwards to share a local port. Use when a task spans machines, or to share a running app with a phone or colleague."
when: A task involves another machine - adding or fixing a machine, a machine missing from workspan tunnels, launching or steering an agent on a Cloud PC, running a long command remotely, or upgrading workspan on several machines.
keywords: [dev tunnel, devtunnel, share port, tailscale, tailnet, taildrop, send file, ssh forward, multi-device, machines, remote, cloud-pc, tunnel, tunnels, mesh, ssh, host, launch, attach, durable, upgrade, lan]
---
# Working across machines

Every machine runs workspan and joins one mesh: **your tailnet first**, Dev Tunnels for a machine that cannot run Tailscale (a corporate Cloud PC), and a plain-ssh join for a box outside both. Each machine is reachable as `ssh <machine>`, where the alias is its short hostname (`hostname -s`), and workspan keeps those connections up by itself. Treat the other machines as more seats of the same desk.

What makes the mesh:

- **Tailscale, signed in to your account, with Tailscale SSH on** (`tailscale up --ssh --operator=$USER`). Your own linux and macOS devices on the tailnet that run workspan are mesh machines, with no join step. Phones, tagged devices and other people's devices are not.

- **One Dev Tunnels account on every machine.** A machine signed in with a different account is invisible to the rest. `devtunnel user show` must say the same account everywhere.
- **Hosting** means a key-only, user-level sshd behind the machine's tunnel. It needs the `sshd` binary. A machine without it can reach the others but cannot be reached.
- **The watchdog** (`tunnel-auto`, every minute in tmux and every 5 minutes from the cron) hosts, connects, repairs, and publishes this machine's status report.

## Put a machine on the tailnet (the default)

On that machine:

```sh
curl -fsSL https://tailscale.com/install.sh | sh     # macOS: the Tailscale app
sudo tailscale up --ssh --operator=$USER             # Tailscale SSH on; Taildrop without sudo
```

Within a watchdog pass every other machine writes a `# >>> bn tailnet <name> >>>` block for it (its MagicDNS name, trust pinned to the host keys Tailscale publishes) and checks `workspan --version` there. Run it now with `workspan machine tailnet --sync`; `workspan machine tailnet` shows each machine and why one is not `ok`.

- **The tailnet ACL must `accept`, not `check`, for your own devices.** The default SSH rule says `"action": "check"`, which asks for a browser login every 12 hours, and every background ssh hangs on it (state `check`). In the admin console's access controls, change that rule's action to `accept`.
- **The login user** on the other machine is `[hosts.<name>] user` in config.toml, else the user a `workspan machine join` recorded, else your own. Set it when the names differ.
- Once two machines reach each other over the tailnet, the watchdog retires their `machine join` (reverse forward and blocks) and skips their Dev Tunnel connection, so ssh goes over the tailnet.

## Send a file to a device

```sh
workspan machine send report.html station        # any of your devices, a phone too
```

Taildrop: the device must be online. On linux it lands in the Taildrop inbox; `tailscale file get <dir>` there collects it.

## Put a machine on the Dev Tunnels mesh (no Tailscale)

On that machine, at a terminal:

```sh
workspan run tunnel-setup
```

It installs what is missing (sshd, tmux, nc, curl, ss, gh), downloads the devtunnel CLI, runs the sign-in, turns on linger, the timers and the WSL keeper, then hosts and connects. Every step prints `ok`, `done` or `NEEDS YOU` with the exact command, so running it again is also how you check a machine. Options:

- `BN_TUNNEL_HOST=0` makes a connect-only machine: it never hosts, sshd is not installed, and the others drop it.
- `BN_TUNNEL_LAN=1` turns on local network mode. On the same LAN, ssh goes straight to the machine and uses the tunnel only as a fallback. On WSL this needs mirrored networking and one Windows firewall rule, and setup prints both.

- `BN_TUNNEL_NICK=<name>` gives the machine a nickname (letters, digits, dashes). The hostname stays its real name (`hostname` shows it). The nickname leads the terminal title and tmux status bar, shows in `workspan machine tunnels`, and is an ssh alias on the other machines (in lowercase). It is saved on the machine (`~/.config/bn/tunnel.conf`) and recorded in the notes repo (`bn/tunnel.conf`, one `[machine "<hostname>"]` section each), so a rebuilt machine gets it back.

A signed-in machine enrols itself within 5 minutes even without setup. Opt out with `BN_TUNNEL_AUTO=0 workspan run tunnel-setup` (saved per machine in `~/.config/bn/tunnel.conf`, not `~/.gitconfig`).

## Join a machine over plain ssh (a VPS, a LAN box)

No Dev Tunnels account is needed when this machine can already `ssh` to the other one with a key:

```sh
workspan machine join <name> <user@host[:port]>     # e.g. workspan machine join contabo root@161.97.172.122
```

Run it once, on the machine you are on (usually the laptop). It writes a `# >>> bn mesh <name> >>>` block into `~/.ssh/config`, trusts the other machine's key here, and holds a reverse forward (`ssh -R`, tmux window `bn-tunnels:mesh-<name>`) from that machine's loopback to this machine's sshd. It also writes a block for this machine into the other one's `~/.ssh/config`, so `ssh <this-machine>` works from there even though this machine is behind NAT. It ends by proving both directions.

- This machine needs an sshd for the way back: macOS Remote Login on, or workspan's user-level sshd (started on demand on Debian/Ubuntu).
- `--back user@host[:port]` when this machine is reachable directly (no reverse forward); `--no-back` for one way only.
- `workspan machine mesh` shows each node: ssh each way, its workspan version, its live agents. `workspan machine leave <name>` undoes the join on both sides.
- The watchdog (`tunnel-auto`) keeps mesh nodes too: a dead forward window, a stale shared connection after sleep, or a port held by a dead session on the node is repaired within a pass. Mesh nodes show in the tmux `⇄` segment.
- A machine on the mesh both ways is just another tunnel host to `workspan agent msg`, `workspan agent live --mesh` and `workspan agent launch --host`.

## See the mesh

```sh
workspan machine tunnels
```

This lists every host on the account, including ones this machine has not connected to yet. For each it shows the route (`tunnel :<port>` or `LAN <ip>`), whether anything is hosting its tunnel (`HOST-END`), and a reason when it is down. The reason is the machine's own report when there is one ("devtunnel is signed out", "silent since 20:10"). Reports travel as `refs/heads/bn-status/<machine>` in the work-notes repo, so they still say something when the machine itself is off. It takes about 10 seconds. The `⇄` segment in the tmux status bar shows only connections whose latest watchdog check passed. Disconnected hosts stay in `workspan machine tunnels`, not the bar; `⇄ ?` means the watchdog cache is stale.

## Run an agent on another machine

From the worktree of the branch, on this machine:

```sh
workspan agent launch claude --host <machine>
```

`--host auto` lets the mesh choose: a machine that is not under load or swap pressure and has the harness and every `--need <label>` (`os:linux`, `skill:<name>`, `pool:<repo>`; `workspan worker status` lists a machine's labels). A warm pool slot for the repo wins, then the most free memory. It prints the choice and why each other machine was passed over, and this machine counts too.

The agent starts in a tmux window on that machine (session `<repo>`, window named after the branch). If the branch has no checkout there yet, `workspan wt add` makes one, which needs the branch pushed. If the branch's window is an idle shell, the agent starts in that shell, so you are back at the prompt when it exits. This terminal only attaches:

- A dropped connection, a sleeping laptop, or a closed terminal does not stop the agent. The view attaches again by itself while the window exists.
- Detach with the tmux prefix and `d`. Running the same command again attaches to the running agent. It never starts a second one.
- The first run of a harness on a new machine may stop at its login or onboarding screen. Finish it in the attached view.

## Edit files on another machine

```sh
workspan edit remote <machine>
```

From the branch's worktree here. nvim runs on that machine, in a tmux window there, with that checkout's files, LSP and git. This terminal is its UI. A dropped connection reconnects to the same editor, with the same buffers and undo. `:detach` leaves it running (run the command again to come back), and `:qa` quits it. If that worktree already has a `workspan edit` nvim there, you share it.

## See a plan an agent made on another machine

```sh
workspan plan view --host <machine>
```

This copies the newest plan HTML artifact from that branch on the machine and opens it in the browser here (the Windows browser from WSL). No port forwarding is needed. For a live page instead (a Lavish session, a dev server on that machine), add `--port <n>`: it forwards the port, opens `http://localhost:<n>`, and forwards again after a drop until Ctrl-C. Without `--host` it opens the newest plan HTML here. A remote agent should use `workspan plan path` to locate the active plan and save HTML beside it rather than guessing a storage path.

## Talk to agents on other machines

```sh
workspan agent msg <repo:branch> "..."
```

This works wherever the target runs, in one ssh when workspan knows where it is. An agent launched from here with `--host` goes straight to that machine. Any other target is looked up in the mesh directory: who runs which agent where, refreshed by the watchdog every pass. If the directory is stale or wrong, workspan asks every mesh machine (tailnet, tunnel and `workspan machine join` machines) and hands the message to the one that has it. A remote agent replies the same way, so an agent on a Cloud PC or a VPS can answer the coordinator on the laptop. Every message carries an id, so a retry after a lost confirmation is not typed twice. For a question that needs its answer, `workspan agent ask <repo:branch> "..." --wait 300` blocks until the other agent runs `workspan agent reply <id> "..."` and prints the answer, wherever either agent runs. A target live on two machines is refused, not guessed. Replies need the laptop to be reachable back: the tailnet, a hosted tunnel, or a `workspan machine join`. `workspan agent live --mesh` lists every agent on every machine from the directory and says how old it is; `--fresh` asks every machine now. A machine that "did not answer" is down or has no workspan.

## Run commands on another machine

- A quick command: `ssh <machine> '<command>'`. It rides one shared connection per machine, so repeated calls cost well under a second.
- Anything longer than a minute (builds, installs, clones) goes in a tmux window there, never on a bare ssh session: a tunnel blip kills the session and everything under it. `remote-job.sh` does this — window in the host's `bn-jobs` session, login shell, log, exit marker — so do not hand-write heredocs and marker loops:

  ```sh
  J=~/.config/bn/repo/config/jobs/remote-job.sh
  sh $J <machine> start build 'cd ~/projects/worktree/bn/main && git merge --ff-only origin/main && ./build.sh'
  sh $J <machine> follow build    # streams the log, survives drops, exits with the job's code
  sh $J <machine> status build    # running / exited N / unknown
  ```

  For several machines, start each, then run the `follow`s in one background command and wait once.
- A remote non-login shell has neither workspan's install dirs nor nvm on its PATH (nor Homebrew on a Mac). Start with `export PATH=$HOME/.bn/bin:$HOME/.bin:$HOME/.local/bin:/opt/homebrew/bin:$PATH`, or use `bash -lc` with `source ~/.nvm/nvm.sh`.
- The remote login shell may be zsh, which expands a bare `=word` to a command path (`tmux list-windows -t =workspan` fails with "workspan not found"). Quote targets as `'=bn'`, or run the command under `sh -c`. zsh also does not split an unquoted `$var` into words, reads `$var:r` as a modifier (write `${var}:...`), and treats `(x86)` in an unquoted word as a glob.
- PowerShell from WSL: a multi-line script breaks under `powershell.exe -Command -`; send it with `-EncodedCommand` (UTF-16LE, base64). Files in Windows repos are CRLF: edit bytes and keep the `\r\n`.
- In this agent's own shell, `git` may be a wrapper function that fails on `/mnt/c` paths: use `command git` there.

## Work efficiently across machines

- **Look before acting.** `workspan machine tunnels` (about 10 seconds) says which machines are up, their names, and why one is down. Start there instead of probing each machine with ssh.
- **Git on a machine without credentials: push to it, never pull on it.** `git push ssh://<machine><repo path> <ref>:refs/remotes/origin/<ref>`, then `git merge --ff-only origin/<ref>` there. The same works for the notes repo and the nvim config. A `git pull` there hangs on a username prompt.
- **Pick the GitHub account for https pushes.** `gh` can hold two accounts; the active one is used. A work notes repo and personal repos may need different ones: `git -c credential.helper= -c 'credential.helper=!gh auth git-credential' push https://github.com/<owner>/<repo>.git <branch>` with the right account active, or push over ssh.
- **A notes push that GitHub rejects (GH013)** may contain a secret in an unpushed commit.
  Stop publishing and report the affected path without revealing the secret. Request credential
  revocation if exposure is suspected. Any scoped history repair requires explicit approval and
  confirmed ownership; never reset, recommit, or push shared notes automatically.
- **Settings for one machine never go in `~/.gitconfig`.** It is synced by dotfiles to every machine. workspan's tunnel settings live in `~/.config/bn/tunnel.conf`.
- **Check the workspan binary against the config.** A machine with an old `workspan` and a new `bn/main` prints TOML errors and runs unknown jobs as queued tasks. The published release lags `main`; build with `./build.sh`. `workspan --version` must match `git -C ~/projects/worktree/bn/main log -1 --format=%h`.
- **Test destructive recovery on a machine that can take it**, and say what it will kill first (a WSL shutdown kills running builds there).
- **Socket paths stay under 108 bytes.** An ssh `ControlPath` or nvim socket in a deep scratch directory fails with "path too long".

## Upgrade workspan everywhere

```sh
sh ~/.config/bn/repo/config/jobs/machine-upgrade.sh            # dry run: what each host would do
sh ~/.config/bn/repo/config/jobs/machine-upgrade.sh --go [machine...]
```

It fast-forwards each machine's main worktree to this machine's `origin/main` (pushing over ssh
when the machine has no GitHub credentials, so nothing hangs on a login prompt), builds with
`./build.sh` and runs `workspan run tunnel-setup` as a `remote-job.sh` job on every machine at
once, then checks each machine's `workspan --version` hash against `origin/main`. Default: every
tunnel host. `workspan run fleet` shows the same hashes at any time.

To try an unmerged branch on another machine, remember that workspan's bare clones fetch only `main`: `git pull` in that branch's worktree fetches nothing new. Use `git fetch origin <branch> && git merge --ff-only FETCH_HEAD`, then `./build.sh`.

## Keep machines up

- **WSL keeper** (`workspan run wsl-keepalive`, which setup does): holds the distro open once you are signed in to Windows, and stops Windows sleeping on AC power. It fires at sign-in and every 5 minutes, so a WSL that stopped while you stayed signed in comes back within 5 minutes. Before, it only came back at your next sign-in.
- **Boot task** (`sh wsl-keepalive.sh boot`, one UAC prompt): starts the keeper at boot, before anyone signs in, so a host comes back after an overnight Windows Update. It did not start on an Entra-joined laptop signed in with a domain account. The script removes it again in that case, so test it on each machine.
- **Hosting a WSL machine** without the boot task: it stays down after a reboot until someone signs in.

## When something is wrong

| Symptom | Cause | Fix |
|---|---|---|
| A machine is missing from `workspan machine tunnels` | It has no tunnel on this account: never set up, signed out, a different devtunnel account, or workspan older than the first-run fix | On it: `devtunnel user show`, upgrade workspan, `workspan run tunnel-setup` |
| `DOWN`, `HOST-END no` | Nothing hosts its tunnel: the machine is off or asleep, WSL stopped, or devtunnel is signed out there | Its report line says which. Sign in to that machine, or run `sh wsl-keepalive.sh boot` there |
| `Permission denied (publickey)` | This machine's key is not on the GitHub account the host trusts, or the host has not re-read the keys | `workspan run tunnel-setup` here, then `workspan run tunnel-host` there |
| `silent since <time>` | Its watchdog stopped reporting: off, asleep, or the watchdog died | Wake or sign in to it; check `workspan machine tunnels` there |
| The agent view says "lost the connection" | The tunnel dropped. The agent keeps running | Wait; the watchdog rebuilds the tunnel within about a minute and the view attaches again |
| `workspan agent launch --host` says "no checkout there, and none could be made" | The branch is not pushed, so `workspan wt add` there could not check it out | `git push -u origin <branch>`, then launch again |
| `git pull` asks for a username on a remote | That machine has no GitHub credentials | Push to it over ssh (see "Upgrade workspan everywhere") |
| `workspan machine tunnels` says "report not published yet" on a machine | Its notes repo cannot push (no GitHub credentials there) | `gh auth login` and `gh auth setup-git` on that machine |
| A new nickname does not show on the other machines | They re-read nicknames on their 15-minute reconnect pass | `workspan run tunnel-connect` on each of them |
| `devtunnel` dies with "Couldn't find a valid ICU package" | A .NET program, and the machine has no libicu | Current workspan wraps it; or `sudo apt-get install -y libicu-dev` (dotfiles installs it) |
| `workspan run tunnel-setup` prints TOML errors and "queued bn/run-tunnel-setup" | The installed `workspan` is older than `bn/main` | `./build.sh` in `bn/main` (the published release is older still) |
| `workspan machine tailnet` says `check` | The tailnet ACL's SSH rule has `"action": "check"` | Change it to `accept` for your own devices in the admin console's access controls |
| `workspan machine tailnet` says `nossh` | Tailscale SSH is off there, so no host keys are published | `sudo tailscale set --ssh` on that machine |
| `workspan machine tailnet` says `nobn` | The machine is up but has no workspan | Install workspan there |
| `workspan machine tailnet` says `down` with "Permission denied" | Wrong login user for that machine | `[hosts.<name>] user = "<user>"` in config.toml |
| `Host key verification failed` between two machines | The first connection needs the host key recorded; old tunnel blocks did not do it unattended | `workspan run tunnel-connect` there (writes `StrictHostKeyChecking accept-new`), or `ssh <machine> true` once by hand |

## Don't

- Don't run a long job over bare ssh. Use a tmux window on the remote.
- Don't kill `bn-tunnels` windows by hand to "fix" a tunnel. The watchdog restarts a dead forward itself, and `workspan machine tunnels` says what is actually wrong.
- Don't pass a host name you did not get from `workspan machine tunnels` or `~/.ssh/config`. workspan refuses anything that could be read as an ssh option.
- Don't sign a machine in to Dev Tunnels with a second account "to test". It splits the mesh in two.
- Don't `pgrep -f`/`pkill -f` with a pattern your own command line also contains; it finds (or kills) the command doing the looking. Match on the process name and parent instead.
- Don't leave a background waiter running after you change the job it waits for; stop it, or it waits forever on a marker that will never appear.

## Share a local port (dev tunnel) (was dev-tunnel)

### When asked to open a tunnel, do this

Don't explain the options — open it. Only stop to ask if step 1 is genuinely
ambiguous.

1. **Settle exposure.** If they said "share with X" or named a person, that is a
   Dev Tunnel. If they said "my other machine"/"my phone on the same account",
   that is Tailscale. Default a Dev Tunnel to **authenticated** (no
   `--allow-anonymous`) unless they asked for a link anyone can open — and if they
   did, say so in your reply, once, plainly.

2. **Confirm the authorized port is actually serving.** Ask if the intended service or port
   is unclear. Expose only explicitly authorized ports, never an adjacent service by default.
   A tunnel over a dead port looks broken
   and wastes the round trip:

   ```bash
   ss -tln    # identify only the authorized service's listening port
   ```

   Nothing listening → the app is the problem, not the tunnel. Say so and stop; get the dev server up first.

3. **Check the tool exists**, and install it only if they want that:

   ```bash
   command -v devtunnel || echo "not installed"
   devtunnel user show 2>/dev/null || devtunnel user login   # login opens a browser
   ```

4. **Run it in its own named window** — it holds the foreground for as long as the
   tunnel lives, so it must not share a pane with anything else:

   ```bash
   tmux new-window -d -t "$(tmux display-message -p -t "$TMUX_PANE" '#S'):" -n devtunnel \
     'devtunnel host -p <authorized-port> --protocol https; exec zsh'
   ```

5. **Report the URL**, read from that window's output — not guessed, not
   constructed. Wait for it to appear rather than replying before it exists:

   ```bash
   tmux capture-pane -p -t "<session>:devtunnel" -S -40 | grep -Eo 'https://[a-z0-9-]+\.devtunnels\.ms[^ ]*'
   ```

6. **Verify from outside** before calling it done — see the section below.

Tearing down is Ctrl-C in that window, or `tmux kill-window -t <session>:devtunnel`.
Do it when they say they're finished, and mention that a forgotten tunnel stays
open.

---

Three ways to reach a local dev server from elsewhere. They are not
interchangeable — pick by **who needs access**, not by which one you remember.

| you want | use | who can reach it |
|---|---|---|
| share a running app with a colleague, or open it on a phone | **Dev Tunnels** | anyone with the URL (or your tenant, if not anonymous) |
| your own other machines, permanently | **Tailscale** | only devices on your tailnet |
| one port, one session, a machine you already SSH to | **SSH forwarding** | just you |

Infer it from what they said and act; ask only when it is genuinely ambiguous.
"Share this" and "reach my desktop" have different answers, and the first one puts
a port on the public internet.

### Dev Tunnels (Microsoft) — sharing outward

To share only the explicitly authorized dev-server port (substitute its validated numeric value):

```bash
devtunnel host -p <authorized-port> --protocol https
```

The default requires authentication. Add `--allow-anonymous` only when anonymous access was
explicitly requested: **anyone with the URL can then reach it, unauthenticated**.
Say plainly which access mode you used.

Not installed by default — check `command -v devtunnel` first. Install:

```bash
curl -sL https://aka.ms/DevTunnelCliInstall | bash
devtunnel user login          # opens a browser
```

Run it **beside** the dev server, not instead of it: `workspan build start` holds the
foreground and waits on both ports, so the tunnel needs its own pane or window.
Every explicitly authorized port must already be listening; check with `ss -tln`
— or the tunnel serves nothing and looks broken.

### Tailscale — your own machines

The mesh already runs on it (see "Put a machine on the tailnet"). A private mesh: each machine gets a stable IP and name, nothing is exposed
publicly, and it survives reboots and network changes. Right answer for "reach my
desktop from my laptop", wrong answer for sharing with a colleague.

`cask "tailscale"` is in the dotfiles Brewfile for macOS. On Linux/WSL:

```bash
curl -fsSL https://tailscale.com/install.sh | sh
sudo tailscale up
tailscale status              # names + IPs of your devices
```

Then reach the app at `http://<machine-name>:3000` from any device on the tailnet.

**On WSL specifically:** `.wslconfig` here sets `networkingMode=mirrored`, so WSL
shares the Windows host's network interfaces. A port bound inside WSL is reachable
at the Windows machine's address without the usual `netsh portproxy` dance — so
Tailscale installed on **Windows** already covers the WSL ports. Installing it
inside WSL as well is usually redundant; check the Windows side first.

### SSH forwarding — nothing to install

For a machine you can already SSH to, and only for yourself:

```bash
# pull a remote port to your local machine
ssh -N -L 3000:localhost:3000 user@remote

# push a local port out to a remote machine
ssh -N -R 3000:localhost:3000 user@remote     # needs GatewayPorts on the remote
```

`-N` means "no shell, just forward". It holds the terminal, so give it its own
pane and expect it to look idle — that is success, not a hang.

### Before declaring it working

Verify from the **other** side, not this one. A tunnel that resolves locally proves
nothing:

```bash
ss -tln | grep -E ':(3000|3001)'    # is the app even listening here?
curl -sS -o /dev/null -w '%{http_code}\n' <tunnel-url>
```

If the app isn't listening yet, fix that first — the tunnel is not the problem. Get the dev server up first.

### Rules

- **Never add `--allow-anonymous` without saying so.** It publishes the port.
- **Never tunnel a server holding real customer data** to an anonymous URL.
- Tunnels and forwards are long-running: give each its own named window, and warn
  that closing it drops the connection.
- Tear down when done — `devtunnel host` stops with Ctrl-C, and a stale tunnel is a
  live door into your machine.
