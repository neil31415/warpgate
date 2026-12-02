# Ticket access windows

Tickets can be limited to a fixed interval, a weekly schedule, or both.
A connection outside that window is rejected with `outside allowed access window`.
An already-open session is closed when the window ends, on the same sweep that
closes sessions whose ticket expiry or role access has ended.

## One-time windows

A self-service request may set:

- `valid_from` and `valid_until`, or
- `valid_from` and `duration_seconds` (the end is `valid_from` plus the duration), or
- `duration_seconds` alone, which still starts when the user activates the approval.

Absolute times are UTC instants. `timezone` is the IANA zone the requester used
to choose them, so an approver can see the same window in that zone and in
their own. The end instant is inclusive, matching ticket expiry.

The length of a one-time window cannot exceed the target's
`ticket_max_duration_seconds`, or the global default when the target has none.
The shortest window is 60 seconds.

An approved request that is not activated before `valid_until` expires.
A duration-only approval expires if it is not activated within
`ticket_activation_grace_period_seconds` of approval (default 24 hours).
An administrator can revoke an approved request until it is activated. After
activation, delete the ticket.

## Weekly schedules

`schedule` is a weekly civil-time window:

```json
{
  "days": ["mon", "tue", "wed", "thu", "fri"],
  "from": "09:30",
  "to": "18:00",
  "timezone": "Europe/Berlin"
}
```

`from` is inclusive and `to` is exclusive, both `HH:MM` in `timezone`. An
earlier `to` crosses midnight and belongs to the day the window opened.
Spring-forward gaps are not valid local times, so a window that sits entirely
in the gap does not open. Fall-back folds match both times the clock shows
that time of day. The weekday is the local date, not UTC.

A schedule needs an overall end (`valid_until`, or a duration). That span
cannot exceed `ticket_max_schedule_length_seconds` (default 90 days). Each
day's window is also capped by the ticket duration limit, so a policy of 8
hours cannot be bypassed with a 09:30–18:00 schedule.

Admin-issued tickets take the same `valid_from`, `expiry`, and `schedule`
fields. An admin ticket that only sets `expiry`, with no start and no
schedule, keeps the previous uncapped expiry.

## Role limit

`role_id` (or `role_name` on a self-service request) limits the ticket to one
role. The role must grant the target. A self-service requester must hold the
role when they ask and when they activate. An administrator may issue the
ticket before the user is in the role. At authentication the user must hold
that role, and the role must still grant the target. A ticket remains a
credential for one user: a shared secret for every member of a role would not
fit session attribution, recordings, or the ticket's user binding.

## Where it is enforced

SSH, HTTP, MySQL, PostgreSQL, Kubernetes, RDP, and VNC all authenticate tickets
through the same check. HTTP, MySQL, PostgreSQL, Kubernetes, and VNC include
`outside allowed access window` in the protocol error. SSH clients receive a
normal authentication failure; the gateway log carries the same reason. A
rejected attempt does not spend a use.
