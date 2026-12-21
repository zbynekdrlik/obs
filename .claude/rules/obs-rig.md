---
paths:
  - "crates/obs-rig/**"
---

# obs-rig: the rig service (obs#151)

- dcontroller's rig-service contract v2 (https://github.com/zbynekdrlik/dcontroller/blob/main/docs/rig-service-contract.md) for the forked OBS. Read it before changing a field. A need it does not cover goes to dcontroller, never a parallel shape.
- OBS itself cannot carry §3: its plugins die with it. `obs-rig` runs next to camera-box's user unit `strih-obs.service` and starts or stops it through `systemctl --user`. camera-box installs both: the `obs-rig serve` user unit (`--listen`, `--unit`, `--state-file`) and an `ExecCondition=<bundle>/bin/obs-rig allowed --state-file …` drop-in on `strih-obs.service`. Without that drop-in the boot autostart starts OBS even when off; `serve` then stops it at its own start (`reconcile`, then every 30 s), a short window that holds devices.
- A change writes the state file first and the unit second. A second `PUT` during a change gets 409 (`try_lock`), nothing queues. systemctl answers an error: 400, the old state goes back. systemctl times out: 400, the asked state stays (systemd's job may still run) and the status shows a mismatch as `bad`. `reconcile` runs at start and every 30 s: off + a running unit = stop. It never starts OBS. There is no second systemctl call in the failure path, so a hang never holds the lock twice.
- `machine` comes only from `/etc/mediabox/machine.json` or `--machine-name`/`--machine-address`. Never a hostname fallback: a missing file is `health: bad` and no `machine`.
- Tests drive a recording fake of `systemctl` (`tests/fake-systemctl.sh`, mode 755, through a per-test link `<dir>/systemctl` whose directory holds the fake's state; an env var would race between parallel tests, and a written wrapper failed its exec with "Text file busy" about once in 100 runs, obs#173). `tests/serve_binary.rs` runs the shipped binary end to end and stops it with SIGTERM (what systemd sends; serve stops cleanly on SIGTERM and SIGINT), so llvm-cov writes its profile (SIGKILL would lose it).
- llvm-tools is not installable in the dev1 account (`rustup component add` fails); the 80 % coverage gate is judged in CI only.
- Every `systemctl` call is bounded (`unit::SYSTEMCTL_LIMIT`, 120 s, `kill_on_drop`): a hung user bus must not hold the change lock for ever. The state file is fsynced (file, then its dir) before a change is acknowledged, because `allowed` reads an empty file as "let OBS start".
- A corrupt state file fails open on purpose (`allowed` exits 0, status `health: bad`): a broken file must never black out a live show. dcontroller sees the problem and sets the state again.
- A change and a reconcile also take `state::try_lock` (an exclusive `flock` on `<state file>.lock`), so two obs-rig processes on the same files (one exiting on a taken port) never interleave: the second gets 409 or skips its round. `StateLock`'s Drop unlocks explicitly. A systemctl child forked while the lock is held shares the open file until its exec, and a plain close would leave the lock with that child for that moment (seen as a flaky test under parallel forks).
- A client meets 409 right after the start (the first reconcile still holds the lock) and asks again: the binary test does.
