"""Async SIP client for making ring calls."""

import asyncio
import errno
import logging
import socket
from dataclasses import dataclass
from enum import Enum
from typing import Optional, Callable

from ..config import get_settings
from .messages import (
    SIPMessage,
    CallState,
    generate_call_id,
    generate_branch,
    generate_tag,
    parse_call_id,
    parse_cseq_method,
    parse_response_code,
    parse_to_tag,
)

logger = logging.getLogger(__name__)


class CallResult(str, Enum):
    """Result of a ring attempt."""
    COMPLETED = "completed"
    CANCELLED = "cancelled"
    ANSWERED = "answered"
    TIMEOUT = "timeout"
    ERROR = "error"
    BUSY = "busy"


_local_ip_cache: dict[tuple[str, int], str] = {}


def get_local_ip(target_host: str, target_port: int) -> str:
    """Determine local IP address that can reach the target (cached)."""
    key = (target_host, target_port)
    cached = _local_ip_cache.get(key)
    if cached is not None:
        return cached
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        sock.connect((target_host, target_port))
        ip = sock.getsockname()[0]
    finally:
        sock.close()
    _local_ip_cache[key] = ip
    return ip


class SIPProtocol(asyncio.DatagramProtocol):
    """Async UDP protocol for SIP messages."""

    def __init__(self):
        self.transport: Optional[asyncio.DatagramTransport] = None
        self.response_queue: asyncio.Queue[str] = asyncio.Queue()
        self._closed = asyncio.Event()

    def connection_made(self, transport: asyncio.DatagramTransport) -> None:
        self.transport = transport

    def datagram_received(self, data: bytes, addr: tuple) -> None:
        try:
            response = data.decode('utf-8')
            self.response_queue.put_nowait(response)
        except Exception as e:
            logger.warning(f"Failed to decode SIP response: {e}")

    def error_received(self, exc: Exception) -> None:
        logger.error(f"UDP error: {exc}")

    def connection_lost(self, exc: Optional[Exception]) -> None:
        self._closed.set()

    def send(self, message: str, addr: tuple) -> None:
        if self.transport:
            self.transport.sendto(message.encode('utf-8'), addr)


class SIPClient:
    """Async SIP client for making ring calls."""

    def __init__(
        self,
        target_user: str,
        target_host: str,
        target_port: int = 5060,
        caller_name: str = "SIPring",
        caller_user: str = "sipring",
        local_host: str = "",
        local_port: int = 5062,
        user_agent: str = "SIPring",
        invite_retransmit_interval: float = 0.5,
    ):
        self.target_user = target_user
        self.target_host = target_host
        self.target_port = target_port
        self.caller_name = caller_name
        self.caller_user = caller_user
        self.local_port = local_port
        self.user_agent = user_agent
        self.invite_retransmit_interval = invite_retransmit_interval

        # Determine local host: config override > parameter > auto-detect
        settings = get_settings()
        if settings.sip_host:
            # External host configured (NAT/proxy setup)
            # Advertise configured host in SIP headers, but bind to all interfaces
            self.local_host = settings.sip_host
            self._bind_host = "0.0.0.0"
        elif local_host:
            self.local_host = local_host
            self._bind_host = local_host
        else:
            self.local_host = get_local_ip(target_host, target_port)
            self._bind_host = self.local_host

        self._msg_builder: Optional[SIPMessage] = None
        self._protocol: Optional[SIPProtocol] = None
        self._transport: Optional[asyncio.DatagramTransport] = None
        self._state = CallState()
        self._cancel_requested = False
        self._new_ring_end: Optional[float] = None

    @property
    def state(self) -> str:
        """Current call state."""
        return self._state.state

    async def _connect(self) -> None:
        """Initialize UDP transport."""
        loop = asyncio.get_event_loop()
        try:
            self._transport, self._protocol = await loop.create_datagram_endpoint(
                SIPProtocol,
                local_addr=(self._bind_host, self.local_port),
            )
        except OSError as e:
            if e.errno != errno.EADDRINUSE:
                raise
            # Another ring uses this port right now, so take any free one
            logger.info(f"Local port {self.local_port} is in use, using a free port")
            self._transport, self._protocol = await loop.create_datagram_endpoint(
                SIPProtocol,
                local_addr=(self._bind_host, 0),
            )

        # The phone answers to the port in the headers, so use the real one
        port = self._transport.get_extra_info("sockname")[1]
        self._msg_builder = SIPMessage(
            target_user=self.target_user,
            target_host=self.target_host,
            target_port=self.target_port,
            caller_name=self.caller_name,
            caller_user=self.caller_user,
            local_host=self.local_host,
            local_port=port,
            user_agent=self.user_agent,
        )
        logger.info(f"SIP client bound to {self._bind_host}:{port}, advertising {self.local_host}:{port}")

    async def _close(self) -> None:
        """Close transport."""
        if self._transport:
            self._transport.close()
            self._transport = None
            self._protocol = None

    def _send(self, message: str) -> None:
        """Send SIP message."""
        if self._protocol:
            self._protocol.send(message, (self.target_host, self.target_port))
            method = message.split()[0]
            logger.debug(f"Sent {method} to {self.target_host}:{self.target_port}")

    def _ack_error_response(self, response: str) -> None:
        """ACK a non-2xx final response so the peer stops retransmitting it."""
        to_tag = parse_to_tag(response) or ""
        self._send(self._msg_builder.build_ack_for_error(self._state, to_tag))

    def _handle_rejection(self, response: str) -> None:
        """Handle a final error response to the INVITE: the call is over."""
        self._ack_error_response(response)
        code = parse_response_code(response)
        if code in (486, 600, 603):
            logger.info(f"Got {code} - Busy or declined")
            self._state.state = "BUSY"
        else:
            logger.warning(f"Error response: {code}")
            self._state.state = "TERMINATED"

    async def _receive(self, timeout: float = 5.0) -> Optional[str]:
        """Receive a SIP response for the current call.

        Responses carrying a different Call-ID (stale retransmissions from a
        previous dialog, or unrelated traffic on the port) are dropped.
        """
        if not self._protocol:
            return None
        loop = asyncio.get_event_loop()
        deadline = loop.time() + timeout
        while True:
            remaining = deadline - loop.time()
            if remaining <= 0:
                return None
            try:
                response = await asyncio.wait_for(
                    self._protocol.response_queue.get(),
                    timeout=remaining,
                )
            except asyncio.TimeoutError:
                return None
            call_id = parse_call_id(response)
            if call_id is not None and self._state.call_id and call_id != self._state.call_id:
                logger.debug(f"Ignoring response for foreign Call-ID {call_id}")
                continue
            code = parse_response_code(response)
            logger.debug(f"Received {code}")
            return response

    async def _send_invite(self) -> bool:
        """Send INVITE and wait for provisional response."""
        self._state.call_id = generate_call_id()
        self._state.from_tag = generate_tag()
        self._state.branch = generate_branch()
        self._state.cseq = 1
        self._state.state = "INVITING"

        message = self._msg_builder.build_invite(self._state)
        self._send(message)

        loop = asyncio.get_event_loop()
        deadline = loop.time() + 10.0
        retransmit_interval = self.invite_retransmit_interval
        next_retransmit = loop.time() + retransmit_interval
        got_any_response = False

        while loop.time() < deadline:
            if self._cancel_requested:
                return False

            if not got_any_response and loop.time() >= next_retransmit:
                logger.debug("Retransmitting INVITE")
                self._send(message)
                retransmit_interval *= 2
                next_retransmit = loop.time() + retransmit_interval

            wait = min(0.5, deadline - loop.time())
            if not got_any_response:
                wait = min(wait, max(next_retransmit - loop.time(), 0.01))
            response = await self._receive(timeout=wait)
            if response:
                got_any_response = True
                code = parse_response_code(response)
                if code == 100:
                    logger.debug("Got 100 Trying")
                    continue
                elif code in (180, 183):
                    logger.info(f"Got {code} - Phone is ringing")
                    self._state.state = "RINGING"
                    return True
                elif code == 200:
                    logger.info("Got 200 OK - Call answered during invite")
                    self._state.to_tag = parse_to_tag(response) or ""
                    self._state.state = "ANSWERED"
                    return True
                elif code >= 400:
                    self._handle_rejection(response)
                    return False

        logger.warning("Timeout waiting for response")
        self._state.state = "TIMEOUT"
        return False

    async def _send_cancel(self) -> bool:
        """Send CANCEL to stop ringing."""
        if self._state.state not in ("INVITING", "RINGING"):
            logger.warning(f"Cannot cancel in state {self._state.state}")
            return False

        self._state.state = "CANCELING"
        message = self._msg_builder.build_cancel(self._state)
        self._send(message)

        deadline = asyncio.get_event_loop().time() + 5.0
        got_200 = False
        invite_finished = False

        while asyncio.get_event_loop().time() < deadline and not (got_200 and invite_finished):
            response = await self._receive(timeout=1.0)
            if not response:
                continue
            code = parse_response_code(response)
            method = parse_cseq_method(response)
            if code == 200 and method == "CANCEL":
                logger.debug("Got 200 OK for CANCEL")
                got_200 = True
            elif code == 200 and method == "INVITE":
                # The phone was answered before the CANCEL took effect.
                logger.info("Call answered while cancelling")
                self._state.to_tag = parse_to_tag(response) or ""
                self._state.state = "ANSWERED"
                return False
            elif code == 487 or (code >= 400 and method == "INVITE"):
                # 487 is the normal answer. Any other error means the phone
                # rejected the call before the CANCEL took effect.
                self._ack_error_response(response)
                logger.debug(f"Got {code}, INVITE is finished")
                invite_finished = True

        self._state.state = "TERMINATED"
        return got_200

    async def _send_bye(self) -> bool:
        """Send BYE to end answered call."""
        if self._state.state != "ANSWERED":
            logger.warning(f"Cannot send BYE in state {self._state.state}")
            return False

        if not self._state.to_tag:
            logger.warning("No To-tag, cannot send BYE")
            return False

        # Send ACK first
        ack_message = self._msg_builder.build_ack(self._state)
        self._send(ack_message)

        # Then BYE
        message = self._msg_builder.build_bye(self._state)
        self._send(message)

        deadline = asyncio.get_event_loop().time() + 5.0
        while asyncio.get_event_loop().time() < deadline:
            response = await self._receive(timeout=1.0)
            if response:
                code = parse_response_code(response)
                if code == 200:
                    logger.debug("Got 200 OK for BYE")
                    self._state.state = "TERMINATED"
                    return True

        self._state.state = "TERMINATED"
        return False

    def request_cancel(self) -> None:
        """Request cancellation of the current call."""
        self._cancel_requested = True

    def request_extend(self, new_end_time: float) -> None:
        """Set a new ring end time (event loop absolute time)."""
        self._new_ring_end = new_end_time

    async def ring(
        self,
        duration: float = 30.0,
        on_state_change: Optional[Callable[[str], None]] = None,
    ) -> CallResult:
        """
        Ring phone for specified duration.

        Args:
            duration: Maximum ring duration in seconds
            on_state_change: Optional callback for state changes

        Returns:
            CallResult enum value
        """
        self._cancel_requested = False
        self._new_ring_end = None
        self._state = CallState()

        def notify_state(state: str) -> None:
            if on_state_change:
                on_state_change(state)

        try:
            await self._connect()
            notify_state("CONNECTING")

            if not await self._send_invite():
                if self._cancel_requested:
                    await self._send_cancel()
                    if self._state.state == "ANSWERED":
                        notify_state("ANSWERED")
                        await self._send_bye()
                        return CallResult.ANSWERED
                    return CallResult.CANCELLED
                if self._state.state == "BUSY":
                    return CallResult.BUSY
                if self._state.state == "TIMEOUT":
                    return CallResult.TIMEOUT
                return CallResult.ERROR

            if self._state.state == "ANSWERED":
                notify_state("ANSWERED")
                await self._send_bye()
                return CallResult.ANSWERED

            notify_state("RINGING")
            ring_end = asyncio.get_event_loop().time() + duration

            while asyncio.get_event_loop().time() < ring_end:
                if self._new_ring_end is not None:
                    if self._new_ring_end > ring_end:
                        ring_end = self._new_ring_end
                    self._new_ring_end = None
                if self._cancel_requested:
                    logger.info("Cancel requested")
                    break

                response = await self._receive(timeout=0.5)
                if response:
                    code = parse_response_code(response)
                    if code == 200:
                        logger.info("Call answered during ring")
                        self._state.to_tag = parse_to_tag(response) or ""
                        self._state.state = "ANSWERED"
                        notify_state("ANSWERED")
                        await self._send_bye()
                        return CallResult.ANSWERED
                    if code >= 400:
                        self._handle_rejection(response)
                        if self._state.state == "BUSY":
                            return CallResult.BUSY
                        # The phone gave up by itself, nobody answered
                        if code in (408, 480):
                            return CallResult.TIMEOUT
                        return CallResult.ERROR

            notify_state("CANCELING")
            await self._send_cancel()
            if self._state.state == "ANSWERED":
                notify_state("ANSWERED")
                await self._send_bye()
                return CallResult.ANSWERED
            if self._cancel_requested:
                return CallResult.CANCELLED
            return CallResult.COMPLETED

        except Exception as e:
            logger.exception(f"Ring error: {e}")
            return CallResult.ERROR
        finally:
            await self._close()
            notify_state("TERMINATED")
