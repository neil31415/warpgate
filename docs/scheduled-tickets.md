# Scheduled ticket windows

Tickets can be limited to an absolute interval, a weekly civil-time schedule, or both. The check lives in ticket authentication, so SSH, HTTP, MySQL, PostgreSQL, Kubernetes, RDP, and VNC all enforce it. An open session is closed on the same sweep that already ends sessions when a ticket or a role expires (about every five seconds).

## One-time window

A self-service request may send:

- `duration_seconds` only. The clock still starts when the user activates an approved request.
- `valid_from` plus `valid_until`. Both are absolute instants.
- `valid_from` plus `duration_seconds`. The server stores the resulting `valid_until`, which is what the approver sees.

`timezone` is an IANA name browsers can format (for example `Europe/Berlin`). Names such as `Factory` and `Etc/Unknown` are rejected. It is how the approval screen shows the window in the requester's zone; the instants themselves are UTC. The approver's own zone is the browser's.

An approved request that is not activated before `valid_until` expires. A duration-only approval expires if it is not activated within `ticket_approval_grace_seconds` of approval (default 24 hours, minimum 60 seconds, maximum 365 days). A value outside that range is rejected by the API. A hand-edited value that cannot be added to a timestamp does not expire approvals and does not stop the session sweep. Admins revoke an approved-but-unactivated request with `POST /ticket-requests/{id}/revoke`. An already activated ticket is removed by deleting the ticket, which also closes its sessions.

## Weekly schedule

Admin-created tickets and approved self-service requests accept:

```json
{
  "days": ["mon", "tue", "wed", "thu", "fri"],
  "start": "09:30",
  "end": "18:00",
  "timezone": "Europe/Berlin"
}
```

`end` is exclusive and must be later the same day. Overnight windows are rejected. The schedule also needs an overall `expiry` / `valid_until`. Evaluation converts the current instant into that timezone and compares the civil weekday and clock, so the window stays at 09:30–18:00 across DST. Both occurrences of a fall-back hour count as inside the civil window. A spring-forward gap is simply a time that does not exist.

Connections outside the window, including before `valid_from` and after a windowed ticket's end, fail with `outside allowed access window`. A plain expiry with no start and no schedule still fails the way it did before, without that text. Presenting a valid secret outside its window does not spend a use and does not count as a failed login.

## Limits

`ticket_max_duration_seconds` (global, or the target override) caps a one-time window and each day of a weekly schedule. `ticket_max_schedule_span_seconds` (default 90 days, blank means no extra cap) caps the span from a schedule's start to its overall end. Admin tickets that only set an expiry are not newly capped.

## Why a ticket is not scoped to a role

[Upstream issue #1699](https://github.com/warp-tech/warpgate/issues/1699) also asks for a ticket granted to a role, with membership checked when someone connects. A Warpgate ticket is a secret bound to one `user_id`. Authentication looks the secret up, spends a use, and authorizes that user. A role-scoped credential would be a shared secret (anyone who has it and the role) or no secret at all. Sharing the secret breaks the per-user audit trail and the use counter. Access with no secret is a role-to-target grant, which already exists and already has its own expiry. A weekly schedule belongs on that grant if every member of a role should share one window; that is a different model from tickets, so this change does not add it.

## What is prevented

- The approver sees the stored `valid_from`, `valid_until`, timezone, and schedule. Approval does not recompute the window, so the screen and the ticket match.
- Activation of an absolute window copies those instants. It does not start a new clock at activation time. If the window has ended, or policy was tightened below the approved length, activation fails.
- An unactivated approval cannot be used: there is no secret until activation, and the sweep (and activation itself) rejects a closed window.
- Revoke only applies while `ticket_id` is still null, so it cannot orphan a live secret.
- A schedule whose timezone or clock range cannot be interpreted denies access.
