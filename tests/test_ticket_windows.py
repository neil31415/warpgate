"""One-time and weekly ticket windows, including unactivated approvals."""

import time
from datetime import datetime, timedelta, timezone
from uuid import uuid4

import requests

from .api_client import admin_client, sdk
from .conftest import WarpgateProcess
from .test_http_common import *  # noqa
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
    return user, target, role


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


def _surrounding_clock():
    """A weekly window that contains the current UTC minute."""
    hour = datetime.now(timezone.utc).hour
    start = (hour - 1) % 24
    end = (hour + 2) % 24
    return f"{start:02d}:00", f"{end:02d}:00"


class TestTicketWindows:
    def test_http_ticket_rejected_outside_window_and_schedule(
        self,
        echo_server_port,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target, _role = _setup(api, echo_server_port)
        admin = _admin(url)
        now = datetime.now(timezone.utc)
        future = admin.post(
            f"{url}/@warpgate/admin/api/tickets",
            json={
                "username": user.username,
                "target_name": target.name,
                "valid_from": _iso(now + timedelta(hours=2)),
                "expiry": _iso(now + timedelta(hours=3)),
                "description": "later",
            },
        )
        assert future.status_code == 201, future.text
        secret = future.json()["secret"]
        assert future.json()["ticket"]["valid_from"]

        rejected = _open_with_ticket(url, target.name, secret)
        assert rejected.status_code == 403
        assert OUTSIDE in rejected.text

        # A secret that is not a ticket must not be told the window reason.
        missing = _open_with_ticket(url, target.name, f"not-{secret}")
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
                    "from": "00:00",
                    "to": "06:00",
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

        start, end = _surrounding_clock()
        inside = admin.post(
            f"{url}/@warpgate/admin/api/tickets",
            json={
                "username": user.username,
                "target_name": target.name,
                "expiry": _iso(now + timedelta(days=2)),
                "schedule": {
                    "days": WEEKDAYS,
                    "from": start,
                    "to": end,
                    "timezone": "UTC",
                },
            },
        )
        assert inside.status_code == 201, inside.text
        opened = _open_with_ticket(url, target.name, inside.json()["secret"])
        assert opened.status_code // 100 == 2, opened.text

    def test_approval_shows_window_and_unactivated_requests_lapse(
        self,
        echo_server_port,
        shared_wg: WarpgateProcess,
    ):
        url = f"https://localhost:{shared_wg.http_port}"
        with admin_client(url) as api:
            user, target, _role = _setup(api, echo_server_port)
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
            assert approved.json()["valid_from"]
            assert approved.json()["timezone"] == "Europe/Berlin"

            revoked = admin.post(
                f"{url}/@warpgate/admin/api/ticket-requests/{request_id}/revoke"
            )
            assert revoked.status_code == 200, revoked.text
            assert revoked.json()["status"] == "Revoked"
            activated = session.post(
                f"{url}/@warpgate/api/ticket-requests/{request_id}/activate"
            )
            assert activated.status_code == 404

            with admin_client(url) as api:
                api.update_parameters(
                    _params(ticket_activation_grace_period_seconds=60)
                )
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

            # The sweep runs every few seconds. The grace period is 60s.
            deadline = time.time() + 80
            status = "Approved"
            while time.time() < deadline:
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
                        ticket_activation_grace_period_seconds=86400,
                    )
                )
