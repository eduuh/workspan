---
name: dev-ports
description: "Open a dev server running on this machine in the browser of the computer the user is connected from, over SSH. Use when you start, or are asked to open, a local server while the user is on another machine over SSH."
when: A dev server is running here, but the user is sitting at a different computer connected over SSH.
keywords: [dev server, dev ports, localhost, local testing, open in browser, forward, forwards, ssh, laptop, worktree, preview, vite, port]
---
# Dev servers on the user's own localhost

The user's computer attaches to this machine, never the reverse: `localhost` here is not theirs until
they forward it. Keep the same port number on both ends, because sign-in callbacks, CSRF checks and
hot reload are tied to `http://localhost:PORT`.

1. **Confirm they are remote.** `SSH_CONNECTION` starts with their address; `tailscale whois ADDRESS`
   names the device and its OS. Inside tmux the value can be left over from an older connection, so
   ask when it matters. If they are at this machine, give the plain URL and stop.
2. **Find the ports, never guess them.** Use the project's own listing from the worktree in question
   (wira360: `npm run dev:ports`; each pool slot has its own ports), then keep only those `ss -ltnp`
   shows listening. Include the web port and any port the browser is sent to directly, such as the
   API for a Google sign-in callback. Leave out databases unless asked.
3. **Hand over one command for their computer**, with one `-L` per port and every worktree they want
   in the same command. It is the same in PowerShell, macOS and Linux:

   ```text
   ssh -N -o ExitOnForwardFailure=yes -L 1421:localhost:1421 -L 5050:localhost:5050 station
   ```

   Say it runs on their computer, not here, and that it prints nothing while it works. List the URLs
   to open. Keep `localhost` as the target, since many dev servers listen only on `::1`. If their
   computer has Workspan, `workspan machine ports forward HOST PORT` does the same and is managed.
4. **Stopping.** Ctrl-C or a dropped connection closes every forward. A stopped server just refuses
   until it is started again on the same port; the forward need not be reopened.

**No command at all.** If they want this on every connection, offer `LocalForward 1421 localhost:1421`
lines, one per port, under this machine's `Host` in their own `~/.ssh/config`. It covers only the ports
listed and only clients that read that file. A second connection warns that the ports are taken, and
closing the first closes the forwards.

**If it fails.** "Address already in use" means their computer already uses that port: stop that
program or run the server here on another port, rather than mapping to a different number. "Connection
refused" in the browser with the forward up means the server here is not listening.

Never bind a dev server to every interface, open a public tunnel or change sshd or the firewall to get
around this. For a phone, a colleague or a link to share, use the `multi-device` skill instead.
