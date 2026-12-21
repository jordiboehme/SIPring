"""Integration tests for SIPClient against a scripted fake SIP server."""

import asyncio
import os
import socket
import tempfile

import pytest

os.environ.setdefault("SIPRING_DATA_DIR", tempfile.mkdtemp())

from sipring.sip.client import SIPClient, CallResult
from tests.fake_sip import FakeSIPServer, sip_response, wait_until


@pytest.fixture
async def fake_server():
    loop = asyncio.get_event_loop()
    transport, server = await loop.create_datagram_endpoint(
        FakeSIPServer, local_addr=("127.0.0.1", 0)
    )
    yield server
    transport.close()


def make_client(port: int, **kwargs) -> SIPClient:
    kwargs.setdefault("invite_retransmit_interval", 0.05)
    return SIPClient(
        target_user="**610",
        target_host="127.0.0.1",
        target_port=port,
        caller_name="Test",
        caller_user="107",
        local_port=0,
        **kwargs,
    )


async def test_ring_rings_and_cancels_cleanly(fake_server):
    """Happy path: INVITE -> 180, duration elapses -> CANCEL -> 200 + 487."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [sip_response(msg, 180, "Ringing")]
        if msg.startswith("CANCEL "):
            return [
                sip_response(msg, 200, "OK"),
                sip_response(msg, 487, "Request Terminated",
                             to_tag="gig1", cseq="1 INVITE"),
            ]
        return []

    fake_server.handler = handler
    client = make_client(fake_server.port)
    result = await client.ring(duration=0.3)

    assert result == CallResult.COMPLETED
    assert len(fake_server.requests("CANCEL")) >= 1


async def test_foreign_call_id_responses_are_ignored(fake_server):
    """A stale 486 for another Call-ID must not kill the current call."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [
                sip_response(msg, 486, "Busy Here", to_tag="old",
                             cseq="1 INVITE", call_id="sipring-stale123"),
                sip_response(msg, 180, "Ringing"),
            ]
        if msg.startswith("CANCEL "):
            return [
                sip_response(msg, 200, "OK"),
                sip_response(msg, 487, "Request Terminated",
                             to_tag="gig1", cseq="1 INVITE"),
            ]
        return []

    fake_server.handler = handler
    client = make_client(fake_server.port)
    result = await client.ring(duration=0.3)

    # Without filtering, the stale 486 would produce BUSY.
    assert result == CallResult.COMPLETED


async def test_invite_is_retransmitted_until_response(fake_server):
    """Lost INVITEs must be retransmitted; the third attempt gets through."""
    state = {"invites": 0}

    def handler(msg):
        if msg.startswith("INVITE "):
            state["invites"] += 1
            if state["invites"] < 3:
                return []  # simulate packet loss
            return [sip_response(msg, 180, "Ringing")]
        if msg.startswith("CANCEL "):
            return [
                sip_response(msg, 200, "OK"),
                sip_response(msg, 487, "Request Terminated",
                             to_tag="gig1", cseq="1 INVITE"),
            ]
        return []

    fake_server.handler = handler
    client = make_client(fake_server.port)
    result = await client.ring(duration=0.2)

    assert result == CallResult.COMPLETED
    assert len(fake_server.requests("INVITE")) >= 3


async def test_no_retransmission_after_provisional_response(fake_server):
    """A 100 Trying must stop retransmissions even before 180 arrives."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [sip_response(msg, 100, "Trying")]
        if msg.startswith("CANCEL "):
            return [
                sip_response(msg, 200, "OK"),
                sip_response(msg, 487, "Request Terminated",
                             to_tag="gig1", cseq="1 INVITE"),
            ]
        return []

    fake_server.handler = handler
    client = make_client(fake_server.port, invite_retransmit_interval=0.05)

    async def run():
        return await client.ring(duration=0.2)

    task = asyncio.create_task(run())
    await asyncio.sleep(0.5)
    client.request_cancel()
    result = await task

    assert result in (CallResult.CANCELLED, CallResult.TIMEOUT)
    assert len(fake_server.requests("INVITE")) == 1


def _branch_of(message: str) -> str:
    import re
    return re.search(r"branch=(\S+)", message).group(1)


async def test_busy_response_is_acked(fake_server):
    """486 Busy must be ACKed with the INVITE's branch."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [sip_response(msg, 486, "Busy Here",
                                 to_tag="gig1", cseq="1 INVITE")]
        return []

    fake_server.handler = handler
    client = make_client(fake_server.port)
    result = await client.ring(duration=0.2)

    assert result == CallResult.BUSY
    assert await wait_until(lambda: len(fake_server.requests("ACK")) == 1)
    acks = fake_server.requests("ACK")
    assert _branch_of(acks[0]) == _branch_of(fake_server.requests("INVITE")[0])
    assert "CSeq: 1 ACK" in acks[0]


async def test_487_after_cancel_is_acked(fake_server):
    """The 487 that terminates a cancelled INVITE must be ACKed."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [sip_response(msg, 180, "Ringing")]
        if msg.startswith("CANCEL "):
            return [
                sip_response(msg, 200, "OK"),
                sip_response(msg, 487, "Request Terminated",
                             to_tag="gig1", cseq="1 INVITE"),
            ]
        return []

    fake_server.handler = handler
    client = make_client(fake_server.port)
    result = await client.ring(duration=0.2)

    assert result == CallResult.COMPLETED
    assert await wait_until(lambda: len(fake_server.requests("ACK")) == 1)


async def test_answered_during_cancel_sends_ack_and_bye(fake_server):
    """A 200 OK to INVITE arriving after CANCEL must be ACKed and BYEd."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [sip_response(msg, 180, "Ringing")]
        if msg.startswith("CANCEL "):
            # Phone was picked up just before the CANCEL landed: the INVITE
            # transaction completes with 200 OK instead of 487.
            return [sip_response(msg, 200, "OK", to_tag="gig1", cseq="1 INVITE")]
        if msg.startswith("BYE "):
            return [sip_response(msg, 200, "OK")]
        return []

    fake_server.handler = handler
    client = make_client(fake_server.port)
    result = await client.ring(duration=0.2)

    assert result == CallResult.ANSWERED
    assert len(fake_server.requests("ACK")) == 1
    assert len(fake_server.requests("BYE")) == 1


def test_active_call_started_at_is_timezone_aware():
    from sipring.ring_manager import ActiveCall
    from uuid import uuid4

    call = ActiveCall(config_id=uuid4(), client=None, task=None)
    assert call.started_at.tzinfo is not None


@pytest.mark.parametrize(
    "code,reason,expected",
    [
        (486, "Busy Here", CallResult.BUSY),
        (600, "Busy Everywhere", CallResult.BUSY),
        (603, "Decline", CallResult.BUSY),
        (480, "Temporarily Unavailable", CallResult.TIMEOUT),
        (408, "Request Timeout", CallResult.TIMEOUT),
        (500, "Server Error", CallResult.ERROR),
    ],
)
async def test_final_response_while_ringing_ends_the_ring(
    fake_server, code, reason, expected
):
    """Somebody rejects the call: ACK it and stop, there is nothing to cancel."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [
                sip_response(msg, 180, "Ringing"),
                sip_response(msg, code, reason, to_tag="gig1"),
            ]
        return []

    fake_server.handler = handler
    client = make_client(fake_server.port)
    result = await asyncio.wait_for(client.ring(duration=5), timeout=2)

    assert result == expected
    acks = await wait_until(lambda: fake_server.requests("ACK"))
    assert len(acks) == 1
    assert ";tag=gig1" in acks[0]
    assert fake_server.requests("CANCEL") == []


async def test_decline_instead_of_ringing_is_busy(fake_server):
    """603 as the first answer gives the same result as 603 while ringing."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [sip_response(msg, 603, "Decline", to_tag="gig1")]
        return []

    fake_server.handler = handler
    result = await make_client(fake_server.port).ring(duration=1)

    assert result == CallResult.BUSY


async def test_rejection_during_cancel_is_acked(fake_server):
    """The phone rejects the call while our CANCEL is on its way."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [sip_response(msg, 180, "Ringing")]
        if msg.startswith("CANCEL "):
            return [
                sip_response(msg, 200, "OK"),
                sip_response(msg, 486, "Busy Here", to_tag="gig1", cseq="1 INVITE"),
            ]
        return []

    fake_server.handler = handler
    result = await asyncio.wait_for(
        make_client(fake_server.port).ring(duration=0.1), timeout=3
    )

    assert result == CallResult.COMPLETED
    acks = await wait_until(lambda: fake_server.requests("ACK"))
    assert len(acks) == 1
    assert ";tag=gig1" in acks[0]


async def test_two_rings_with_the_same_local_port(fake_server):
    """A doorbell can ring two phones at once, both configs use port 5062 by default."""

    def handler(msg):
        if msg.startswith("INVITE "):
            return [sip_response(msg, 180, "Ringing")]
        if msg.startswith("CANCEL "):
            return [
                sip_response(msg, 200, "OK"),
                sip_response(msg, 487, "Request Terminated",
                             to_tag="gig1", cseq="1 INVITE"),
            ]
        return []

    fake_server.handler = handler
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.bind(("0.0.0.0", 0))
        port = s.getsockname()[1]

    clients = [make_client(fake_server.port) for _ in range(2)]
    for client in clients:
        client.local_port = port
    results = await asyncio.gather(*(client.ring(duration=0.3) for client in clients))

    assert results == [CallResult.COMPLETED, CallResult.COMPLETED]
    # The phone answers to the port in the Via header, so it must be the real one
    vias = {line for msg in fake_server.requests("INVITE")
            for line in msg.split("\r\n") if line.startswith("Via:")}
    assert len({via.split(";")[0] for via in vias}) == 2
    assert not any(":0;" in via for via in vias)
