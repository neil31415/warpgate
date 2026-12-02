# Ticket access windows

Tickets can be limited to an absolute interval, a weekly civil-time schedule, or both. The check lives in ticket authentication, so SSH, HTTP, MySQL, PostgreSQL, Kubernetes, RDP, and VNC all enforce it. An open session is closed on the same sweep that already ends sessions when a ticket or a role expires (about every five seconds).

## One-time window

A self-service request may send:

- `duration_seconds` only. The clock still starts when the user activates an approved request.
- `valid_from` plus `valid_until`. Both are absolute instants. The end is inclusive, matching ticket expiry.
- `valid_from` plus `duration_seconds`. The server stores the resulting `valid_until`, which is what the approver sees.

`timezone` is an IANA name browsers can format (for example `Europe/Berlin`). Names such as `Factory` and `Etc/Unknown` are rejected. It is how the approval screen shows the window in the requester's zone; the instants themselves are UTC. The approver's own zone is the browser's. Fixed-offset names such as `Etc/GMT-5` are accepted.

Sending both a duration and an end, or a start with neither, is rejected. A timezone with no end time is rejected, so a dropped date cannot become an unbounded ticket.

An approved request that is not activated before `valid_until` expires. A pending request whose window has already ended expires too: the sweep marks it expired, and `POST /ticket-requests/{id}/approve` marks it expired and returns 400 (`the access window has already ended`) instead of approving it.

A duration-only approval expires if it is not activated within `ticket_approval_grace_seconds` of approval (default 24 hours, minimum 60 seconds, maximum 365 days). A value outside that range is rejected by the API. A hand-edited value that cannot be added to a timestamp does not expire approvals and does not stop the session sweep.

Admins revoke an approved-but-unactivated request with `POST /ticket-requests/{id}/revoke`. The update only succeeds while the request is still approved and `ticket_id` is null, so it cannot mark a ticket that was just activated as revoked. An already activated ticket is removed by deleting the ticket, which also closes its sessions.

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

`start` is inclusive and `end` is exclusive. Both are `HH:MM`. `end` must be later the same day; overnight windows are rejected. The weekday is the local date. The schedule also needs an overall end (`expiry` on an admin ticket, `valid_until` on a request).

Evaluation converts the current instant into that timezone and compares the civil weekday and clock, so 09:30–18:00 stays put across DST. When local clocks repeat an hour, a schedule time in that hour matches both instances. A spring-forward gap is not a real local time, so it is not inside a window: a schedule that sits entirely in the gap never opens, and the instants on either side are judged by the civil time they actually have. An unknown timezone or a broken clock range denies access.

## Limits

`ticket_max_duration_seconds` (the target override, otherwise the global value; a new install defaults to 8 hours) caps a one-time window and each day of a weekly schedule. Clearing it removes the cap. `ticket_max_schedule_span_seconds` (default 90 days, blank means no extra cap) caps the span from a schedule's start, or from now when it has no start, to its overall end. Admin tickets that only set an expiry are not newly capped. The shortest window is 60 seconds.

Activation copies an absolute window onto the ticket. It does not start a new clock. It re-reads the current caps first. If an administrator has tightened `ticket_max_duration_seconds` or `ticket_max_schedule_span_seconds` so the approved window or schedule no longer fits, activation is refused and no secret is minted. A duration-only approval has no fixed end the approver committed to: a lowered duration cap shortens the ticket at activation, so the credential is never longer than the current cap.

## Where a rejection is shown

Connections outside the window, including before `valid_from` and after a windowed ticket's end, fail with `outside allowed access window`. A plain expiry with no start and no schedule still fails the way it did before, without that text. Presenting a valid secret outside its window does not spend a use and does not count as a failed login. A secret that matches no ticket is a generic rejection and is not told the window reason.

- HTTP returns 403 with that text as the body. Kubernetes does the same.
- MySQL puts it in the error packet. PostgreSQL puts it in the error response.
- VNC shows it on the security result.
- RDP's NLA denial has no message field, so the reason is logged and the connection is denied.
- SSH userauth failure has no text field. The gateway disconnects with the reason, which clients print as `Received disconnect from …: 11: outside allowed access window`. That disconnect is sent only after the secret matches a real ticket.

## Why a ticket is not scoped to a role

A Warpgate ticket is a secret bound to one `user_id`. Authentication looks the secret up, spends a use, and authorizes that user. A role-scoped credential would be a shared secret, or no secret at all. Sharing the secret breaks the per-user audit trail and the use counter. Access with no secret is a role-to-target grant, which already exists and already has its own expiry. This change does not add `role_id` or `role_name` on tickets.

## What is prevented

- The approver sees the stored `valid_from`, `valid_until`, timezone, and schedule. Approval does not recompute the window, so the screen and the ticket match.
- A pending request whose window has ended cannot be approved. The approve call and the sweep both mark it expired.
- An unactivated approval cannot be used: there is no secret until activation, and the sweep and activation both reject a closed window.
- A fixed window or schedule that no longer fits the current duration or schedule-span cap is not minted. A duration-only ticket is shortened to the current duration cap.
- Revoke only applies while `ticket_id` is still null, so it cannot orphan a live secret.
- A schedule whose timezone or clock range cannot be interpreted denies access.
