//! One ring call, from INVITE to the end.

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::net::{UdpSocket, lookup_host};
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use tracing::{debug, error, info, warn};

use super::messages::{Call, Response};

const INVITE_TIMEOUT: Duration = Duration::from_secs(10);
const END_TIMEOUT: Duration = Duration::from_secs(5);
const RETRANSMIT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallResult {
    /// It rang for the whole time and nobody answered.
    Completed,
    Cancelled,
    Answered,
    Timeout,
    Error,
    Busy,
}

impl CallResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Answered => "answered",
            Self::Timeout => "timeout",
            Self::Error => "error",
            Self::Busy => "busy",
        }
    }
}

impl fmt::Display for CallResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Commands for a running call.
#[derive(Clone, Copy, Debug, Default)]
pub struct Control {
    pub cancel: bool,
    /// Ring at least until this time.
    pub ring_until: Option<Instant>,
}

type Commands = watch::Receiver<Control>;

pub struct SipClient {
    pub target_user: String,
    pub target_host: String,
    pub target_port: u16,
    pub caller_name: String,
    pub caller_user: String,
    pub local_port: u16,
    /// Host for the SIP headers if the own address is not reachable (NAT).
    pub advertised_host: Option<String>,
    pub invite_retransmit_interval: Duration,
}

impl SipClient {
    pub const RETRANSMIT: Duration = RETRANSMIT;

    /// Let the phone ring. `on_state` gets the name of every new state.
    pub async fn ring(
        &self,
        duration: Duration,
        mut commands: Commands,
        on_state: impl Fn(&'static str) + Send,
    ) -> CallResult {
        let result = match self.connect().await {
            Ok(dialog) => {
                on_state("CONNECTING");
                dialog
                    .ring(
                        self.invite_retransmit_interval,
                        duration,
                        &mut commands,
                        &on_state,
                    )
                    .await
            }
            Err(e) => Err(e),
        };
        on_state("TERMINATED");
        result.unwrap_or_else(|e| {
            error!(
                "Ring error for {}:{}: {e}",
                self.target_host, self.target_port
            );
            CallResult::Error
        })
    }

    async fn connect(&self) -> io::Result<Dialog> {
        let target = lookup_host((self.target_host.as_str(), self.target_port))
            .await?
            .find(SocketAddr::is_ipv4)
            .ok_or_else(|| io::Error::other("the SIP server has no IPv4 address"))?;
        let (bind_host, local_host) = match &self.advertised_host {
            Some(host) => (Ipv4Addr::UNSPECIFIED.into(), host.clone()),
            None => {
                // The address this computer uses to reach the phone
                let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
                probe.connect(target).await?;
                let ip = probe.local_addr()?.ip();
                (ip, ip.to_string())
            }
        };
        let socket = match UdpSocket::bind((bind_host, self.local_port)).await {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                // Another ring uses this port right now, so take any free one
                info!(
                    "Local port {} is in use, using a free port",
                    self.local_port
                );
                UdpSocket::bind((bind_host, 0)).await?
            }
            socket => socket?,
        };
        // The phone answers to the port in the headers, so use the real one
        let port = socket.local_addr()?.port();
        debug!("SIP client bound to {bind_host}:{port}, advertising {local_host}:{port}");
        let call = Call::new(
            (&self.target_user, &self.target_host),
            (&self.caller_name, &self.caller_user),
            (local_host, port),
        );
        Ok(Dialog {
            socket,
            target,
            call,
        })
    }
}

enum Invited {
    Ringing,
    Answered(String),
    /// The phone sent this error code.
    Rejected(u16),
    Cancelled,
    /// No useful answer. True if the phone knows about the call.
    Timeout(bool),
}

struct Dialog {
    socket: UdpSocket,
    target: SocketAddr,
    call: Call,
}

/// Wait for the next command. Never returns if none can come anymore.
async fn next_command(commands: &mut Commands) {
    if commands.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

impl Dialog {
    async fn ring(
        &self,
        retransmit: Duration,
        duration: Duration,
        commands: &mut Commands,
        on_state: &(impl Fn(&'static str) + Send),
    ) -> io::Result<CallResult> {
        let unanswered = match self.invite(retransmit, commands).await? {
            Invited::Ringing => {
                on_state("RINGING");
                match self.wait_while_ringing(duration, commands).await? {
                    Invited::Answered(to_tag) => return self.hang_up(&to_tag, on_state).await,
                    // The phone gave up by itself, nobody answered
                    Invited::Rejected(408 | 480) => return Ok(CallResult::Timeout),
                    Invited::Rejected(code) => return Ok(rejected(code)),
                    Invited::Cancelled => CallResult::Cancelled,
                    _ => CallResult::Completed,
                }
            }
            Invited::Answered(to_tag) => return self.hang_up(&to_tag, on_state).await,
            Invited::Rejected(code) => return Ok(rejected(code)),
            Invited::Cancelled => CallResult::Cancelled,
            Invited::Timeout(known) => {
                warn!("Timeout waiting for the phone");
                if !known {
                    return Ok(CallResult::Timeout);
                }
                CallResult::Timeout
            }
        };
        on_state("CANCELING");
        match self.cancel().await? {
            Some(to_tag) => self.hang_up(&to_tag, on_state).await,
            None => Ok(unanswered),
        }
    }

    async fn send(&self, message: &str) -> io::Result<()> {
        debug!(
            "Sent {} to {}",
            message.split(' ').next().unwrap_or_default(),
            self.target
        );
        self.socket
            .send_to(message.as_bytes(), self.target)
            .await
            .map(drop)
    }

    /// The next response for this call. Others are from an older call.
    async fn receive(&self, until: Instant) -> Option<Response> {
        let mut buffer = [0; 65535];
        loop {
            let len = match timeout_at(until, self.socket.recv_from(&mut buffer))
                .await
                .ok()?
            {
                Ok((len, _)) => len,
                Err(e) => {
                    warn!("UDP error: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            if let Some(response) = Response::parse(&String::from_utf8_lossy(&buffer[..len])) {
                if response.call_id.is_empty() || response.call_id == self.call.call_id {
                    debug!("Received {} for {}", response.code, response.method);
                    return Some(response);
                }
                debug!("Ignoring a response for call {}", response.call_id);
            }
        }
    }

    /// Send the INVITE until the phone rings, answers or rejects.
    async fn invite(&self, mut interval: Duration, commands: &mut Commands) -> io::Result<Invited> {
        let message = self.call.invite();
        self.send(&message).await?;
        let deadline = Instant::now() + INVITE_TIMEOUT;
        let mut resend = Instant::now() + interval;
        let mut known = false;
        loop {
            if commands.borrow_and_update().cancel {
                return Ok(Invited::Cancelled);
            }
            let until = if known {
                deadline
            } else {
                deadline.min(resend)
            };
            let response = tokio::select! {
                response = self.receive(until) => response,
                () = next_command(commands) => continue,
            };
            match response {
                Some(response) => {
                    known = true;
                    match response.code {
                        180 | 183 => return Ok(Invited::Ringing),
                        200 => return Ok(Invited::Answered(response.to_tag)),
                        400.. => return self.acknowledge(&response).await,
                        _ => {}
                    }
                }
                None if Instant::now() >= deadline => return Ok(Invited::Timeout(known)),
                None => {
                    debug!("No answer yet, sending the INVITE again");
                    self.send(&message).await?;
                    interval *= 2;
                    resend = Instant::now() + interval;
                }
            }
        }
    }

    /// ACK an error response, so the phone stops sending it.
    async fn acknowledge(&self, response: &Response) -> io::Result<Invited> {
        info!("The phone ended the call with {}", response.code);
        self.send(&self.call.ack_error(&response.to_tag)).await?;
        Ok(Invited::Rejected(response.code))
    }

    async fn wait_while_ringing(
        &self,
        duration: Duration,
        commands: &mut Commands,
    ) -> io::Result<Invited> {
        let mut end = Instant::now() + duration;
        loop {
            let command = *commands.borrow_and_update();
            if command.cancel {
                return Ok(Invited::Cancelled);
            }
            end = command.ring_until.map_or(end, |until| end.max(until));
            tokio::select! {
                response = self.receive(end) => match response {
                    Some(response) if response.code == 200 => return Ok(Invited::Answered(response.to_tag)),
                    Some(response) if response.code >= 400 => return self.acknowledge(&response).await,
                    Some(_) => {}
                    None => return Ok(Invited::Timeout(true)),
                },
                () = next_command(commands) => {}
            }
        }
    }

    /// Stop the ringing. Returns the To tag if somebody answered in this moment.
    async fn cancel(&self) -> io::Result<Option<String>> {
        let message = self.call.cancel();
        self.send(&message).await?;
        let deadline = Instant::now() + END_TIMEOUT;
        let mut interval = RETRANSMIT;
        let mut resend = Instant::now() + interval;
        let (mut confirmed, mut finished) = (false, false);
        while !(confirmed && finished) && Instant::now() < deadline {
            let until = if confirmed {
                deadline
            } else {
                deadline.min(resend)
            };
            match self.receive(until).await {
                Some(response) if response.method == "INVITE" || response.code == 487 => {
                    match response.code {
                        200 => return Ok(Some(response.to_tag)),
                        400.. => {
                            self.acknowledge(&response).await?;
                            finished = true;
                        }
                        _ => {}
                    }
                }
                Some(response) => confirmed |= response.code >= 200,
                None if !confirmed => {
                    // A lost CANCEL would let the phone ring on
                    self.send(&message).await?;
                    interval *= 2;
                    resend = Instant::now() + interval;
                }
                None => {}
            }
        }
        Ok(None)
    }

    /// Somebody answered: confirm it and end the call.
    async fn hang_up(
        &self,
        to_tag: &str,
        on_state: &(impl Fn(&'static str) + Send),
    ) -> io::Result<CallResult> {
        info!("Call answered");
        on_state("ANSWERED");
        self.send(&self.call.ack(to_tag)).await?;
        let message = self.call.bye(to_tag);
        let deadline = Instant::now() + END_TIMEOUT;
        let mut interval = RETRANSMIT;
        while Instant::now() < deadline {
            self.send(&message).await?;
            let resend = deadline.min(Instant::now() + interval);
            while let Some(response) = self.receive(resend).await {
                if response.method == "BYE" && response.code >= 200 {
                    return Ok(CallResult::Answered);
                }
            }
            interval *= 2;
        }
        Ok(CallResult::Answered)
    }
}

fn rejected(code: u16) -> CallResult {
    match code {
        486 | 600 | 603 => CallResult::Busy,
        _ => CallResult::Error,
    }
}
