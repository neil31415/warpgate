# Bastion update: v0.32.0 plus the scheduled-ticket expiry fix

Tess reviews this plan and the pull request before Neil copies anything onto the bastion. Neil does the live update himself. Do not deploy until Tess says the build is ready. Nothing in this update contacts the bastion.

This replaces `docs/neil/update-plan-cursor-scheduled-ticket-offset-expiry-3998.md` as the deploy candidate. That pull request stays open and unmerged. This deploy is one binary and one database migration, not a second swap later.

## What this build is

Upstream Warpgate v0.32.0 (`6e918843`), then the fork's work from `base-v0.31.1` (ticket windows, the session sweep, the approving-admin stamp, the approve/deny race), then the instant comparison for ticket windows, then the same comparison for API-token expiry and role-assignment expiry. New timestamp writes are stored as UTC RFC 3339 (`Z`).

`unixepoch` (SQLite 3.38+) parses offsets. The binary links SQLite 3.54.1. `unixepoch` truncates to whole seconds. A row whose expiry is in the same second as `now` is not yet expired. The tests sit hours or tens of seconds away from `now`, so that truncation is not what they are checking. Rust still treats the exact instant as expired (`expires_at <= now`); the SQL `>` used for "still active" matches that once both sides are whole seconds. Inside one second the SQL check can be up to a second later than the in-memory check.

Unreadable text is not a missing expiry. SQL NULL stays open (a token or role with no expiry, a duration-only request). Text that `unixepoch` cannot parse is treated as already past, so the row expires or stops being valid. Retention does not treat that row as a live ticket, which is the same as an expired ticket.

## Binary this plan was written against

The binary is the implementation commit named here. The documentation commit that records this hash does not change the binary.

- Branch: `base-v0.32.0`
- Implementation commit: `272d6455ede780d8f5ddd7d380967f7ff7829fa2`
- `warpgate version`: `v0.32.0-11-g272d6455`
- Features: `mysql,postgres,rdp-openssl-tls` added to the default `sqlite` feature
- sha256: `e2a5a035dd9fae21ae64c09c09441eecbfbe15e0b8fdea36c0d68615f5ba02ea`
- size: `163958744` bytes
- Recipe: `/opt/cursor/artifacts/BUILD-RECIPE.md`
- Binary copy: `/opt/cursor/artifacts/warpgate.gz` (gzip -9; `gunzip -c warpgate.gz > warpgate`). The sha256 above is the uncompressed file. The gzip is sha256 `8ee8a6da631e7254f8e9ebb3d37ff69b4b6b760243581591072b855ce5ad6bf1`, 51613638 bytes.

`warpgate --version` is not a flag. It exits with "unexpected argument found". The command is `warpgate version`.

A rebuild on another machine will not have this hash unless it uses the same commit, the same `SOURCE_DATE_EPOCH`, the same toolchain, and the same features. Record the sha256 of the file you are about to install.

There is no new tag.

## What went wrong, and what else had the same bug

A window sent as `2026-12-12T10:00:00-05:00` is 15:00 UTC. SQLite stores `OffsetDateTime` as RFC 3339 text. A bare `<` against a UTC `Z` value makes `-05:00` look earlier than it is, and `+05:30` look later. The late case fails open: the row stays valid after the real instant. The five-second sweep logged `Expired 2 unactivated ticket requests` at 10:00:05 UTC. The real end was 15:00 UTC.

The same text comparison was still in two other filters:

- `warpgate-core/src/config_providers/db.rs` `validate_api_token`: `ApiToken.Expiry` compared with `> now`. That expiry is supplied by the client.
- `warpgate-db-entities/src/UserRoleAssignment.rs` `active_condition`: `expires_at > now` means active. `Model::expired()` is `expires_at <= now`. Those agree only when the comparison is by instant. This expiry is set by an admin.

Both now use `instant_after`. New rows are rewritten to UTC in `before_save` on `Ticket`, `TicketRequest`, `ApiToken`, and `UserRoleAssignment`. `update_many` does not run `before_save`; those call sites write server `now_utc()` or copy a value that was already normalised.

### Every timestamp column compared with `now` or a cutoff

SQLite instant comparison (`unixepoch`, unreadable text fails closed):

- `warpgate-core/src/ticket_requests.rs` — `ticket_requests.valid_until` against `now` in the expiry sweep.
- `warpgate-core/src/services.rs` — `tickets.expiry` against `now` when closing sessions whose ticket has expired.
- `warpgate-core/src/db/mod.rs` — `tickets.expiry` against `now` when deciding which tickets retention still protects. SQL NULL stays protected. Unreadable text does not.
- `warpgate-core/src/config_providers/db.rs` — `api_tokens.expiry` against `now`.
- `warpgate-db-entities/src/UserRoleAssignment.rs` — `user_roles.expires_at` against `now` in `active_condition` (also the user/role relation filter).
- `warpgate-core/src/cluster.rs` — the session-lookup test passes `instant_before` on `tickets.expiry`. That is a test-only change. Production session close is the `services.rs` call above.

Left as ordinary `<` / `>`. Both sides are timestamps this process wrote in UTC, not a client or admin offset. On SQLite that is `Z` text against `Z` text. A fractional second can mis-order by less than a second because the text is longer. Postgres and MySQL compare real timestamps.

- `warpgate-core/src/ticket_requests.rs` — `ticket_requests.resolved_at` against the grace cutoff. Grace applies only to duration-only approvals, and `resolved_at` is the server clock.
- `warpgate-core/src/approvals/mod.rs` — `session_approval_requests.resolved_at` against a cutoff.
- `warpgate-core/src/cluster.rs` — `user_sessions.started` against the orphan grace; `nodes.last_seen` against the heartbeat cutoff.
- `warpgate-core/src/db/mod.rs` cleanup — `provider_syncs.checked_at`, `log_entries.timestamp` (audit and recording), `ticket_requests.created`, `target_sessions.ended`, `user_sessions.ended`.
- `warpgate-protocol-http/src/session_storage.rs` — `http_sessions.expires` and `http_sessions.updated`.
- `warpgate-core/src/login_protection/service.rs` and `cache.rs` — `ip_blocks.expires_at`, `user_lockouts.expires_at`, `failed_login_attempts.timestamp`.
- `warpgate-db-entities/src/KubernetesSession.rs` — `kubernetes_sessions.created`.
- `warpgate-db-entities/src/SessionApprovalRequest.rs` — `session_approval_requests.started`.
- `warpgate-admin/src/api/logs.rs` — `log_entries.timestamp` against the admin query's before/after bounds.

No other raw SQL compares a timestamp column to `now`.

## Migrations

Forward. Sea-orm applies pending names. It does not use the numeric prefix, so `m00106_ticket_access_windows` (already applied on neil2) and `m00106_gitops_and_ssh_key_permissions` (new in 0.32.0) both run. The ticket migration keeps its name so a neil2 database does not report that file as missing. On a fresh database it is registered after `m00111_post_quantum_services`, so 0.32.0's migrations run first. On neil2 the ticket name is already in `seaql_migrations`, so those columns are not added twice.

`down` exists on the new migrations, but the old binary cannot open a database that records a migration name it does not have. Rollback is the database backup plus the old binary, not `migrate down`.

Tested on a scratch database: migrate to the neil2 point, apply `m00106_ticket_access_windows`, record that name, then migrate forward. Ticket columns, the new admin permissions, the post-quantum columns, and an empty pending list all come out. A second test runs the whole chain up, down one, and up one on a file-backed pool.

## What v0.32.0 changes for this bastion and for Nova

Nova posts `/@warpgate/api/ticket-requests` and reads ticket requests and `/api/info` with an API token, then SSHes with the ticket. Neil approves the request in the web admin.

- Creating a ticket request is `AuthedSession`, which accepts an API token, a browser cookie, or a cluster peer. That did not become cookie-only.
- Listing ticket requests on the user API is the same full-user gate (token or cookie).
- Approving or denying a ticket request in the admin API requires `TicketRequestsManage`. An admin API token still holds every admin permission. Neil's browser session still works.
- The cookie-only change is `POST /auth/state/:id/approve`, which approves an in-progress native SSH or Kubernetes login (`WebSessionUser`: cookie or cluster, not an API token). It is not ticket approval. Neil approving a waiting SSH login in the browser is unchanged. An API token cannot approve that login.
- `http.user_api_token_allowed_endpoints` already existed on v0.31.1. Unset or null means every endpoint. If the live config sets a list, Nova's `POST` and `GET` paths have to be on it. This update does not add a list.
- `GitopsManage`, `SshKeysCreate`, `SshKeysEdit`, and `SshKeysDelete` are copied from `config_edit` onto existing admin roles. A role without `config_edit` does not gain them. New roles start without them. No manual grant is required for a role that already has `config_edit`.
- Post-quantum policy columns default to empty. Clients are not forced onto a post-quantum key exchange. A classical client still connects. Nova's russh, which can offer ML-KEM, still connects. No `config.yaml` change is required for current behaviour.
- `ssh_post_quantum_host_key_enabled` is turned off by the migration when the `users` table is not empty, so clients that pinned the current host keys are not offered the ML-DSA hybrid key. The key material can still be generated into the parameters row. The offer stays off until an admin turns it on. Do not turn it on as part of this swap.
- Restarting drops live sessions, including SSH sessions that are up. Pick a quiet time. This is a restart, not a reboot. The LUKS disk stays unlocked. If the VM reboots for another reason, unlock it from the Proxmox console as on every boot.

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

Keep the Proxmox snapshot until a real scheduled window has passed on the new binary.

## 2. Identify the running build

The expected running build is `v0.31.1-neil2` (commit `beed779e`), which includes the audit fix `7510ee7e` and does not include the instant comparison. Confirm it on the bastion before swapping. Use the subcommand, not the flag:

```sh
sudo <binary> version
sha256sum <binary>
```

- `warpgate version` printing `v0.31.1-neil2` with no `-g` suffix is tag `v0.31.1-neil2` (`beed779e`). The on-disk sha256 recorded for that binary starts with `6723c19f`. Both have to match. That is the rollback binary.
- `v0.31.1-neil1` is the older tag (`8d96ceb4`). It does not contain `7510ee7e`. This update is not that rollback point.
- `warpgate --version` fails with "unexpected argument found". It does not print the version.
- The process has been up since Dec 8, so the version in the startup log is the running binary. `warpgate version` on the file matches it without a restart.

Write down the version string and the full sha256. That is the file you put back if you roll back.

## 3. Swap the binary

Do this when nobody is in a session. The restart closes live sessions.

No reboot. The disk stays unlocked. The first start applies the migrations. They are not reversed by putting the old binary back.

```sh
# service is still stopped from the backup step
sudo install -m 0755 <new-binary> <binary>
sha256sum <binary>
sudo systemctl start <unit>
sudo systemctl status <unit> --no-pager
sudo journalctl -u <unit> -n 80 --no-pager
```

The new log line `Warpgate` includes the version. It must be `v0.32.0-11-g272d6455`. It must not be `v0.31.1-neil1` or bare `v0.31.1-neil2`.

Watch the log for a migration error. A clean start has applied `m00106_gitops_and_ssh_key_permissions` through `m00111_post_quantum_services`. `m00106_ticket_access_windows` is already recorded on neil2 and is skipped.

## 4. If a reboot happens anyway

Do not reboot for this update. If the VM reboots for another reason, the LUKS disk waits at the console until Neil unlocks it, the same as every boot. Unlock it from the Proxmox console, let the guest finish booting, then check `systemctl status <unit>`. Nothing in this update changes the unlock.

## 5. Checks after start

1. The service is active and `warpgate version` is `v0.32.0-11-g272d6455`.
2. An existing duration-only ticket still works.
3. Create a self-service request a few hours ahead, timezone `America/New_York`, with `valid_from` and `valid_until` and no `duration_seconds`. The stored `valid_until` is the same instant and its text ends in `Z` (new writes are UTC). Approve it. Wait at least 15 seconds. Status stays `Approved`, `ticket_id` is empty, and the log does not say `Expired N unactivated ticket requests`.
4. Repeat with a `Z` window and with a `+05:30` window, each a few hours ahead. Both stay `Approved` across a sweep. The stored text ends in `Z` in all three cases.
5. Activate one only if you want the secret now. It will not authenticate until `valid_from`. After `valid_until` it fails closed.
6. Leave one request scheduled for a later real window (hours ahead). Before the window it is still `Approved`. During the window, activate and connect. After the window, an unactivated request is `Expired`, and an activated ticket stops working. That session close is the same sweep.
7. SSH login approval: start an SSH login that needs approval and approve it in the browser. That path is the cookie session. Nova's API token is not part of it. Then have Nova create a ticket request with the API token, approve that request in the admin UI, and SSH with the ticket.
8. Do not enable the post-quantum host key in this window.

The two requests from Friday night are already `Expired`. This binary does not turn them back to `Approved`.

## 6. Rollback

Stop the service. Put back both the backup binary and the backup database. The old binary does not start on a database this binary has migrated.

Checked locally: `unattended-setup` with this build wrote `m00106_gitops_and_ssh_key_permissions` through `m00111_post_quantum_services`. The previous binary (`v0.31.1-neil2-1-g9b679844`) then exited with `Migration file of version 'm00106_gitops_and_ssh_key_permissions' is missing` (and the same for `m00107` through `m00111`). `m00106_ticket_access_windows` is not in that list, because that binary has the file. The bastion's `v0.31.1-neil2` binary fails the same way on any 0.32.0 name.

```sh
sudo systemctl stop <unit>
sudo install -m 0755 /root/warpgate-backup-2026-12-12/warpgate <binary>
sha256sum <binary>   # must match the hash recorded in step 2
sudo rm -f <db-dir>/db.sqlite3-wal <db-dir>/db.sqlite3-shm
sudo cp -a /root/warpgate-backup-2026-12-12/db.sqlite3 <db-dir>/db.sqlite3
sudo systemctl start <unit>
sudo <binary> version
```

Putting only the old binary back, and leaving the migrated database, does not start. Restoring only the database and leaving the new binary migrates it forward again on the next start.

A rollback to `v0.31.1-neil2` also brings the text comparison back. Rows this build wrote are `Z`, and `Z` against `Z` does not expire early. Rows already stored as `-05:00` expire early again under that binary, including the positive-offset fail-open. That is why the database backup has to go back with the binary: the new database's `Z` rows are not readable by the old binary anyway, and the old database's `-05:00` rows are the ones the bug applies to.

A Proxmox snapshot rollback discards everything written since the snapshot, including new tickets and session history. Use it if the VM itself is unhealthy. Prefer the file restore above when the VM is fine.

## 7. Tess, then Neil

Tess reads the pull request, this plan, and the test results. Neil does not copy the binary to the bastion until Tess has said it can go. Neil then does sections 1 through 5 himself, at a quiet time.
