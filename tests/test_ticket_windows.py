"""HTTP checks for one-time windows, weekly schedules, and unactivated approvals.

Adapted from the integration tests on cursor/ticket-time-windows-a3df. Field
names and config keys follow this tree: schedule `start`/`end`, and
`ticket_approval_grace_seconds`.

The inside-schedule case does not depend on the UTC time of day. A same-day
window cannot cover 23:59 (the end is exclusive and must be later that day),
and the install default duration cap is 8 hours, so a 00:00–23:59 schedule is
rejected. The test picks a fixed-offset zone whose local hour is 12 and uses
10:00–14:00 there.
"""

import time
from datetime import datetime, timedelta, timezone
from uuid import UUID, uuid4

import requests

from .api_client import admin_client, sdk
from .approval_util import create_password_user
from .conftest import WarpgateProcess
from .test_http_common import *  # noqa
from .util import open_wg_sqlite_db

OUTSIDE = "outside allowed access window"
ADMIN = {"X-Warpgate-Token": "token-value"}
WEEKDAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]


def _params(**overrides):
    defaults = dict(
        allow_own_credential_management=True,
        ssh_client_auth_keyboard_interactive=True,
        ssh_client_auth_password=True,
        ssh_client_auth_publickey=True,
        ticket_self_service_enabled=True,
        ticket_auto_approve_existing_access=False,
        ticket_request_show_all_targets=True,
        ticket_require_description=False,
    )
    defaults.update(overrides)
    return sdk.ParameterUpdate(**defaults)


def _setup(api, echo_server_port):
    role = api.create_role(sdk.RoleDataRequest(name=f"role-{uuid4()}"))
    user = api.create_user(sdk.CreateUserRequest(username=f"user-{uuid4()}"))
    api.create_password_credential(user.id, sdk.NewPasswordCredential(password="123"))
    api.add_user_role(user.id, role.id)
    target = api.create_target(
        sdk.TargetDataRequest(
            name=f"echo-{uuid4()}",
            require_approval=False,
            ticket_requests_disabled=False,
            ticket_require_approval=False,
            options=sdk.TargetOptions(
                sdk.TargetOptionsTargetHTTPOptions(
                    kind="Http",
                    headers={},
                    url=f"http://localhost:{echo_server_port}",
                    tls=sdk.Tls(mode=sdk.TlsMode.DISABLED, verify=False),
                )
            ),
        )
    )
    api.add_target_role(target.id, role.id)
    return user, target


def _login(url, username):
    session = requests.Session()
    session.verify = False
    response = session.post(
        f"{url}/@warpgate/api/auth/login",
        json={"username": username, "password": "123"},
    )
    assert response.status_code // 100 == 2
    return session


def _admin(url):
    session = requests.Session()
    session.verify = False
    session.headers.update(ADMIN)
    return session


def _iso(when: datetime) -> str:
    return when.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _open_with_ticket(url, target_name, secret):
    session = requests.Session()
    session.verify = False
    return session.get(
        f"{url}/some/path?warpgate-target={target_name}",
        headers={"Authorization": f"Warpgate {secret}"},
        allow_redirects=False,
    )


def _same_id(stored, request_id):
    if isinstance(stored, bytes):
        if len(stored) == 16:
            return str(UUID(bytes=stored)) == request_id
        return stored.decode() == request_id
    return str(stored).lower() == request_id.lower()


def _close_request_window(config_path, request_id):
    """Put one request's absolute end in the past, keeping the stored timestamp format."""
    db = open_wg_sqlite_db(config_path)
    try:
        rows = db.execute("SELECT id, valid_until FROM ticket_requests").fetchall()
        match = next((row for row in rows if _same_id(row[0], request_id)), None)
        assert match is not None, f"request {request_id} not in the database"
        stored_id, valid_until = match
        text = valid_until.decode() if isinstance(valid_until, bytes) else str(valid_until)
        assert len(text) >= 5 and text[:4].isdigit() and not text[4].isdigit(), text
        closed = "2000" + text[4:]
        updated = db.execute(
            "UPDATE ticket_requests SET valid_until = ? WHERE id = ?",
            (closed, stored_id),
        )
        assert updated.rowcount == 1, updated.rowcount
        db.commit()
    finally:
        db.close()


def _ticket_request(admin, url, request_id):
    listed = admin.get(f"{url}/@warpgate/admin/api/ticket-requests")
    assert listed.status_code == 200, listed.text
    return next(item for item in listed.json() if item["id"] == request_id)


def _zone_where_local_hour_is_noon():
    """IANA fixed-offset zone in which the current UTC hour is local 12:xx.

    Etc/GMT signs are inverted: Etc/GMT-5 is five hours ahead of UTC.
    """
    offset = (12 - datetime.now(timezone.utc).hour) % 24
    if offset > 14:
        offset -= 24
    if offset == 0:
        return "UTC"
    if offset > 0:
        return f"Etc/GMT-{offset}"
    return f"Etc/GMT+{-offset}"


class TestTicketWindows:
    def test_http_ticket_rejected_outside_window_and_schedule(
        self,
        echo_server_port,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target = _setup(api, echo_server_port)
        admin = _admin(url)
        now = datetime.now(timezone.utc)
        future = admin.post(
            f"{url}/@warpgate/admin/api/tickets",
            json={
                "username": user.username,
                "target_name": target.name,
                "valid_from": _iso(now + timedelta(hours=2)),
                "expiry": _iso(now + timedelta(hours=3)),
                "timezone": "UTC",
                "description": "later",
            },
        )
        assert future.status_code == 201, future.text
        secret = future.json()["secret"]
        assert future.json()["ticket"]["valid_from"]

        rejected = _open_with_ticket(url, target.name, secret)
        assert rejected.status_code == 403
        assert rejected.text == OUTSIDE

        # A secret that is not a ticket must not be told the window reason.
        missing = _open_with_ticket(url, target.name, f"not-{secret}")
        assert missing.status_code // 100 != 2
        assert OUTSIDE not in missing.text

        tomorrow = WEEKDAYS[(datetime.now(timezone.utc).weekday() + 1) % 7]
        scheduled = admin.post(
            f"{url}/@warpgate/admin/api/tickets",
            json={
                "username": user.username,
                "target_name": target.name,
                "expiry": _iso(now + timedelta(days=3)),
                "schedule": {
                    "days": [tomorrow],
                    "start": "09:00",
                    "end": "10:00",
                    "timezone": "UTC",
                },
            },
        )
        assert scheduled.status_code == 201, scheduled.text
        outside_schedule = _open_with_ticket(
            url, target.name, scheduled.json()["secret"]
        )
        assert outside_schedule.status_code == 403
        assert OUTSIDE in outside_schedule.text

        zone = _zone_where_local_hour_is_noon()
        inside = admin.post(
            f"{url}/@warpgate/admin/api/tickets",
            json={
                "username": user.username,
                "target_name": target.name,
                "expiry": _iso(now + timedelta(days=2)),
                "schedule": {
                    "days": WEEKDAYS,
                    "start": "10:00",
                    "end": "14:00",
                    "timezone": zone,
                },
            },
        )
        assert inside.status_code == 201, inside.text
        opened = _open_with_ticket(url, target.name, inside.json()["secret"])
        assert opened.status_code // 100 == 2, opened.text

    def test_approval_shows_window_revocation_and_grace_expiry(
        self,
        echo_server_port,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target = _setup(api, echo_server_port)
            api.update_parameters(_params())

        try:
            session = _login(url, user.username)
            start = datetime.now(timezone.utc) + timedelta(hours=1)
            end = start + timedelta(hours=2)
            created = session.post(
                f"{url}/@warpgate/api/ticket-requests",
                json={
                    "target_name": target.name,
                    "valid_from": _iso(start),
                    "valid_until": _iso(end),
                    "timezone": "Europe/Berlin",
                    "description": "change window",
                },
            )
            assert created.status_code == 201, created.text
            request_id = created.json()["request"]["id"]
            assert created.json()["request"]["timezone"] == "Europe/Berlin"
            assert created.json()["request"]["valid_from"]
            assert created.json()["request"]["valid_until"]

            admin = _admin(url)
            listed = admin.get(f"{url}/@warpgate/admin/api/ticket-requests")
            assert listed.status_code == 200, listed.text
            pending = next(item for item in listed.json() if item["id"] == request_id)
            assert pending["status"] == "Pending"
            assert pending["timezone"] == "Europe/Berlin"
            assert pending["valid_from"]
            assert pending["valid_until"]

            approved = admin.post(
                f"{url}/@warpgate/admin/api/ticket-requests/{request_id}/approve"
            )
            assert approved.status_code == 200, approved.text
            assert approved.json()["valid_from"] == pending["valid_from"]
            assert approved.json()["valid_until"] == pending["valid_until"]
            assert approved.json()["timezone"] == "Europe/Berlin"

            revoked = admin.post(
                f"{url}/@warpgate/admin/api/ticket-requests/{request_id}/revoke",
                json={"reason": "plans changed"},
            )
            assert revoked.status_code == 200, revoked.text
            assert revoked.json()["status"] == "Revoked"
            activated = session.post(
                f"{url}/@warpgate/api/ticket-requests/{request_id}/activate"
            )
            assert activated.status_code == 404

            with admin_client(url) as api:
                api.update_parameters(_params(ticket_approval_grace_seconds=60))
            duration_only = session.post(
                f"{url}/@warpgate/api/ticket-requests",
                json={
                    "target_name": target.name,
                    "duration_seconds": 3600,
                    "description": "grace",
                },
            )
            assert duration_only.status_code == 201, duration_only.text
            grace_id = duration_only.json()["request"]["id"]
            approved = admin.post(
                f"{url}/@warpgate/admin/api/ticket-requests/{grace_id}/approve"
            )
            assert approved.status_code == 200, approved.text

            # The sweep runs about every 5 seconds. The grace period is 60s.
            deadline = time.monotonic() + 90
            status = "Approved"
            while time.monotonic() < deadline:
                listed = admin.get(f"{url}/@warpgate/admin/api/ticket-requests")
                match = next(item for item in listed.json() if item["id"] == grace_id)
                status = match["status"]
                if status == "Expired":
                    break
                time.sleep(2)
            assert status == "Expired"
        finally:
            with admin_client(url) as api:
                api.update_parameters(
                    _params(
                        ticket_self_service_enabled=False,
                        ticket_approval_grace_seconds=86400,
                    )
                )

    def test_approving_a_closed_window_records_the_admin(
        self,
        echo_server_port,
        shared_wg: WarpgateProcess,
    ):
        """Approve of an already-ended window expires it and names the admin."""
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target = _setup(api, echo_server_port)
            api.update_parameters(_params())
            admin_user, _role = create_password_user(api)
            builtin = next(role for role in api.get_admin_roles() if role.name == "warpgate:admin")
            api.add_user_admin_role(admin_user.id, builtin.id)

        try:
            session = _login(url, user.username)
            start = datetime.now(timezone.utc) + timedelta(hours=1)
            created = session.post(
                f"{url}/@warpgate/api/ticket-requests",
                json={
                    "target_name": target.name,
                    "valid_from": _iso(start),
                    "valid_until": _iso(start + timedelta(hours=1)),
                    "timezone": "UTC",
                    "description": "already over",
                },
            )
            assert created.status_code == 201, created.text
            request_id = created.json()["request"]["id"]
            _close_request_window(shared_wg.config_path, request_id)

            admin = _login(url, admin_user.username)
            approved = admin.post(
                f"{url}/@warpgate/admin/api/ticket-requests/{request_id}/approve"
            )
            # The sweep runs every few seconds and can close the row first.
            # That path has no admin, so it does not record a resolver.
            if approved.status_code == 404:
                assert _ticket_request(admin, url, request_id)["status"] == "Expired"
                return
            assert approved.status_code == 400, approved.text
            assert "already ended" in approved.text
            row = _ticket_request(admin, url, request_id)
            assert row["status"] == "Expired"
            assert row["resolved_by_user_id"].lower() == str(admin_user.id).lower()
            assert row["resolved_by_username"] == admin_user.username
            assert row["resolved_at"]
        finally:
            with admin_client(url) as api:
                api.update_parameters(_params(ticket_self_service_enabled=False))

    def test_eastern_offset_window_is_not_expired_at_the_wall_clock(
        self,
        echo_server_port,
        shared_wg: WarpgateProcess,
    ):
        """A -05:00 window stays approved while its wall clock, read as UTC, is past.

        The sweep used to compare the stored RFC3339 text, so 10:00-05:00 expired
        at 10:00Z. This window's true end is five hours ahead and its Eastern
        wall clock is the current UTC time.
        """
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target = _setup(api, echo_server_port)
            api.update_parameters(_params())

        try:
            session = _login(url, user.username)
            eastern = timezone(timedelta(hours=-5))
            now = datetime.now(timezone.utc)
            start = (now + timedelta(hours=4)).astimezone(eastern).replace(microsecond=0)
            end = (now + timedelta(hours=5)).astimezone(eastern).replace(microsecond=0)
            created = session.post(
                f"{url}/@warpgate/api/ticket-requests",
                json={
                    "target_name": target.name,
                    "valid_from": start.isoformat(timespec="seconds"),
                    "valid_until": end.isoformat(timespec="seconds"),
                    "timezone": "America/New_York",
                    "description": "eastern window",
                },
            )
            assert created.status_code == 201, created.text
            request = created.json()["request"]
            request_id = request["id"]
            assert request["status"] == "Pending"
            assert request.get("requested_duration_seconds") is None
            assert request["timezone"] == "America/New_York"
            stored_end = datetime.fromisoformat(request["valid_until"])
            assert stored_end == end
            assert stored_end.utcoffset() == timedelta(0)

            admin = _admin(url)
            approved = admin.post(
                f"{url}/@warpgate/admin/api/ticket-requests/{request_id}/approve"
            )
            assert approved.status_code == 200, approved.text
            assert approved.json()["status"] == "Approved"
            assert datetime.fromisoformat(approved.json()["valid_until"]) == end

            # One sweep interval is 5 seconds. The old comparison would already
            # have expired this row, because the wall clock is the current UTC time.
            time.sleep(8)
            row = _ticket_request(admin, url, request_id)
            assert row["status"] == "Approved", row
            assert row.get("ticket_id") is None
        finally:
            with admin_client(url) as api:
                api.update_parameters(_params(ticket_self_service_enabled=False))

    def test_positive_offset_window_expires_at_the_true_end(
        self,
        echo_server_port,
        shared_wg: WarpgateProcess,
    ):
        """A +05:30 end that has already passed must not stay approved.

        Text order would keep `wall-clock+05:30` until that clock matches UTC.
        The row is written as UTC, then stamped back to offset text the way a
        neil2 database still holds it, and the sweep expires it.
        """
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target = _setup(api, echo_server_port)
            api.update_parameters(_params())

        try:
            session = _login(url, user.username)
            india = timezone(timedelta(hours=5, minutes=30))
            now = datetime.now(timezone.utc)
            start = (now + timedelta(hours=4)).astimezone(india).replace(microsecond=0)
            end = (now + timedelta(hours=5)).astimezone(india).replace(microsecond=0)
            created = session.post(
                f"{url}/@warpgate/api/ticket-requests",
                json={
                    "target_name": target.name,
                    "valid_from": start.isoformat(timespec="seconds"),
                    "valid_until": end.isoformat(timespec="seconds"),
                    "timezone": "Asia/Kolkata",
                    "description": "india window",
                },
            )
            assert created.status_code == 201, created.text
            request_id = created.json()["request"]["id"]
            stored_end = datetime.fromisoformat(created.json()["request"]["valid_until"])
            assert stored_end == end
            assert stored_end.utcoffset() == timedelta(0)

            admin = _admin(url)
            approved = admin.post(
                f"{url}/@warpgate/admin/api/ticket-requests/{request_id}/approve"
            )
            assert approved.status_code == 200, approved.text

            ended = (now - timedelta(hours=1)).astimezone(india).replace(microsecond=0)
            with open_wg_sqlite_db(shared_wg.config_path) as db:
                updated = db.execute(
                    "UPDATE ticket_requests SET valid_until = ? WHERE description = ?",
                    (ended.isoformat(timespec="seconds"), "india window"),
                )
                assert updated.rowcount == 1
                db.commit()

            time.sleep(8)
            row = _ticket_request(admin, url, request_id)
            assert row["status"] == "Expired", row
        finally:
            with admin_client(url) as api:
                api.update_parameters(_params(ticket_self_service_enabled=False))
