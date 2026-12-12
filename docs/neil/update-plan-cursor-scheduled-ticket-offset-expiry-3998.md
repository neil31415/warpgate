# Bastion update: scheduled-ticket expiry

This plan is not the deploy candidate. The v0.32.0 rebase, including this fix and Tess's review of it, is in `docs/neil/update-plan-v0.32.0.md`.

Tess reviews this plan and the pull request before Neil copies anything onto the bastion. Neil does the live update himself. Do not deploy until Tess says the build is ready.

The change is a new `warpgate` binary only. There is no database migration. The two requests that already show Expired stay Expired; recreate them if that window is still needed.

## What went wrong

A window sent as `2026-12-12T10:00:00-05:00` is 15:00 UTC. SQLite stores that timestamp as text. The five-second sweep compared the text to a UTC `Z` value, so `10:00-05:00` became less than `10:00:00Z`. The log line `Expired 2 unactivated ticket requests` at 10:00:05 UTC is that comparison. The real end was 15:00 UTC. Duration-only tickets were unaffected because both sides of their grace comparison are UTC.

This build compares instants (`unixepoch` on SQLite). An approval made hours before the window stays approved, the credential is usable at `valid_from`, and it expires at the real `valid_until`. Unused duration-only approvals still expire after `ticket_approval_grace_seconds` (default 24 hours) counted from approval.

## Binary this plan was written against

- Branch: `cursor/scheduled-ticket-offset-expiry-3998`
- Implementation commit: `9b679844cbb35a166b8344d643e737d8fbdab8dc`
- Built with `cargo build --release -p warpgate` (default SQLite feature, production UI embedded)
- `warpgate version`: `v0.31.1-neil2-1-g9b679844`
- sha256: `af4939209e3660a33ad2c06ea3ce892b0e0962d9a00a4aef0fd69c1b9b5d8760`
- size: 156177968 bytes

A rebuild on another machine will not have this hash. `git describe` and the embedded UI are compiled in. Record the sha256 of the file you are about to install, and keep that note with the previous binary.

There is no new tag. `warpgate version` on this commit is `v0.31.1-neil2-1-g9b679844`, not bare `v0.31.1-neil2`.

## 1. Snapshot and backups

On the Proxmox host, snapshot the bastion VM while it is running. Name the snapshot so it is obvious it is the pre-update point, including the date.

Then, on the bastion, find the unit and the files it actually uses:

```sh
systemctl list-units --type=service | grep -i warpgate
ps -eo pid,lstart,args | grep -i '[w]arpgate'
```

The process command line has the config path (`--config`). In that file, `store.database_url` is a SQLite directory. The database file is `<that directory>/db.sqlite3`, relative to the config file. Also copy any `db.sqlite3-wal` and `db.sqlite3-shm` beside it if they exist.

Stop the service, then copy. A copy taken while Warpgate is running can be a half-written WAL.

```sh
sudo systemctl stop <unit>
sudo install -d /root/warpgate-backup-2026-12-12
# replace these paths with the ones from the unit and the config
sudo cp -a <binary> /root/warpgate-backup-2026-12-12/warpgate
sudo cp -a <config>.yaml /root/warpgate-backup-2026-12-12/
sudo cp -a <db-dir>/db.sqlite3 /root/warpgate-backup-2026-12-12/
sudo cp -a <db-dir>/db.sqlite3-wal <db-dir>/db.sqlite3-shm /root/warpgate-backup-2026-12-12/ 2>/dev/null || true
sha256sum /root/warpgate-backup-2026-12-12/warpgate
```

Keep the Proxmox snapshot until the new binary has been through a real scheduled window.

## 2. Identify the running build

The live process was already identified as `v0.31.1-neil2` (`beed779e`), which includes the audit fix `7510ee7e`. Confirm it again before swapping:

```sh
sudo <binary> --version
sha256sum <binary>
```

- `v0.31.1-neil2` with no `-g` suffix is tag `v0.31.1-neil2` (`beed779e`). That is the current bastion build.
- `v0.31.1-neil1` is the older tag (`8d96ceb4`). It does not contain `7510ee7e`. This update is not that rollback point.
- The process has been up since Dec 8, so the version in the startup log is the running binary. `--version` on the file matches it without a restart.

Write down the version string and the sha256 from this step. That is the rollback binary.

## 3. Swap the binary

No reboot. The disk stays unlocked.

```sh
# service is still stopped from the backup step
sudo install -m 0755 <new-binary> <binary>
sha256sum <binary>
sudo systemctl start <unit>
sudo systemctl status <unit> --no-pager
sudo journalctl -u <unit> -n 50 --no-pager
```

The new log line `Warpgate` includes the version. It must be `v0.31.1-neil2-1-g9b679844`, not `v0.31.1-neil1` and not bare `v0.31.1-neil2`.

## 4. If a reboot happens anyway

Do not reboot for this update. If the VM reboots for another reason, the LUKS disk waits at the console until Neil unlocks it, the same as every boot. Unlock it from the Proxmox console, let the guest finish booting, then check `systemctl status <unit>`. Nothing in this update changes the unlock.

## 5. Checks after start

1. The service is active and the version in the log is the new commit.
2. An existing duration-only ticket still works. Those were not part of the bug.
3. Create a self-service request whose window is a few hours ahead, timezone `America/New_York`, with `valid_from` and `valid_until` and no `duration_seconds`. Approve it. Wait at least 15 seconds (the sweep is 5 seconds). Status stays `Approved`, `ticket_id` is empty, and the log does not say `Expired N unactivated ticket requests`.
4. On that row, the API `valid_until` still has the `-05:00` offset (or an equivalent instant). In UTC that instant is five hours after the wall clock, not equal to it.
5. Activate it only if you want the secret now. It will not authenticate until `valid_from`. After `valid_until` it will fail closed.
6. Leave one request scheduled for a later real window (hours ahead, not a few minutes). In the morning, before the window, it is still `Approved`. During the window, activate and connect. After the window, the unactivated request is `Expired`, and an activated ticket stops working.

The two requests from Friday night are already `Expired`. This binary does not turn them back to `Approved`.

## 6. Rollback

Stop the service, put the backup binary back, start the service. No reboot.

```sh
sudo systemctl stop <unit>
sudo install -m 0755 /root/warpgate-backup-2026-12-12/warpgate <binary>
sha256sum <binary>   # must match the hash recorded in step 2
sudo systemctl start <unit>
```

Restore the database file only if the new process wrote something you need to throw away. Stop the service first, replace `db.sqlite3` (and remove a leftover `-wal` / `-shm`), then start. A Proxmox snapshot rollback discards everything written since the snapshot, including new tickets and session history. Prefer the binary swap. Use the snapshot only if the VM itself is unhealthy.

## 7. Tess, then Neil

Tess reads the pull request, this plan, and the test results. Neil does not copy the binary to the bastion until Tess has said it can go. Neil then does sections 1 through 5 himself.
